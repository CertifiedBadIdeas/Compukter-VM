/*
 * The Compukters Developers
 *
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     https://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

//! Opt-in benchmark of the existing interpreter sources without test instrumentation.
#![allow(dead_code, unused_imports)]

// Compile the same private runtime modules as lib.rs. No copy of the execution
// implementation or benchmark-only public Session entrypoint is needed.
mod artifact;
mod bytes;
#[cfg(feature = "program-sharing-benchmark")]
mod computer;
mod decode;
#[cfg(feature = "program-sharing-benchmark")]
mod deployment;
mod diagnostic;
mod execution;
#[cfg(all(
    feature = "program-sharing-benchmark",
    feature = "experimental-fleet-scheduler"
))]
mod experimental_fleet_scheduler;
#[cfg(feature = "program-sharing-benchmark")]
mod filesystem;
mod limits;
mod live_registry;
mod process;
#[cfg(feature = "program-sharing-benchmark")]
mod redstone;
mod shared_bytes;
#[cfg(feature = "program-sharing-benchmark")]
mod stdio;
#[cfg(feature = "program-sharing-benchmark")]
mod terminal;
mod verify;

use artifact::{EntryArguments, EntryPoint, VerifiedArtifact};
#[cfg(feature = "program-sharing-benchmark")]
use computer::*;
#[cfg(feature = "program-sharing-benchmark")]
use deployment::*;
use diagnostic::DiagnosticSet;
use execution::*;
#[cfg(feature = "program-sharing-benchmark")]
use filesystem::*;
use limits::ArtifactLimits;
#[cfg(feature = "program-sharing-benchmark")]
use process::*;
use std::{fs, path::Path, sync::Arc, time::Instant};
#[cfg(all(
    feature = "program-sharing-benchmark",
    feature = "experimental-fleet-scheduler"
))]
use stdio::CanonicalLineSubmissionError;
#[cfg(feature = "program-sharing-benchmark")]
use terminal::*;
use verify::verify_artifact;

const SLICE: u32 = 4096;
#[path = "guest_benchmark/profile.rs"]
mod profile;
#[cfg(feature = "baseline-jit")]
static AOT_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "baseline-jit")]
static JIT_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Work([u64; 8]);

impl Work {
    fn between(after: AccountingSnapshot, before: AccountingSnapshot) -> Self {
        Self([
            after.fixed_guest_units - before.fixed_guest_units,
            after.dynamic_guest_units - before.dynamic_guest_units,
            after.maintenance_units - before.maintenance_units,
            after.entered_blocks - before.entered_blocks,
            after.executed_instructions - before.executed_instructions,
            after.retired_instructions - before.retired_instructions,
            after.published_requests - before.published_requests,
            after.accepted_responses - before.accepted_responses,
        ])
    }
}

struct Case {
    id: String,
    artifact: VerifiedArtifact,
    expected: String,
    samples: Vec<Measurement>,
}

#[derive(Clone, Copy)]
struct Measurement {
    create_ns: u128,
    hot_ns: u128,
    create_cpu_ns: Option<u128>,
    hot_cpu_ns: Option<u128>,
    create: Work,
    hot: Work,
}

// 64-bit Linux thread CPU time excludes time when this benchmark is descheduled.
// Other platforms retain wall timings and leave CPU columns empty.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn thread_cpu_ns() -> Option<u128> {
    use std::ffi::{c_int, c_long};

    #[repr(C)]
    struct Timespec {
        seconds: c_long,
        nanoseconds: c_long,
    }
    unsafe extern "C" {
        fn clock_gettime(clock_id: c_int, time: *mut Timespec) -> c_int;
    }
    let mut time = std::mem::MaybeUninit::<Timespec>::uninit();
    // SAFETY: Linux clock_gettime writes a complete native timespec on success;
    // the pointer is valid and CLOCK_THREAD_CPUTIME_ID is Linux clock ID 3.
    let result = unsafe { clock_gettime(3, time.as_mut_ptr()) };
    assert_eq!(result, 0, "thread CPU clock unavailable");
    // SAFETY: clock_gettime returned success and initialized both fields.
    let time = unsafe { time.assume_init() };
    assert!(time.seconds >= 0 && (0..1_000_000_000).contains(&time.nanoseconds));
    Some(time.seconds as u128 * 1_000_000_000 + time.nanoseconds as u128)
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn thread_cpu_ns() -> Option<u128> {
    None
}

fn cpu_elapsed(start: Option<u128>) -> Option<u128> {
    start
        .zip(thread_cpu_ns())
        .map(|(start, end)| end.checked_sub(start).expect("monotonic thread CPU clock"))
}

fn optional_ns(value: Option<u128>) -> String {
    value.map_or_else(String::new, |value| value.to_string())
}

fn profile(heap_bytes: u32) -> ExecutionProfile {
    ExecutionProfile {
        heap_bytes,
        frame_storage_bytes: 1024 * 1024,
        maximum_call_depth: 64,
        maximum_coroutines: 1,
        maximum_channels: 0,
        maximum_channel_values: 0,
        maximum_host_requests: 64,
        maximum_events: 0,
        maximum_slice_budget: u32::MAX,
        compiler_abi: [0; 32],
        platform_abi: [0; 32],
        maximum_host_arguments: 16,
        maximum_outbound_utf16_code_units: 4096,
        maximum_inbound_utf16_code_units: 4096,
        maximum_accepted_responses: 64,
        entry_argument_limits: EntryArgumentLimits {
            maximum_count: 16,
            maximum_code_units_per_argument: 4096,
            maximum_total_code_units: 4096,
        },
    }
}

fn request(session: &mut Session) -> (RequestId, TaskId, String) {
    for _ in 0..100_000 {
        match session.advance(SLICE, SLICE).expect("benchmark advance") {
            AdvanceOutcome::SliceExhausted => {}
            AdvanceOutcome::HostRequestBatch(batch) => {
                assert_eq!(batch.len(), 1);
                let request = batch.get(0).unwrap();
                assert_eq!(request.namespace(), "compukter");
                assert_eq!(request.name(), "stdio");
                assert_eq!(request.operation(), 1);
                let text = match request.arguments().get(0) {
                    Some(HostValueView::String(text)) => String::from_utf16(text).unwrap(),
                    other => panic!("unexpected output: {other:?}"),
                };
                return (request.id(), request.task_id(), text);
            }
            outcome => panic!("unexpected benchmark outcome: {outcome:?}"),
        }
    }
    panic!("benchmark exceeded bounded slice count");
}

fn admit(case: &Case, heap: u32, traced: bool) -> Session {
    let arguments = [HostValueType::String];
    let operations = [
        OperationSchema::asynchronous(&[], HostValueType::String),
        OperationSchema::synchronous(&arguments, HostValueType::Unit),
        OperationSchema::synchronous(&arguments, HostValueType::Unit),
    ];
    let bindings = [CapabilityBinding::new(
        "compukter",
        "stdio",
        1,
        0,
        &operations,
    )];
    let session = if traced {
        Session::admit(case.artifact.clone(), profile(heap), &bindings)
    } else {
        Session::admit_untraced(case.artifact.clone(), profile(heap), &bindings)
    }
    .expect("benchmark admission");
    #[cfg(feature = "baseline-jit")]
    let mut session = session;
    #[cfg(feature = "baseline-jit")]
    if !traced && AOT_ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
        session.precompile();
    } else if JIT_ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
        session.enable_jit();
    }
    session
}

fn run(case: &Case, heap: u32, traced: bool) -> Measurement {
    let mut session = admit(case, heap, traced);
    session.start(&[]).expect("benchmark start");
    let before = session.accounting();
    let cpu_start = thread_cpu_ns();
    let start = Instant::now();
    let (ready, task, text) = request(&mut session);
    let create_ns = start.elapsed().as_nanos();
    let create_cpu_ns = cpu_elapsed(cpu_start);
    assert_eq!(text, "ready\n", "ready marker for {}", case.id);
    let create = Work::between(session.accounting(), before);
    let before = session.accounting();
    session
        .resume_for(task, ready, HostResponse::Success(HostValueInput::Unit))
        .expect("ready acknowledgement");
    let cpu_start = thread_cpu_ns();
    let start = Instant::now();
    let (done, task, text) = request(&mut session);
    let hot_ns = start.elapsed().as_nanos();
    let hot_cpu_ns = cpu_elapsed(cpu_start);
    assert_eq!(text, case.expected, "checksum for {}", case.id);
    let hot = Work::between(session.accounting(), before);
    session
        .resume_for(task, done, HostResponse::Success(HostValueInput::Unit))
        .expect("output acknowledgement");
    for _ in 0..100_000 {
        match session
            .advance(SLICE, SLICE)
            .expect("benchmark termination")
        {
            AdvanceOutcome::SliceExhausted => {}
            AdvanceOutcome::Halted(None) => {
                return Measurement {
                    create_ns,
                    hot_ns,
                    create_cpu_ns,
                    hot_cpu_ns,
                    create,
                    hot,
                };
            }
            outcome => panic!("unexpected benchmark termination: {outcome:?}"),
        }
    }
    panic!("benchmark termination exceeded slice bound");
}

fn median(values: impl Iterator<Item = u128>) -> u128 {
    let mut values: Vec<_> = values.collect();
    values.sort_unstable();
    values[values.len() / 2]
}

#[cfg(feature = "execution-prototype")]
#[path = "guest_benchmark/prototype.rs"]
mod prototype_benchmark;

#[cfg(feature = "program-sharing-benchmark")]
#[path = "guest_benchmark/allocator.rs"]
mod allocation_counter;
#[cfg(feature = "program-sharing-benchmark")]
#[path = "guest_benchmark/sharing.rs"]
mod sharing_benchmark;

#[cfg(feature = "program-sharing-benchmark")]
#[path = "guest_benchmark/memory.rs"]
mod memory_benchmark;

#[cfg(all(feature = "baseline-jit", feature = "program-sharing-benchmark"))]
#[path = "guest_benchmark/jit_fleet.rs"]
mod jit_fleet;

#[cfg(feature = "baseline-jit")]
#[path = "guest_benchmark/jit_mixed_fleet.rs"]
mod jit_mixed_fleet;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    #[cfg(feature = "program-sharing-benchmark")]
    if args.first().is_some_and(|arg| arg == "memory") {
        memory_benchmark::main(&args[1..]);
        return;
    }
    if args.first().is_some_and(|argument| argument == "inspect") {
        assert_eq!(args.len(), 2, "usage: guest-benchmark inspect ARTIFACT");
        let artifact = verify_artifact(
            Arc::from(fs::read(&args[1]).unwrap()),
            ArtifactLimits::default(),
        )
        .unwrap();
        let program = artifact.prepared_program().unwrap();
        println!("logical\tprepared\tcold\toperation_bytes\tcold_slot_bytes\tplan_bytes\tblock_table_bytes");
        let counts = program.code_statistics();
        println!("{}", counts.map(|count| count.to_string()).join("\t"));
        return;
    }

    #[cfg(feature = "program-sharing-benchmark")]
    if args.first().is_some_and(|arg| arg == "sharing") {
        sharing_benchmark::main(&args[1..]);
        return;
    }
    #[cfg(feature = "execution-prototype")]
    if args.first().is_some_and(|arg| arg == "compare") {
        prototype_benchmark::main(&args[1..]);
        return;
    }
    #[cfg(all(feature = "baseline-jit", feature = "program-sharing-benchmark"))]
    if args.first().is_some_and(|arg| arg == "jit-fleet") {
        jit_fleet::main(&args[1..]);
        return;
    }
    #[cfg(feature = "baseline-jit")]
    if args.first().is_some_and(|arg| arg == "jit-resource-churn") {
        jit_mixed_fleet::churn(&args[1..]);
        return;
    }
    #[cfg(feature = "baseline-jit")]
    if args.first().is_some_and(|arg| arg == "jit-mixed-fleet") {
        jit_mixed_fleet::main(&args[1..]);
        return;
    }
    assert!(
        (5..=6).contains(&args.len()),
        "usage: guest-benchmark ARTIFACT_DIR REPORT_DIR SAMPLES HEAP_BYTES traced|untraced [ID_PREFIX,...]"
    );
    let inputs = Path::new(&args[0]);
    let outputs = Path::new(&args[1]);
    let repetitions: usize = args[2].parse().expect("sample count");
    assert!(
        repetitions >= 3 && repetitions % 2 == 1,
        "use at least three and an odd number of samples"
    );
    let heap: u32 = args[3].parse().expect("heap bytes");
    assert!(heap >= 32 && heap.is_multiple_of(16));
    let traced = match args[4].as_str() {
        "traced" => true,
        "untraced" => false,
        #[cfg(feature = "baseline-jit")]
        "jit-traced" => {
            JIT_ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
            true
        }
        #[cfg(feature = "baseline-jit")]
        "aot-untraced" => {
            AOT_ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
            false
        }
        #[cfg(feature = "baseline-jit")]
        "jit-untraced" => {
            JIT_ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
            false
        }
        #[cfg(feature = "baseline-jit")]
        "jit-no-ssa-untraced" => {
            execution::jit::benchmark_ssa(false);
            JIT_ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
            false
        }
        #[cfg(feature = "baseline-jit")]
        "jit-no-block-budget-untraced" => {
            execution::jit::benchmark_block_budget(false);
            JIT_ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
            false
        }
        _ => panic!("expected traced or untraced"),
    };
    let filters: Vec<_> = args
        .get(5)
        .map_or(Vec::new(), |value| value.split(',').collect());
    assert!(filters.iter().all(|filter| !filter.is_empty()));
    let manifest = fs::read_to_string(inputs.join("manifest.tsv")).expect("benchmark manifest");
    let mut lines = manifest.lines();
    let header: Vec<_> = lines.next().expect("manifest header").split('\t').collect();
    let id_column = header
        .iter()
        .position(|value| *value == "id")
        .expect("id column");
    let checksum_column = header
        .iter()
        .position(|value| *value == "checksum")
        .expect("checksum column");
    let mut cases: Vec<_> = lines
        .filter_map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(fields.len(), header.len());
            let id = fields[id_column];
            if !filters.is_empty() && !filters.iter().any(|filter| id.starts_with(filter)) {
                return None;
            }
            // Manifest IDs must remain filenames inside the explicit input directory.
            assert!(
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            );
            let bytes = fs::read(inputs.join(format!("{id}.cpkt"))).expect("benchmark artifact");
            Some(Case {
                id: id.into(),
                artifact: verify_artifact(Arc::from(bytes), ArtifactLimits::default())
                    .expect("benchmark verification"),
                expected: format!("{}\n", fields[checksum_column]),
                samples: Vec::with_capacity(repetitions),
            })
        })
        .collect();
    assert!(!cases.is_empty(), "no benchmark cases selected");
    for filter in filters {
        assert!(
            cases.iter().any(|case| case.id.starts_with(filter)),
            "no cases for {filter}"
        );
    }
    let profiler = profile::Profile::from_environment();
    if profiler.is_some() {
        assert_eq!(
            cases.len(),
            1,
            "external profiling requires one selected case"
        );
    }
    #[cfg(feature = "baseline-jit")]
    let mut cold_report = String::from("id\tcreate_ns\thot_ns\tcreate_cpu_ns\thot_cpu_ns\n");
    // Cross-check the production path against traced semantics before timing samples.
    for case in &cases {
        if let Some(profiler) = &profiler {
            profiler.wait("cold");
        }
        let warmup = run(case, heap, traced);
        if let Some(profiler) = &profiler {
            profiler.wait("cold-done");
        }
        #[cfg(feature = "baseline-jit")]
        cold_report.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            case.id,
            warmup.create_ns,
            warmup.hot_ns,
            optional_ns(warmup.create_cpu_ns),
            optional_ns(warmup.hot_cpu_ns)
        ));
        let control = run(case, heap, !traced);
        assert_eq!(
            warmup.create, control.create,
            "construction work for {}",
            case.id
        );
        assert_eq!(warmup.hot, control.hot, "operation work for {}", case.id);
    }
    #[cfg(feature = "baseline-jit")]
    let mut jit_report = String::from("id\tphase\twall_ns\tcompile_ns\tcompiled\tcode_bytes\tmapped_bytes_upper_bound\tstate_bytes\thits\tnative_attempts\ttracked\tpending\tfailures\thot_telemetry\n");
    #[cfg(feature = "baseline-jit")]
    {
        for case in &cases {
            let start = Instant::now();
            for _ in 0..64 {
                run(case, heap, traced);
            }
            let deadline = Instant::now() + std::time::Duration::from_secs(30);
            let probe = admit(case, heap, traced);
            while probe.jit_statistics().pending != 0 {
                assert!(Instant::now() < deadline, "JIT preparation timeout");
                std::thread::yield_now();
            }
            let s = probe.jit_statistics();
            #[cfg(feature = "jit-diagnostics")]
            {
                fs::create_dir_all(outputs).expect("diagnostic output directory");
                fs::write(
                    outputs.join(format!("{}-calls-warm.tsv", case.id)),
                    probe.jit_call_report(),
                )
                .expect("warm call diagnostics");
                fs::write(
                    outputs.join(format!("{}-exits-warm.tsv", case.id)),
                    s.exits.map(|value| value.to_string()).join("\t") + "\n",
                )
                .expect("warm exit diagnostics");
            }
            jit_report.push_str(&format!(
                "{}\twarmup\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                case.id,
                start.elapsed().as_nanos(),
                s.compile_ns,
                s.compiled,
                s.code_bytes,
                s.mapped_bytes,
                s.state_bytes,
                s.hits,
                s.attempts,
                s.tracked,
                s.pending,
                s.failures,
                s.hot_telemetry
            ));
        }
    }
    if let Some(profiler) = &profiler {
        profiler.wait("warm");
    }
    let mut raw = String::from(
        "id\tmode\tsample\theap_bytes\tcreate_ns\thot_ns\tcreate_cpu_ns\thot_cpu_ns\n",
    );
    for sample in 0..repetitions {
        for position in 0..cases.len() {
            let index = if sample % 2 == 0 {
                position
            } else {
                cases.len() - 1 - position
            };
            let case = &mut cases[index];
            let measurement = run(case, heap, traced);
            if let Some(previous) = case.samples.first() {
                assert_eq!(
                    previous.create, measurement.create,
                    "construction work for {}",
                    case.id
                );
                assert_eq!(
                    previous.hot, measurement.hot,
                    "operation work for {}",
                    case.id
                );
            }
            raw.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                case.id,
                args[4],
                sample + 1,
                heap,
                measurement.create_ns,
                measurement.hot_ns,
                optional_ns(measurement.create_cpu_ns),
                optional_ns(measurement.hot_cpu_ns)
            ));
            case.samples.push(measurement);
        }
        eprintln!("measurement round {}/{} complete", sample + 1, repetitions);
    }
    if let Some(profiler) = &profiler {
        profiler.wait("done");
    }
    let mut summary = String::from("id\tmode\tsamples\theap_bytes\tcreate_median_ns\thot_min_ns\thot_median_ns\thot_max_ns\thot_fixed_units\thot_dynamic_units\thot_maintenance_units\thot_blocks\thot_executed_instructions\thot_retired_instructions\thot_requests\thot_responses\tcreate_cpu_median_ns\thot_cpu_median_ns\n");
    for case in cases {
        #[cfg(feature = "jit-diagnostics")]
        fs::create_dir_all(outputs).expect("diagnostic output directory");
        #[cfg(feature = "jit-diagnostics")]
        fs::write(
            outputs.join(format!("{}-calls.tsv", case.id)),
            admit(&case, heap, traced).jit_call_report(),
        )
        .expect("call diagnostics");
        #[cfg(feature = "baseline-jit")]
        {
            let s = admit(&case, heap, traced).jit_statistics();
            eprintln!("JIT connected regions {} {}", case.id, s.regions);
            #[cfg(feature = "jit-diagnostics")]
            eprintln!(
                "JIT exits {} [branch,end,lifecycle,suffix,failure,budget] {:?}",
                case.id, s.exits
            );
            jit_report.push_str(&format!(
                "{}\tmeasured\t0\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                case.id,
                s.compile_ns,
                s.compiled,
                s.code_bytes,
                s.mapped_bytes,
                s.state_bytes,
                s.hits,
                s.attempts,
                s.tracked,
                s.pending,
                s.failures,
                s.hot_telemetry
            ));
        }
        summary.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            case.id,
            args[4],
            repetitions,
            heap,
            median(case.samples.iter().map(|sample| sample.create_ns)),
            case.samples
                .iter()
                .map(|sample| sample.hot_ns)
                .min()
                .unwrap(),
            median(case.samples.iter().map(|sample| sample.hot_ns)),
            case.samples
                .iter()
                .map(|sample| sample.hot_ns)
                .max()
                .unwrap()
        ));
        for count in case.samples[0].hot.0 {
            summary.push_str(&format!("\t{count}"));
        }
        summary.push_str(&format!(
            "\t{}\t{}\n",
            optional_ns(case.samples[0].create_cpu_ns.map(|_| {
                median(
                    case.samples
                        .iter()
                        .filter_map(|sample| sample.create_cpu_ns),
                )
            })),
            optional_ns(
                case.samples[0].hot_cpu_ns.map(|_| {
                    median(case.samples.iter().filter_map(|sample| sample.hot_cpu_ns))
                })
            )
        ));
    }
    fs::create_dir_all(outputs).expect("report directory");
    #[cfg(feature = "baseline-jit")]
    fs::write(outputs.join("jit.tsv"), jit_report).expect("JIT report");
    #[cfg(feature = "baseline-jit")]
    fs::write(outputs.join("cold.tsv"), cold_report).expect("cold report");
    fs::write(outputs.join("samples.tsv"), raw).expect("sample report");
    fs::write(outputs.join("measurements.tsv"), &summary).expect("summary report");
    eprintln!(
        "{} cases saved in {}",
        summary.lines().count() - 1,
        outputs.display()
    );
}
