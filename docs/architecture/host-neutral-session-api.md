# Host-neutral execution sessions

`Session` is the public execution boundary of Compukter VM. It owns one
admitted program instance and contains no Minecraft, JNI, terminal, filesystem,
thread, or process policy. A host adapter verifies bytes, admits the resulting
`VerifiedArtifact`, starts the entry point, and repeatedly drives bounded
slices.

## Admission

`Session::admit` accepts only a `VerifiedArtifact`, an `ExecutionProfile`, and
host-owned `CapabilityBinding` schemas. Admission resolves capability identity
by namespace, name, ABI major, and a host ABI minor at least as new as the
artifact minimum. Required capabilities must resolve exactly once. Invoked
optional capabilities must also resolve; synchronous capability calls are not
part of the v1 host boundary.

Admission reserves the mutable machine arenas, entry slots, host argument
slots, and inbound/outbound UTF-16 buffers. Profile limits bound heap and frame
storage, slice size, request storage, argument count, and both directions of
string exchange. Allocation failure during admission is distinct from managed
guest-heap exhaustion during execution.

## Lifecycle

The host calls `start` once and then calls `advance(guest_budget,
maintenance_budget)`. An advance returns one of:

- `SliceExhausted`, allowing cooperative scheduling;
- one borrowed `HostRequest`, which suspends guest execution;
- stable `Halted`, `Crashed`, `Faulted`, `HostFailed`, or `QuotaExhausted`;
- stable managed `AllocationExhausted` with bounded diagnostics.
- stable `UncaughtException` for an unhandled root-task Guest exception.

Only one request can be outstanding. Calling `advance` while it is outstanding
returns the same request ID and values without consuming a budget, changing
accounting, or changing the trace. The host performs any asynchronous work
outside the VM and later calls `resume(id, response)`. Thus the Rust API calls
are synchronous state transitions even when the capability operation itself is
asynchronous.

`resume` validates the pending ID, success type, string bound, and host-failure
detail before any response is accepted. Wrong or stale IDs, wrong types,
oversized strings, and empty or oversized failure details are correctable
`ResumeError` values: the original request and accounting stay unchanged. A
valid response is accepted exactly once. Explicit host failures carry one of
the shared failure kinds plus a non-empty human-readable UTF-8 detail of at
most 256 bytes. EOF/I/O failures raise managed IOException; unavailable/other
failures raise IllegalStateException. Cancellation remains a stable `HostFailed`
outcome. Ordinary failure details are copied into admission-reserved per-task
storage, so accepting a failure allocates nothing. Materialization waits until
the failed task's frames are restored and raises at the original host-call PC;
multiple responses before the next advance cannot overwrite one another.
The call was already retired at publication and is not retired again by the factory.

## Terminal failure stacks

The machine captures at most 32 active frames innermost first before terminal
failure teardown. Snapshot storage is reserved in fixed machine state and reads
only host-owned frame and execution-image metadata, not Guest heap contents.
Each frame retains its module-local function and execution-image instruction
position; active callers remain at their call instruction. Excess depth is
recorded as an explicit omitted count. Other tasks are not fabricated as callers.

`ComputerMachine::failure_stacktrace` formats this snapshot using immutable
verified artifact metadata. The formatted trace is byte-bounded, sanitizes
control characters and reports omitted frames. Optional nonsemantic module
section `0x8001` supplements existing DEBUG records with one-based line/column:
indexed records are three little-endian u32 fields (DEBUG index, line, column),
with strictly increasing valid indices and positive coordinates. Older artifacts
retain UTF-16-offset or bytecode fallback. Neither section changes semantic hashes.

C ABI 17 appends a length-prefixed UTF-8 trace after the scalar payload of
outcome tags 2, 5 and 6. Both native transports use that same wire contract.
VM fault traces describe the detection site, not necessarily the corruption cause.

C ABI 18 adds outcome tag 12: a little-endian u32 UTF-8 byte length followed by the bounded uncaught-exception
diagnostic (class, message, at most four causes and the source stack). No managed reference leaves the VM.
Both transports require ABI 20. Explicit Throw/handler artifacts require Runtime ABI 1.8 and one verified
Throwable root; older exception artifacts are rejected with a rebuild requirement, never converted to traps.
Admission resolves handlers in innermost/source order. Every handler inspection and unwound frame costs one
dynamic Guest unit. Exception references remain rooted during suspended unwinding and after child-task failure.
An unjoined failed child does not crash the process; every join throws its original exception at the join site.
Root-task failure terminates the process. OOM, quotas, VM faults and forced shutdown remain noncatchable.

`Session::uncaught_exception_diagnostic` reads bounded class/message/cause text
without advancing execution or exporting a managed reference. It requires the
admitted artifact's content hash and returns `DiagnosticError::ArtifactMismatch`
for foreign metadata; it returns an empty string when no exception is pending.

Runtime ABI 1.9 additionally encodes factory type roles in class flags bits 3..7 (0 ordinary;
1 arithmetic, 2 bounds, 3 negative size, 4 null pointer, 5 cast, 6 argument, 7 state, 8 I/O).
Unknown tags are rejected. Roles are unique across the artifact and identify non-abstract, non-generic
zero-state Throwable subclasses; their intermediate ancestors cannot add fields, methods, interfaces
or initializers. Only the verified Throwable root supplies the message/cause payload. This metadata
extension does not change C ABI 18. Fallible integer arithmetic, arrays, string ranges, reference access/casts
channels and host capability calls require their factory roles and ABI 1.9, including without a handler; legacy artifacts containing
these operations require rebuilding. Their bounded message and ordinary managed
exception are built through budgeted allocation and collection; pending references are GC roots.
Factory OOM stays noncatchable. Floating division is nonthrowing. Stack overflow and channel-storage exhaustion
remain noncatchable resource failures.

Runtime ABI 1.10 adds reference-default `string_value_of` form 7. It accepts a reference
(including null) and produces a non-null standard String. Null becomes `null`; a live reference
becomes its qualified runtime type name, `@`, and the lowercase hexadecimal VM Ref32 identity.
This identity is stable while the object is live and contains no host pointer. The instruction
provides the concrete root `Any.toString` implementation; virtual overrides retain ordinary
method dispatch, including inherited methods on arrays. ABI 1.10 allows methods on the
stateless root parent of arrays and Throwable; older artifacts retain their no-method restriction. String and scalar-box overrides are
compiler-owned library methods rather than special cases of this default instruction.

Admission deduplicates verified type names by module/string identity into an immutable shared
UTF-16 pool, bounded by twice the source metadata bytes plus per-type indices and pool records.
Conversion snapshots the name and identity before any collection, then uses the existing
sliceable string scan/allocation/copy machinery. All Guest work and allocation remain charged;
no partial destination is published. Older forms remain compatible, while form 7 requires 1.10.
The artifact container format and C ABI 18 are unchanged.

## Byte arrays and ownership

Native C ABI 22 adds typed `ByteArray` host arguments and results (wire tag 9), alongside the existing scalar, String
and record types. Arrays contain raw octets, including zero and all high-bit values. Outbound arrays are copied into
session-owned storage before request publication; inbound arrays are copied before resume returns, then materialized
as signed I8 Guest arrays using the shared budgeted reference-allocation path. No managed reference escapes.

The maximum ByteArray response and combined ByteArray arguments per request are 4096 bytes. Pending requests and
queued responses retain snapshots, bounded by the existing request count. Outbound overflow stops before publication;
an oversized or wrongly typed inbound response leaves the original request retryable. Copying, allocation and GC
retry remain charged and sliceable. Checkpoints preserve pending requests, queued responses and partial allocation.
ByteArray fields inside record results are not supported.

## Strings and ownership

The boundary carries borrowed UTF-16 code units because Kotlin `Char` and
`String` use UTF-16 semantics. Outbound values are copied into session-owned
storage before publication; the request view borrows that immutable storage.
Inbound values are validated, then copied into another session-owned arena
before `resume` returns. Surrogate pairs and isolated surrogate code units are
preserved exactly.

Inbound strings are subsequently materialized into the managed heap using its
compact Latin-1/UTF-16 representation. Allocation, copying, and a possible GC
retry remain sliceable and deterministically charged. UTF-8 conversion belongs
to terminal/JNI adapters, which must choose and test their own malformed-input
policy.

## Quotas, accounting, and trace

Request and response accounting is observational, not a lifetime throughput
limit. `maximum_host_requests` remains a structural admission/storage bound.
An adapter that needs throughput control supplies scheduling backpressure at
its external boundary; accepting a valid response is never rejected because a
cumulative response count was reached. Outbound code-unit exhaustion remains
terminal before publication, while an oversized inbound value remains a
correctable `ResumeError`.

`Session::accounting()` returns fixed guest units, dynamic guest units,
maintenance units, entered blocks, executed instructions, published requests,
accepted responses, and the current SHA-256 trace digest. The digest is one
chronological event stream shared by guest block entries and host exchanges.
Every trace field is framed by a little-endian `u32` byte length. Host request
events use tag 2 followed by request ID (`u64`), capability index (`u32`),
operation (`u32`), argument count (`u32`), and typed values. Host response
events use tag 3 followed by request ID, success/failure tag, and a typed value
or bounded failure kind and UTF-8 detail. Scalar payloads are little-endian. A
string uses type tag 7, its `u32` code-unit count, then its `u16` units as framed
fields.

`ComputerMachine` uses an internal session admission mode that retains the
same execution and cost counters but does not compute this digest. The computer
and FFM APIs do not expose session accounting, and hashing every block plus all
active registers would otherwise charge production execution for an
unobservable diagnostic. Direct `Session::admit` callers continue to receive
the complete trace described above.

Legal request/resume operation performs no native allocation after admission.
Managed string objects still consume the explicitly reserved guest heap and
may cause budgeted GC maintenance.

## Adapter responsibilities

A terminal, JNI, Minecraft, test, or future addon adapter owns capability
implementations, asynchronous dispatch, cancellation policy, UTF conversion,
and mapping host errors to bounded human-readable `HostFailure` values. It must
not retain a borrowed request view across a mutable session call. It should copy
or consume the request immediately, perform external work without holding the
session borrow, and resume later with the exact request ID.

The VM intentionally does not spawn threads, perform I/O, interpret wall-clock
time, or decide how multiple computers run in parallel. A host scheduler can
drive many individually single-task sessions concurrently while preserving the
same per-session semantics.

## Value hashing

Runtime ABI 1.11 adds `value_hash` (0x69), a fixed-cost, allocation-free operation producing I32. Forms 1/2/3/5/6 accept I32/I64/F32/Bool/Char; form 7 accepts nullable references. Integers use Int identity or Long folded high/low bits; Float canonicalizes every NaN to 0x7fc00000 and preserves signed zero, Boolean uses 1231/1237, and Char uses its UTF-16 code unit. Reference null hashes to zero and live references use opaque VM identity bits, never host pointers. Hash collisions are permitted. The non-moving collector preserves live identity; future relocation must preserve observable hashes rather than recomputing them from a moved address. String content hashing retains its existing sliced, rooted `string_hash` path. Artifact format and C ABI 18 are unchanged.

Runtime ABI 1.12 adds F64 form 4 to `string_value_of` (0x68) and `value_hash` (0x69).
Admission requires ABI 1.12 and F64 input. Text uses bounded shortest-round-trip decimal
conversion, Kotlin notation, and a fixed 24-unit inline buffer; string allocation remains
sliced and quota-accounted. Hashing canonicalizes NaN to 0x7ff8000000000000 and folds high
xor low into I32, preserving the sign of zero. Hash collisions are permitted and must not
be used alone as value equality. Existing numeric F64 instructions remain ABI 1.0.
Artifact format and C ABI 18 are unchanged.

## Encoded host responses (C ABI 19)

`compukter_resume_value` accepts a caller-owned byte payload, validates it completely before request lookup, and retains
no pointer after return. Version byte 1 precedes a HostValueType tag (0..8). Numeric values use little-endian
widths matching their register kind, including exact F32/F64 bits. Bool is 0 or 1; Char is a u16 UTF-16 code unit;
String has a u16 count followed by that many u16 code units (including isolated surrogates). Unit has no payload.
The payload limit is 65536 bytes, and strings are limited to 4096 code units. Wrong versions, tags, widths, Boolean
values, lengths and trailing data return InvalidArgument without consuming a pending response. HostValueInput still
checks the admitted operation result type. Existing resume exports are retained; this addition enables all existing
scalar result kinds through the JVM adapters without changing Runtime ABI 1.12 or artifact encoding.


## Structured host responses (Runtime ABI 1.13)

Tag 8 returns a bounded tree of records with non-null scalar or nested-record fields. Capability schema wire version 2
includes each record's qualified nominal name and ordered field names/types; scalar-only schemas retain version 1.
A record body encodes its qualified ASCII name as u16 length plus bytes, then a u8 field count. Each member carries a
u8-length ASCII field name, a value tag and its scalar bytes or nested record body. The entire response remains wire
version 1. Limits are 8 nesting levels, 32 record/String nodes, 64 expanded fields, 4096 total UTF-16 code units and
64 KiB. Record arguments, nullable fields, arrays and cyclic schemas are unsupported.

Admission requires Runtime ABI 1.13, an asynchronous operation and an exact nominal instance layout matching its host
schema. Pure immutable DTO authoring is checked by the SDK; native admission verifies layout and storage types.
Resume validates and owns the complete response before consuming a request. It executes no Guest constructor or
managed allocation. Advance materializes nodes in postorder, charging allocation, initialization, String copying and
field stores against the existing sliced budgets. Partial objects and completed child nodes remain GC roots; the
result register is published only after the complete tree is ready. OOM remains terminal, and another task's reply
cannot overwrite an unfinished reference response. Pending owned replies and materialization plans count towards
execution-resident resource accounting. Records use the resume-value export introduced in C ABI 19; active transports require C ABI 21.

## Inline structured responses (Runtime ABI 1.20)

Asynchronous record destinations may use a nominal inline value layout. Admission matches the registered
record tree to flattened primitive/reference components and verifies boxed value payloads in mixed data/value
records. Wire schema version 2 and response tag 8 remain unchanged; physical representation belongs to the
verified artifact, not the host schema. Existing data-record artifacts remain supported.

Inline record roots and nested inline fields create no Guest record objects. Strings and ordinary data fields
retain owned managed storage; explicit Guest reference contexts use the ordinary nominal value box. Component
staging is charged against each advance budget, participates in GC roots and checkpoint validation, and publishes
the entire result atomically into the suspended frame. Constructor-free admission remains restricted by the SDK
to immutable payloads without construction effects; constrained values must pass their Guest factories.
Runtime 0.23.1 accepts ABI 1.20; native C ABI 23 and the host wire encodings remain unchanged.
The logical checkpoint envelope/schema advances to 4 for the new pending record layout and staging state.
Older envelopes cold boot while published files remain intact.

## Process lifecycle (C ABI 20)

Computer advances publish tag 13 on successful child entry and tag 14 on child exit, each followed by a positive
little-endian u64 process ID. The root process has ID 0. IDs are unique for the computer lifetime. Entry is returned
before the child executes; exit is returned before the parent resumes execution. These nonterminal outcomes do not
change the retirement allowance or artifact ABI. At introduction this retained 44 exports. Active JNI and FFM transports now require C ABI 21 with 49 exports, including the [checkpoint transport](computer-checkpoints.md#native-transport-c-abi-21).

External requests use computer-wide opaque IDs routed to their live process, task, and internal request identity.
Repeated pending requests retain the same external ID; successful resume removes its route. Child exit purges its
routes, and late or duplicate completions cannot target another process. The bounded routing table supports responses
to suspended parents and includes retained allocation capacity in mutable execution-resident resource accounting.

## Primitive array storage (Runtime ABI 1.14)

Array type records retain their existing element value type and optional superclass. Flags bit 0 still
indicates the superclass; bits 1..3 encode payload storage: 0 natural width, 1 signed 8-bit, 2 signed
16-bit, 3 unsigned 8-bit, 4 unsigned 16-bit, 5 unsigned 32-bit and 6 unsigned 64-bit. Tag 7 and
other flag bits are invalid. Tags 1..5 require I32 elements; tag 6 requires I64. Explicit storage
requires Runtime ABI 1.14. Scalar registers retain I32/I64 values; packed loads sign- or zero-extend
and stores retain the low payload bits. Heap layout, quotas and sliced bulk copies use actual widths.
Array assignment, imported signatures and bulk copies include storage in their compatibility checks.
The artifact container format and native C ABI are unchanged.

Runtime ABI 1.14 also admits unsigned numeric forms 8/9 with I32/I64 operands for arithmetic
(`0x10`..`0x14`), equality/order (`0x20`..`0x25`) and decimal text (`0x68`). Integer registers
retain raw bit patterns; unsigned division/remainder use unsigned magnitudes and zero divisors
raise the existing managed arithmetic exception. Bitwise and shift instructions retain forms 1/2;
unsigned right shifts use `shift_unsigned`. The `convert` opcode (`0x04`) adds a signedness mask:
bit 0 treats an integer source as unsigned, bit 1 converts a floating source to an unsigned
integer destination. Zero preserves the old signed contract. Integer narrowing keeps low bits;
unsigned I32 widening zero-extends. Floating-to-unsigned conversion truncates and saturates,
with NaN and negative values producing zero. Integer-to-F64 conversion rounds to nearest
with ties to even; unsigned-to-F32 follows Kotlin standard-library conversion through F64. Readers and verifiers reject unknown masks, incompatible register kinds and
unsigned forms below ABI 1.14. No unsigned register kinds or native ABI changes are introduced.

## Inline value layouts (Runtime ABI 1.15)

Runtime ABI 1.15 introduces nominal inline value layouts. Type record tag 4 has zero flags/arity,
a name u32, component count u16, reserved zero u16 and flattened primitive/reference value-type records.
Semantic value kind 8 carries a nominal type reference and zero flags. Inline layouts are nonempty,
cannot contain Unit or another inline layout, and are distinct from managed reference types. Function
physical shapes must exactly match their nominal leaves. Heap fields and array elements use managed
boxes rather than inline layouts.

`inline_construct` (0x05, form 0) encodes destination u16, component count ULEB and source u16 registers;
`inline_component` (0x06, form 0) encodes destination/source u16 and component index ULEB (at most u16).
Costs are 2 + component count and 2 respectively. Move, call arguments, task-spawn arguments and returns
charge one extra unit per additional inline component copied. Copies stay in compact frame storage;
REF32 leaves participate in exact component safepoint maps. Nominal identity, initialization, leaf
types, physical shapes, ABI gates and declared costs are checked by both Kotlin and Rust. Artifact
container format 3 and exported C ABI 20 are unchanged; host entry/results retain their scalar contract.

## Floating math (Runtime ABI 1.16)

The active Runtime adds unary `0x1c` and binary `0x1d` math instructions. Only forms 3 (F32)
and 4 (F64) are valid. Encoding is ULEB selector, u16 destination, then one or two u16 source
registers. Closed selectors and fixed costs are defined in `src/artifact/math.rs`; decoding,
admission and execution share these enums. Admission checks ABI 1.16, initialized homogeneous
floating registers and the complete declared block cost.

`src/execution/math.rs` uses pinned pure-Rust `libm` 0.2.16 for both widths, preserves signed zero
and canonicalizes NaN. Operations do not allocate or suspend. Rounding uses ties to even; min/max
propagate NaN and select the appropriate signed zero; magnitude-one bases with infinite powers
produce NaN. Integer and derived library functions remain ordinary Guest instructions.
Container 3, exported native C ABI 21 and checkpoint framing are unchanged.

Filesystem capability ABI 2 offers validated paths, bounded binary metadata and chunked immutable reads, process-owned atomic replacement drafts and directory snapshots. Replies carry a private status prefix; callers decode it into typed source errors. Each binary response is at most 4096 bytes, including the prefix. ByteArray value encoding and the 49-export transport inventory are unchanged. Native ABI 23 changes the logical checkpoint schema to retain these resources. The historical filesystem ABI 1 remains available for existing executable artifacts; new Guest libraries emit ABI 2 only.

## Matrix kernels (Runtime ABI 1.17)

`matrix_math` opcode `0x1e`, form 0, encodes a ULEB selector, destination/left u16 registers and
an optional right u16. Closed selectors in `src/artifact/matrix.rs` are: 1 transpose (16→16, cost 18),
2 matrix product (16+16→16, cost 128), 3 vector product (16+4→4, cost 32), 4 point (16+3→4, cost 32),
5 direction (16+3→4, cost 32). All payloads are exact homogeneous F32 inline layouts. Admission rejects
unknown forms/selectors, wrong arity, uninitialized sources, incorrect layouts/physical shapes,
ABI below 1.17 and mismatched declared costs.

Execution snapshots components into fixed host-stack arrays before writing; destination aliases are legal.
No managed allocation or suspension occurs. Row-major matrices multiply column vectors; point/direction
use a fourth input of 1/0. Every dot product retains all four multiplications and left-associated scalar
additions, using the existing canonical F32 helpers without FMA. Signed-zero rounding matches scalar
instructions; transpose preserves raw component bits. Container 3, native C ABI 23 and checkpoints are unchanged.

Tests cover wire rejection, admission, aliases, cost/quota/heap behavior, numerical edges and independent
scalar instructions. Run the manual release execution comparison with
`cargo test --release --locked --offline --lib matrix_intrinsics_execution_comparison -- --ignored --nocapture`.
It alternates seven paired samples of 100 executions of 100 stable products. Timing excludes artifact
admission, image construction and machine start; both streams include identical input setup. Timings
are observations rather than CI performance thresholds.

## Covariant method results (Runtime ABI 1.18)

Virtual and interface dispatch permit a reference result that is assignable to the declared result type.
A non-null implementation may satisfy a nullable declaration; a nullable implementation cannot satisfy
a non-null declaration. Scalar results and parameters retain exact matching, and nominal identity includes
the defining module. This supports `String.subSequence(): String` implementing `CharSequence.subSequence(): CharSequence`
without bridge objects or new instructions. Artifact encoding and the native C ABI are unchanged.

## Terminal UTF-16 buffer arguments

Terminal capability ABI 2.3 appends synchronous selectors 19 `writeChar(Char)`, 20
`writeCharAt(I32,I32,Char)`, 21 `writeRange(CharArray,I32,I32)` and 22
`writeRangeAt(I32,I32,CharArray,I32,I32)`. Older terminal ABI 2.0–2.2 artifacts remain admitted.

The internal argument-only `HostValueType::CharArrayRange { start, end }` selects a non-null
CharArray and indexes its bounds through I32 arguments in the same request. Admission validates
that array element type and bound argument schemas match. Request preparation rechecks
`0 <= start <= end <= array.length`, snapshots only selected UTF-16 units into the existing
bounded outbound buffer and charges the ordinary sliced dynamic preparation cost and host-code-unit
quota. A large backing array therefore does not consume quota for its unused capacity.

The published argument uses the existing UTF-16 `HostValueView::String` snapshot representation;
no managed Guest String is created and no native pointer into Guest memory escapes. Slice
bounds are argument metadata rather than part of the encoded snapshot. Results and record fields
cannot use CharArrayRange. Checkpoints append internal host-schema tag 10 and retain the existing
snapshot/preparation state; restore validates both pending and partial range requests.

Scalar Char output decodes a single UTF-16 unit using the existing terminal replacement policy.
Surrogate pairs must be supplied in one String or buffer-range call. Buffer output preserves
stream control behavior and positional clipping/colors/cursor behavior of existing String output.
The native C ABI and executable instruction encoding remain unchanged.

## Additional matrix shapes (Runtime ABI 1.19)

The existing matrix_math encoding adds selectors 6/7/8 for Matrix3f transpose/matrix/vector products,
9/10/11 for Matrix3d transpose/matrix/vector products, and 12/13/14/15/16 for Matrix4d
transpose/matrix/vector/point/direction operations. Original selectors 1–5 retain their layout and cost.
Three-dimensional matrices use nine components and three-dimensional vectors; Double shapes require
exact F64 inline components. The verifier rejects an ABI below the selector minimum and mixed scalar
widths. Three-dimensional costs are 11 for transpose, 54 for matrix product and 18 for vector product;
4D Double costs equal their Float counterparts. Execution uses fixed stack snapshots and canonical
scalar helpers, preserves left-to-right rounding without FMA, and supports all valid destination aliases.
Container framing, native C ABI 23 and checkpoints are unchanged.

## Terminal history (Runtime 0.24.0 / C ABI 24)

The VM retains the last 512 rows removed by terminal scrolling, including Unicode scalars and palette colors.
History is separate from the live 51x19 grid and starts at a monotonic row identity. Screen clear preserves
history; reboot starts a fresh terminal. Logical checkpoint envelope/schema 5 retains history and validates
its row alignment, capacity and identity. Earlier checkpoint schemas use the existing cold-boot fallback.

Native full-terminal wire results append LE U64 history-start, LE U32 history-cell-count and six-byte cells
after cursor visibility. Count is at most 512*51 and divisible by 51. Delta tag 5 appends history rows
(U64 first-row, U32 cell-count, cells); tag 6 replaces the history window with the same fields. Append starts
at the current history end; clients evict oldest complete rows over capacity. Compacted commits replace
history as well as the grid. Delta-budget overflow falls back to a complete snapshot, preserving history.
Terminal full/delta calls require a 256 KiB caller buffer (BufferTooSmall reports that capacity).
The outcome maximum remains 64 KiB. The 49 exported functions retain their signatures; consumers require
C ABI 24 before decoding.

## Terminal parking and computer idleness

Arming a raw-terminal or canonical-input wait returns `SliceExhausted`, so a bounded caller can
continue advancing and expose queued work from other Guest tasks. `WaitingForTerminalEvent` is
reported only after parked terminal requests have been skipped, no other request is available,
and no runnable execution or request/reply preparation remains in the active session.
External timer requests remain host-owned; the host must continue their server-tick deadlines
while a different task waits for input. This changes no capability, C ABI, or checkpoint encoding.

## Accepted response progress

Each bounded slice that materializes an accepted record, String or ByteArray response reports `SliceExhausted`, including the
slice that atomically publishes the completed value. This permits the host to advance the remaining
response work and then resume Guest execution within its existing scheduling allowance, even when
other tasks retain unanswered host requests. Materialization consumes the existing dynamic Guest and
maintenance budgets without retiring Guest instructions; it must not be mistaken for a repeated
zero-progress host wait. Ordinary parked request batches retain their existing wait behavior.
No capability, ABI, quota, or checkpoint encoding changes.

## Internal work behind external waits

Computer request selection scans past already exposed external waits to find internal terminal,
filesystem and process work. Fresh external calls are still published before that internal work,
so an internal writer cannot hide another task's first request. Existing opaque request routes
distinguish published waits from fresh calls; no new state or checkpoint fields are required.
Already published requests retain their positions in the bounded external allowance prefix; fresh calls
cannot reuse those occupied slots. Each advance retains its existing work and host-request allowances,
including internal progress when the external request allowance is zero.

## Autonomous fleet frame grants (C ABI 29)

The opt-in fleet execution mode 2 owns execution within a server frame. GrantFrame carries instruction
credit, one accumulated execution-duration allowance shared by all actors on a worker in that tick,
and a separate bounded authorization lifetime. Native workers charge monotonic elapsed slice time,
including maintenance and possible OS descheduling, while host/queue waits consume none. A newer tick
replaces unused credit; duplicate or stale grants and host replies do not refill it. Legacy fleet grants
retain their original deadline semantics and cannot be used with this mode.

Each machine can start up to 128 worker-local requests per frame across native network calls,
mailbox waits and timers. Dispatch time counts toward the shared worker allowance. Waiting for
a reply or timer consumes no execution time. A network operation routed to the external adapter
uses the configured host allowance instead. Host inspections still incur their external cost.
Neither allowance carries over to the next tick.

Autonomous quiescent observations use fleet wire tag 19: the tag-8 fields (machine, tick, cumulative
retirements, timers pending), then execution nanoseconds u64, instructions left u32, requests left u32,
advances left u32, and wait reason u8. Reasons 0..11 are runnable, instructions, requests, advances,
execution time, authorization, host, inspection, input, compilation, stopped, and replaced frame.
The requests-left field reports external credit. A requests wait can therefore occur with
external credit remaining when the next operation requires local credit.
Counters are cumulative within the tick; waiting observations do not revoke execution credit. Stop and
detach accounting retain the same progress fields through the bounded lifecycle observation stream.


## Scoped host requests and local IPC (C ABI 30)

A root request retains its positive task ID prefix. A request owned by another scope starts with a zero u32, the nonzero u64 scope and the positive u32 task ID, all little endian. The remaining fields start with the unchanged external request ID. Use the encoded scope for timers and host resources. Siblings can retire in any order.

Process capability 4 appends independent launch, status, signal and local mailbox operations to version 3. A foreground child retains terminal access. Background stdout and stderr go to a bounded process log. Independent processes retire in round-robin slices of at most 4096 instructions under the same computer allowance. IPC sends 1 to 4092 bytes. The VM prepends a big-endian sender PID to each delivered packet. A full inbox (eight packets or 16384 bytes) rejects the send. Blocked receivers consume no polling instructions. A child exit or shutdown request can wake a receiver with an empty packet.

### Autonomous frame and mailbox waits

The autonomous fleet implements two additional asynchronous operations on the supplied
`compukters:network` 3.0 binding. Older operations keep their signatures and behavior.

- 9 takes an interface index and timeout in link ticks as I32 values. It returns a frame as a
  ByteArray, or an empty array on timeout, local mail or stop. Only a still-parked read can yield
  to IPC. Once the network has committed a reply, the worker accepts it even under backpressure.
  Losing the final neighbor interrupts this read.
- 10 takes a nonnegative timeout in computer ticks and a nonnegative local PID, both I32.
  Zero disables peer monitoring. The result is the remaining tick count when the mailbox is
  readable, -1 on timeout, or -2 on process stop or peer exit. Mail has priority over peer loss.
  A zero duration polls once. The worker admits one such wait per process scope.

Neither operation removes local mail. A wake can resume work only within the existing frame
and request budgets. Lifecycle cancellation uses the original scoped request identity. These
transient waits settle as unavailable at checkpoint, unlike portable sleep timers. No change
to the checkpoint encoding, fleet transport or C ABI is required.

### Wired response admission

Operation 13 appends an opt-in write to `compukters:network` 3.0. It accepts an
I32 interface index (0 or 1) and a ByteArray containing the operation 8 envelope
for one unicast frame (kind 1, count 1, big-endian u64 destination, up to 4086
payload bytes). Radio, broadcast and multiple-frame writes are rejected.
An immediate Unit result means local FIFO admission only. A later drop or a
disconnected port does not complete the request a second time.

Each wired port admits at most four such packets and 4096 payload bytes
asynchronously. The first write beyond either limit occupies the ordinary
blocking write slot at the tail until transmission or failure. Operations 1
and 8 always use that slot. A further write while the slot is occupied fails.
Cancellation removes only the parked request. Admitted packets are volatile
port state, discarded on detachment, and never enter a VM checkpoint.

The sender rotation visits one batch per active port per round within the
existing tick budgets. Pending sends in the fleet status still count active
transmitters. Host operation IDs 0 through 12, C layouts and persistence
formats are unchanged. Programs using operation 13 require a host and VM
which implement this extension.
