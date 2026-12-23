# Compukter VM

Compukter VM is the standalone managed Rust runtime used by
[Compukters](https://github.com/CertifiedBadIdeas/Compukters).

The platform compiles Kotlin projects through a pinned K2/Kotlin IR target into
versioned Compukter bytecode executed inside this resource-bounded VM.

The accepted architecture is tracked by
[Compukters issue #500](https://github.com/CertifiedBadIdeas/Compukters/issues/500).
Artifact, verifier, interpreter, heap, scheduler, snapshot, and optimization
contracts will be introduced through independently verified roadmap slices.

Artifacts can be decoded, verified, admitted into public host-neutral
`Session`s, and executed by the Tier 0 interpreter. Capability operations
suspend as typed requests and resume with bounded host responses; adapters own
all external I/O and scheduling policy.
Artifact 1.0 models Kotlin `Char` as one arbitrary UTF-16 code unit and keeps
guest string literals in a bounded `UTF16_LITERALS` pool separate from strict
UTF-8 metadata. The runtime materializes literals and host responses into its
managed compact Latin-1/UTF-16 string layout.
The accepted semantics and implementation evidence are tracked in
[#38](https://github.com/CertifiedBadIdeas/Compukter-VM/issues/38),
[#39](https://github.com/CertifiedBadIdeas/Compukter-VM/issues/39), the
[#41 text ABI correction](https://github.com/CertifiedBadIdeas/Compukter-VM/issues/41), the
[#43 host session boundary](https://github.com/CertifiedBadIdeas/Compukter-VM/issues/43), the
[execution design](docs/superpowers/specs/2026-08-22-issue-38-deterministic-tier0-execution-semantics-design.md),
[implementation plan](docs/superpowers/plans/2026-08-22-issue-39-tier0-scalar-control-interpreter.md).
The public execution boundary is documented in the
[host-neutral session contract](docs/architecture/host-neutral-session-api.md).

## Writable system storage

Each computer owns an ordinary writable root tree. `/boot/init` starts the system,
`/bin` contains bundled utilities, and `/home` contains user programs. `SystemImage`
is an installation source (`CPKTSYS\0`, version 1), not a readonly mount or live overlay.
The image seeds `/bin`, `/boot` and `/home`; it cannot contain paths inside `/home`.
A new computer installs once. Reopening restores saved files and deletions even when
another image is supplied. Explicit `install_system` replaces packaged paths in one
bounded flat journal batch, preserving other files. A file/directory conflict,
quota failure or queue rejection leaves the namespace unchanged. Existing executable
snapshots retain their old bytes. The store-level installation call requires the
caller to close that computer's active machine first and may wait for durable I/O.

File objects remain content-addressed in the world store. Live immutable contents
and fully verified execution images are weakly interned across computers; logical
quotas still charge each file independently. The registries keep every live identity
and remove their entries at final-owner release. Hash matches require byte equality.

This development change intentionally breaks old storage: namespace checkpoint and
journal version 2 persist all root descendants, logical computer checkpoint schema 8
includes the whole tree, and C ABI 25 adds `compukter_store_install_system`. Previous
ROM images, namespace versions and logical checkpoints are rejected explicitly.

## Verified artifact loading

Artifact bytes enter the VM as an immutable `Arc<[u8]>`. The caller also
supplies an explicit `ArtifactLimits` value; its defaults are conservative
parser bounds, not a device admission profile. A server should derive stricter
limits from the concrete computer tier before loading an artifact.

```rust,no_run
use std::sync::Arc;

use compukter_vm::{verify_artifact, ArtifactLimits, DiagnosticSet, VerifiedArtifact};

fn load(bytes: Arc<[u8]>) -> Result<VerifiedArtifact, DiagnosticSet> {
    let limits = ArtifactLimits::default();
    verify_artifact(bytes, limits)
}
```

Only `VerifiedArtifact` crosses the public loading boundary. Decoded records,
partially verified tables, and their constructors remain internal. Verification
proves that the container is structurally and semantically valid and that its
SHA-256 trailer matches; the digest provides integrity, not publisher
authenticity. Trust policy, signatures, device admission, cache ownership, and
execution are separate host responsibilities. In particular, successful
verification does not reserve device resources or start guest code.

## Local verification

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings
cargo test --workspace --locked --offline
cargo test --release --test bounded_failures --locked --offline
cargo doc --workspace --no-deps --document-private-items --locked --offline
```

## Managed object storage

Allocated blocks have an eight-byte allocator header and a four-byte runtime
type identifier, followed by user payload. Blocks remain eight-byte aligned
with a 16-byte minimum. Empty and one-Int objects, including managed Int
boxes, occupy 16 bytes. Two-Int and three-Int objects both occupy 24 bytes.
Sixteen-byte free tails are split and reused; only smaller tails are absorbed.
Payload access uses little-endian byte reads and writes; wide fields do not
require the payload address itself to be eight-byte aligned.

Managed references are direct non-moving offsets. Reference equality and
aliases do not require a separately stored identity token. The unused
allocation token and ordinal counter have been removed; no Guest identity
hash operation is currently exposed by the VM instruction set.
Free-list links overlap the type identifier and first payload word only for
free blocks. Collection continues to borrow the predecessor-size word for
the gray queue and restores it during the bounded forward sweep.

## Native Runtime bundles

Compukter Runtime releases and Rust workspace packages use one pre-1.0 SemVer
`0.x.y`:

- `0` marks the runtime as pre-1.0;
- `x` is exactly the exported FFI ABI returned by `compukter_abi_version`;
- `y` is incremented for a compatible implementation replacement;
- an ABI break changes `x` and resets `y` to zero.

A Runtime `0.10.0` release uses tag `v0.10.0`. The first supported targets are Linux
x86_64 (`x86_64-unknown-linux-gnu`) and Windows x86_64
(`x86_64-pc-windows-msvc`). Each release contains these immutable assets:

```text
compukter-runtime-0.10.0-linux-x86_64.tar.gz
compukter-runtime-0.10.0-windows-x86_64.zip
compukter-runtime-0.10.0-checksums.sha256
```

Each platform archive has one fixed, self-describing layout containing both
supported JVM transports:

```text
native/<platform FFI library>
native/<platform JNI library>
manifest.json
LICENSE.txt
NOTICE.txt
```

The manifest binds the Runtime version and tag, full VM commit, FFI ABI,
external format versions, pinned Rust compiler, target, release profile, and
the canonical filename, byte size, and SHA-256 of each transport library.
Consumers must pin both the exact Runtime release and the exact VM commit from
that manifest. Published assets are
immutable; a compatible replacement is a new revision such as `0.10.1`, never
an overwrite of `0.10.0`.

Before preparing a tag, run `cargo xtask check` to verify that the canonical
Runtime version, workspace package versions, lockfile, and exported FFI ABI agree.
Version preparation queries the latest complete stable GitHub Release through the
`gh` CLI: the published tag must have both platform bundles and the checksums asset.
Local tags, draft/prerelease metadata, partial uploads and API errors do not admit a bump.
Run bump commands with GitHub access and a clean checkout; tests use a deterministic
publication provider instead of bypassing this requirement.

After published `0.21.2`, `cargo xtask bump revision` prepares `0.21.3` once.
`cargo xtask bump abi` explicitly marks incompatible changes and prepares `0.22.0`,
from either `0.21.2` or pending `0.21.3`, updating the exported FFI constant itself.
Repeated revision or ABI requests keep the pending candidate unchanged until it is
published. A version outside those next-candidate states is rejected for review.
C ABI 21 therefore requires Runtime `0.21.0` or a compatible `0.21.x` revision;
changing an existing `v0.20.0` tag cannot repair it.

Every revision of one ABI must remain compatible in both directions for native calls,
executable admission, filesystem persistence and execution checkpoints. Checkpoint identity
includes the numeric ABI and logical schema, never the package revision. Breaking those
contracts requires an ABI bump. Before publication, the previous development checkpoint
identity based on the full version is replaced without a legacy fallback.
The shared verification script exchanges a full-computer checkpoint between the current
revision and an adjacent-revision build fixture in both directions, entirely offline.

Ordinary CI tests the workspace on Linux and Windows, builds both native transports,
checks the FFI ABI and Java 21 JNI calls, packages and inspects each bundle, then
verifies the complete two-platform set and its checksums. One `CI` workflow in
`.github/workflows/ci.yml` handles branch pushes, pull requests, Runtime tag pushes
and manual runs with the same workspace, native and bundle verification scripts
under `tools/runtime-bundler/`. A Runtime tag push additionally validates the tag
identity and publishes the verified assets through a separate release job. Only after
successful publication does another job prepare the next development revision on `main`
and push its version commit. A normal fast-forward push preserves concurrent changes;
a rejected push fails the preparation job while the published release remains available.
The standard workflow token's push does not trigger another CI run.
Manual dispatch validates the candidate without publishing; its optional `tag`
input checks a requested identity against `runtime-version.toml`.
It publishes a durable GitHub Release only for a pushed tag matching `v0.X.Y`.

Runs for the same commit share a concurrency queue (`queue: max`) without cancelling
an active or pending publication. The first run builds and verifies both platforms.
Later runs reuse `runtime-verified-<sha>` only from a successful push of the same
workflow, repository and exact commit, with a nonexpired artifact. Tag identity,
bundle manifests and the original checksums are checked again before publication.
If no reusable artifact remains, the run performs full verification itself; API,
download or bundle verification errors fail the run. Pull-request artifacts never
serve as a release source. Both event orders (branch then tag, or tag then branch)
use the same policy. Manual runs may also reuse a verified push result.

Local release preparation is explicit:

```text
cargo xtask check
cargo xtask bump revision
cargo xtask release
git push origin main v0.9.1
```

`bump` updates the canonical version files (and FFI constant for an ABI change) and creates a local commit only when a new candidate is needed.
`release` runs formatting, Clippy, and workspace tests before creating a local
annotated tag. Neither command pushes or publishes anything. Archive names keep
the descriptive `compukter-runtime-*` prefix; GitHub publishes only after the
maintainer pushes the prepared `v0.X.Y` tag.

## Compact source paths

Source builds after Compukters issue [#704](https://github.com/CertifiedBadIdeas/Compukters/issues/704)
accept both legacy inline-path DEBUG and compact DEBUG selected by the module
DEBUG_PATHS section (`0x0111`). The indexed pool contains unique canonical UTF-8
relative paths in first-use order; every entry is referenced. Compact DEBUG
records are exactly seven little-endian u32 fields, with the final field holding
a pool index. Source positions and inline parents retain their existing meaning.
Pool bytes count against debug limits and are shared as artifact byte ranges.

DEBUG_PATHS is critical but nonsemantic (flags 1): older readers reject it,
while module semantic hashes and container format 3.0 stay unchanged. Semantic
Runtime ABI 1.15 and native C ABI 20 do not signal this reader capability.
Published 0.20.0 bundles lack it; consumers need updated source-built natives
until a new immutable Runtime release is published and pinned.

## Safepoint root ranges

Source builds after Compukters [#706](https://github.com/CertifiedBadIdeas/Compukters/issues/706)
also accept the critical nonsemantic SAFEPOINT_ROOT_RANGES module marker
(`0x0112`, flags 1, count 1). Its raw payload is encoding version 1 (u32), expanded
row count (u32) and canonical expanded indexed payload length (u64). It selects
range records in SAFEPOINT_ROOTS: function, block, first boundary and positive
run count (u32), reference count and reserved zero (u16), then reference pairs.

Admission reconstructs every boundary map with checked block bounds, counts,
per-function limits and a cumulative expanded-root byte budget against the
artifact-byte policy. Legacy decoding remains supported. Module hashing streams
the canonical expanded legacy payload to preserve imports and module identities.
GC execution and checkpoint coverage are unchanged. Older readers reject the
marker; updated source-built natives are needed until a new Runtime is published.

## Golden fixtures

The committed artifact v1 compatibility set lives in `tests/fixtures/`:

- `vector-a.cpkt` is the canonical minimal executable artifact;
- `two-module.cpkt` covers a resolved cross-module import;
- `language-runtime.cpkt` covers object and array operations, nullable
  references, control flow, a loop safepoint, and exception handling;
- `debug.cpkt` covers UTF-16 source ranges and inline ancestry;
- `host-runtime.code` covers coroutine and synchronous/asynchronous capability
  instructions as an indexed CODE payload.

Each artifact has a committed Markdown manifest; the host-runtime payload has a
matching manifest as well. Ordinary tests only read these files and prove that
their independently generated bytes, manifests, public verification results,
and decoded canonical encodings remain unchanged.

Golden files are rewritten only by this explicit ignored test:

```bash
cargo test --test golden_fixtures regenerate_committed_fixtures --locked --offline -- --ignored --exact
```

Review regenerated binaries and their manifests together before committing
them. CI intentionally runs only the read-only golden suite.

## Compukters integration

Compukters consumes this repository as its pinned
`host/compukter-vm` submodule. Runtime changes are committed in the submodule
repository first; the consuming repository then records the selected submodule
commit.

The VM must remain independent of Minecraft, NeoForge, Kotlin compiler
internals, and files outside its repository checkout.

Process capability ABI 3 adds asynchronous selector 3 `(String path, String encodedArgs) -> I32`
for explicit replacement. Success discards every task in the current frame and publishes one
`ProcessReplaced { previous, current }` outcome before any replacement instruction. Failure returns
an ordinary negative process status with a task-owned diagnostic and keeps the old execution alive.
Replacement receives a fresh scope, consumes the lifetime start budget, preserves stack depth and
steady aggregate reservations, and temporarily admits an extra session for rollback. Root replacement
updates the root artifact; nested replacement preserves the original parent's pending run. Native
C ABI 26 encodes tag 15 followed by old/new little-endian u64 scopes. ABI 2's three operations remain
admitted. Boot can replace itself with a shell instead of retaining a suspended boot heap.

Computer terminal input reserves Ctrl+C (key 67, CONTROL) to forcibly terminate the foreground command tree.
The fleet handles an accepted interrupt at a turn boundary, even when instruction credit,
advance count, worker time or frame authorization has expired. Each control turn closes one
child and emits its ordered ProcessExited event. The parent receives status 130 and needs
ordinary credit to run. Output backpressure and stop or detach fences still apply. A
checkpoint retains any pending termination scope. Restoration grants no execution credit.
An idle shell receives Ctrl+C to cancel its input; the shell/root remains live; repeat events do not terminate another command. Existing terminal-key
FFI/JNI calls and C ABI layouts are unchanged.

## Shared immutable programs

Live byte-identical artifacts normally share their decoded metadata and one immutable
`PreparedProgram`: prepared operations and lifecycle descriptors, function/frame/safepoint/dispatch tables,
payload-relative fields, static layout, literals and type metadata. Every session still
checks its own execution profile and capability/record schemas and derives heap-header-dependent
allocation layouts and mutable resident charges. Heap, stack, statics, type-initialization
state, tasks and host requests remain private to the machine.

A digest-indexed weak registry interns artifacts only after full verification with the caller's
limits and complete-container equality. Every live identity remains discoverable; there is no
live-entry eviction. Final artifact release removes its index entry. Parsing/verification is still
repeated for each incoming binary. Concurrent first preparation may build temporary candidates
outside global locks, then publishes one canonical program via `OnceLock`.

Ordinary execution uses the shared typed prepared stream described below. Optional experimental
representations are cached by shared program/mode; their mutable decode cache stays machine-owned.
Checkpoints contain logical state and rebuild admission against current profile/bindings;
no cache addresses or native layout pointers are persisted.

## Default prepared execution

Verification still reads the existing portable artifact. Shared program preparation lowers its instructions
into one program-wide, dense stream of 16-byte operations with checked physical frame offsets. Only the
allocation boundary is 64-byte aligned; short blocks occupy ranges in the same stream without per-block
padding or separate code allocations. Lifecycle operations index a sparse resolved-descriptor table.
Prepared operations do not retain an additional resolved instruction descriptor in ordinary builds.
Decoded verified metadata remains available for source/type/verification identity.

The default path prepares signed/unsigned arithmetic and comparisons, integer bit/shift operations,
scalar constants and moves, inline component construction/extraction/copies, jumps/Boolean branches,
and scalar/reference field and array access. It reuses canonical numeric semantics and retains heap
reference/type/null/bounds checks. Static initialization, calls, allocation/GC, text/matrix work, switches,
exceptions, tasks, channels and capability suspension retain their existing lifecycle handlers where
not covered by these operations. Every operation preserves one logical instruction and its original
block cost, attempt/retirement, safepoint, source position and checkpoint boundary.

## Baseline JIT

Both game transports enable `baseline-jit` through the FFI fleet feature. Computer
sessions, including child processes and restored frames, use the shared Cranelift
0.139.1 tier (Rust 1.97 or newer). Other builds can omit the feature. Execution
starts in the prepared interpreter and keeps it available for fallback. The host
selects the tier again during restore. Checkpoints contain only logical state.

Checked field and array prefixes are eligible even with just one to three operations.
Short numerical prefixes still need four operations or a qualifying connected region.
The first storage access performs the original heap, type, null and bounds
checks. An identical adjacent read can reuse the checked result when its
receiver and index have not been overwritten, including partial aliases.
The second instruction still retires and writes its own destination.

A prepared program lazily owns 256 hot-entry slots. Each entry probes its
hashed slot and one adjacent slot before falling back. Claims remain permanent
for the lifetime of the program. After 64 shared entry visits, a bounded
plan of up to 128 numeric/frame/checked-heap instructions can enter the process-wide queue
(capacity eight, one compiler thread). A full-queue rejection waits for a capacity-release
epoch; the next visit after queue progress may retry without reheating. A queue
position is reserved before building a plan; builders and queued jobs share the
eight-position capacity. Receiving a job returns its position before compilation.
Abandoned plans and canceled jobs return theirs through the same RAII permit.
The release epoch is sampled before capacity admission so progress racing ahead
of wait publication is not lost. A shared per-program pressure
gate defers other entries after Full, before they reserve memory or build plans;
a second check under the pending reservation closes concurrent producer races.
The gate is published before that reservation is released. It adds one AtomicU64
per prepared JIT program and no per-session fields. Retry eligibility still needs
an execution visit and does not guarantee FIFO admission or equal coverage.
Resource-denied slots wait for the corresponding global/program release epoch,
then must become hot again. Unsupported entries and compiler errors finish their
slots and retain interpretation. Plan construction and submission use a cold outlined helper; the ready native
entry retains its thin dispatch path. No compile
job owns a Guest heap, frame, host binding or strong program reference.
Untraced entries prefer connected regions spanning up to 16 outer blocks, including
loops, and up to 128 outer operations. The complete graph including
inline callees admits at most 48 blocks and 192 operations. A continuation inside a paid block can start a region.
Control-flow edges to the same block always target its full, charged entry.
Admission prefers a reachable native cycle, or an acyclic plan
that removes at least two dispatcher transitions on every exit path. Short
bridges before lifecycle operations retain the prefix tier. Inlining an eligible
direct call can also justify a region by removing both dispatch transitions. These are generic
profitability rules; no Guest function or benchmark identity is special-cased.
When two successors compete for room in an outer region, the planner can visit
the false successor first if both have warmup samples and the false successor
has at least half the hot threshold and four times the visits of the true one.
These are shared block counters, so the preference is a heuristic. A branch
block's first hot request fixes its preference before queue deferrals can reset
the counters. The hints use one byte per slot and do not enter checkpoints.
They only affect compilation order. Both Guest edges retain their original
destinations and accounting.

When a nested call cannot expand or has no native return, the planner can try
one alternative under the same limits. It leaves the enclosing non-entry
block to the interpreter, before charging that block or executing any of its
instructions. It keeps at most twelve exit candidates. A failed expansion
applies only to the same block and chain of call instructions, since another
path may have enough budget to inline the same helper. A child without a native
return in any planned target can share its exit across call sites. The alternative
must include more outer blocks on native cycles than the original, so a tie
keeps the original call paths. Only the selected plan enters the compiler queue.

Regions reuse the same slots, queue and module reservations; unsupported
successors exit to the ordinary executor before their block cost is paid.

A process-wide 16 MiB budget covers finalized page-rounded executable/readonly/data
mappings plus 64 KiB worst-case reservations for queued and compiling modules.
Successful compilation returns unused headroom; failures and cancelled jobs return
their whole reservation. A separate 2048-module limit bounds retained module metadata.
Each prepared program admits at most 64 modules, 512 KiB and one pending compilation;
these quotas prevent one program from occupying the global budget, without promising
equal coverage or priority among an unbounded set of programs. All admission and
release locks are cold-path global-before-program locks; native execution takes none.
The byte budget excludes compiler transient allocations, its one persistent
worker/stack, Cranelift code in the host executable and program-side metadata.
Each finalized module is immutable and shared; the last owner explicitly frees
its mappings after all borrowed calls end. There is no eviction/recompilation tier.

Native entry proves every operand fits the current frame. Single-block prefixes
require sufficient attempt/headroom budget for the entire prefix; smaller budgets
use interpretation. Connected regions instead check attempt limits and accounting
overflow inside generated control flow and charge each entered block exactly once.
Both kinds of entry use the existing prepared JIT lookup. Machine pays the first
block; generated headers check and pay subsequent entries, including backedges.
Region invocation state is constructed lazily only for a published region.
Each planned block segment proves that its complete instruction count fits the
remaining attempt limit and accounting headroom. A short segment budget returns
through the shared state/frame epilogue, then the ordinary prepared interpreter
executes the precise tail of that already-paid block. Fault guards retain exact
instruction counts; neither a second block charge nor a duplicate native slow
body is introduced. `jit-no-block-budget-untraced` keeps per-instruction native
budget checks as a cold benchmark control. Native-attempt telemetry excludes
instructions handled by the interpreted tail.

For short, non-trapping arithmetic loops the compiler can rotate a body and
its condition into a single path with the decision at the end. A one-block
backedge also qualifies. The initial test and a continuation inside an
already paid block use the normal path. At an unpaid entry the generated code
checks whether up to eight complete iterations fit both the retirement and
work limits, including counter headroom. It debits only completed iterations,
including the final comparison on an early exit. A failed check transfers
to the original per-block guards before any guest effect or charge.
The scalar path excludes calls, heap access, possibly trapping arithmetic and
branches without an immediately proven Boolean. No batch state survives
the native invocation.

The JIT can unroll a small integer body with a proven unit-step counter
and a signed constant upper bound. Wrapping Int multiplication by selected
constants next to powers of two can use shifts and additions or subtractions.

On little-endian x86-64 and AArch64, a separate guarded path handles
sequential IntArray reductions. A loop can compare the next index with
the array length or with a stable signed Int bound. Every group must fit
both the physical array and the logical bound. Short tails and out-of-bounds
accesses follow the scalar path at the original instruction.
The JIT reuses the ordinary load site's validated
span and checks the receiver and all eight indices before reading data.
A miss or partial window takes the original path. Addition, subtraction and
bitwise reductions can use 128-bit vectors. Recurrences with multiplication
between loads preserve the order of every element. Each native invocation
starts with empty span slots.

Read-only regions can reuse successful field reads, type tests and non-null
cast checks within a single native invocation. A bounded stack table compares
the full receiver and separates field IDs, cast targets and type tests. Both
positive and negative test results can be reused. A negative test never
authorizes a cast. A collision costs a miss.

When a region and its inlined calls use multiple full-width fields of one
declaring type, they can share one table bank for that type. Preparation
records the verified field kinds and offsets. A checked access supplies
the payload start only if the actual allocation covers the declaring
type's entire layout. A hit requires the same nonzero receiver and adds
the current field's displacement to the payload start. The generated code
reloads the arena base and performs the access in Guest order.

For a cast targeting the same declaring type, the compiler may share the
field bank when the interpreter has observed a diverse set of receivers.
The program's JIT state holds 64 advisory samples of eight bytes each.
A sample records the target type and a 32-bit bitmap of receiver hashes.
At least 12 occupied bits qualify a target. Hash and slot collisions can
reduce coverage. Samples carry no access rights, do not affect accounting
and are never serialized.
Each set stores the last validated receiver, a payload bias and a bitmap
of validated offsets. The tag and bit together identify the full reference.
The bias is constant for all managed objects in a heap with the same header
format. Replacing a tag discards its bitmap. The bank size is unchanged.

A successful cast can publish a checked object span to later field accesses.
A valid cast without a usable span still succeeds. The consuming field then
checks its own receiver at its original instruction. A field span can also
prove a later cast to the same owner. Neither proof authorizes a reference
assignment or survives a native return.

Within a region, a successful lookup can also supply the payload offset
directly to later field accesses. Copies and casts preserve the receiver.
A join retains the offset only when every incoming path supplies the same
source. Overlapping frame writes, calls and backedges discard the proof.
Regions with batched loops limit this reuse to individual blocks. A helper
that cannot validate the full layout leaves later accesses on the checked
path. An offset carries no permission to assign a reference.

Regions with stores never cache mutable field contents in the table.
Reference loads recheck null unless the verified field allows it. Stores require
a separate proof that the value is assignable to the destination. Loop
preheaders keep their dedicated span slots. All entries expire on return
from native code, before any allocation, relocation or restore.

For supported 32-bit operations the compiler gives each computed value an
identity that survives copies. It tracks signed intervals and drops bounds
when an operation might wrap. Small read-only calls can use validated slots
and follow either arm of a branch without materializing a callee frame.
Each arm inherits only its dominating facts. A bounded expansion keeps the
arms separate through shared tails, then joins results and counters at the
caller. Unsupported paths, backedges and failed guards take the original
call with its normal suspension points. Budget checks cover the actual
blocks on the chosen path, including nested Boolean checks.

Preparation reuses equal resolved field descriptors within a window of 32
descriptors. Within a native region, a saved scalar can replace an equivalent
load while a copy of that value is live. A successful full-width 32-bit
numeric field write can also supply the next value. Potentially aliased
writes invalidate cached contents, even when the receiver slots differ.
Verified non-overlapping field byte ranges preserve independent reads.
Different field IDs alone cannot prove this because descriptors can recur.
Array lengths and elements at provably disjoint indices can survive.

Only forward edges to single-predecessor blocks inherit these facts. Calls,
joins, backedges and unknown frame effects end this analysis. Successful
casts preserve reference identity. A nullable cast alone cannot prove a
non-null result. A successful type test proves both facts on its true edge.
A validated span still checks the receiver. Its index check can be omitted
after a successful access with the same receiver and index, or after a
nonnegative index was proven strictly below that array's length. Instructions
retain their original positions and charges, including on short slices.

The same value identities track induction variables and integer reductions
through temporary slots. A grouped reduction must reconstruct every final
scratch value. It checks the invariant array receiver once on entering the
grouped loop, then checks the window and budget for each group.

Short numeric loops can also use validated spans for multiple field and
array loads and stores. Each receiver must have the same value at the
backedge. After a successful scalar access, the preheader checks each
receiver and any proven index interval against its own live span. For an
index with a constant stride, widened endpoint checks cover up to eight
iterations at a time, including descending traversal. A failed guard
resumes at the unpaid block before any group effects. The loop condition
still runs on every iteration, even if it depends on an updated value.

The generated loop can keep lengths, unchanged fields and constant-index
loads outside the repeated body. Array stores block such load reuse unless
their index ranges are disjoint. Potential aliases retain the original
order of reads and writes. Calls, trapping arithmetic, reference elements
and narrow packed arrays keep their existing checks.

Conditional groups may span several blocks. The entry must branch and all
exits must lead to the same successor. Cutting edges to the entry must
leave an acyclic body of at most 64 operations inside the existing region
limits. A guard checks enough quota, retirement space and counter headroom
for every path through eight iterations. Each executed block contributes
only its own instructions and cost. Short groups resume at the unpaid
header with the exact totals of the previous group.

At a join, equal register definitions keep their identity. A differing pair
receives a fresh SSA name and the enclosing range of both inputs. A load
can use a merged value when the same typed address is available along
every incoming edge. A possible aliasing write kills that proof, including
a write on just one arm. Payload values never carry over the backedge.
Boolean operations require canonical input bits. Int division and remainder
can use a constant divisor proven on every path. Zero and signed minus one
keep ordinary checked execution. The original code handles unsupported
cycles, calls, cold spans and unproven accesses.

Within an uninterrupted scalar cycle the JIT can defer NaN normalization until the loop
exits or returns to exact budget checks. It tracks arithmetic results and
copies in non-overlapping promoted slots. The set must be identical after
the first and second iterations. Integer uses of those bits, overlapping
accesses or ambiguous copies keep per-operation normalization. Raw input
payloads and signed zeros survive copies unchanged.

On little-endian x86-64 and AArch64 the JIT can keep independent Float or
Double accumulators in 128-bit vectors across batches. It recognizes runs
of additions, subtractions or multiplications by per-lane constants with
shared scratch slots. A proven unit increment and signed constant upper
bound allow eight iterations to be unrolled after a widened trip check.
Partial groups retain the exact block checks. No operations are reassociated.
Signed Int conversions to and from Float and Double, and unsigned Int
conversions to floating point, can stay inside the region. Conversion to
Int saturates and maps NaN to zero.

An invocation-local stack record publishes remaining budget, exact block/instruction,
attempts and fixed/block counters on every exit. Traced sessions retain the ordinary
trace-preserving path; no native state is persisted. Checked division, Bool/Char and branch
failures publish exact PC/attempts with preceding writes preserved. Floating point
retains canonical NaNs and separate multiply/add semantics. An invocation borrows one image and heap.
Checked Rust helpers can reuse validated spans for two arrays and two objects,
keyed by receiver identity and, for fields, the declaring type.

On 64-bit little-endian hosts, up to 24 static sites per invocation
(including inlined code) can reuse checked layout or receiver information.
Each site has one fixed operation and field or element type. A successful
checked access records the live receiver, payload offset and length.
Stores change contents but cannot move, resize or retype a live allocation.
Every subsequent access still requires the same nonzero receiver. Array
indices require an unsigned bounds check, a covering range guard or a
dominating proof for that exact access before address calculation.
The generated code reloads the current payload bits, even through aliases.
The arena base is refreshed after each Rust helper, so no borrowed payload
address is reused across a helper call. The same receiver can also reuse
a successful cast or a guarded dispatch decision at the same site.

The direct path supports full-width Int, Long, Float and Double stores
and guarded reference stores. For references the helper first checks
assignability, including nullability, and performs the store. Only a
successful write can admit that reference into the assignment table.
The generated code compares the full value bits and a nonzero field site
or the exact array receiver. A field site fixes the declared type even
across different owners. Array stores still check the receiver and bounds.
An empty entry cannot admit a null assignment. A lookup never replaces
the separate layout proof for the destination.

Each native region that uses reference stores reserves one 512-byte
stack table per destination kind (fields and arrays), shared by inlined
calls. Collisions and unavailable span slots fall back to checked helpers.
Packed elements use their existing checked paths. All proofs expire on
native exit, before allocation or GC can reuse an address.
Shared code contains no instance addresses or heap packing. A failed callout exits at its exact PC
with earlier frame and heap writes retained. Allocation, initialization, host
operations, GC and general calls remain interpreter boundaries.

Admission selects a guarded target for eligible virtual and interface calls.
It tries the declared receiver class, then a sole concrete receiver in the
dispatch table. The interpreter checks the actual class before reusing the
argument transfers. A mismatch uses the original registers and dynamic
lookup, including overrides.

The JIT keeps a 1 KiB receiver profile per shared image. Each of 64
slots belongs to one code offset and records the first three distinct
runtime type IDs observed there. A colliding site gets no sample. Hints
contain no object handles, never enter checkpoints and cannot authorize
a call. The compiler resolves each candidate against the immutable
dispatch table and derives argument transfers from its own frame layout.
Every accepted target counts against the shared expansion limits. Failed
attempts also count against a separate planning limit of 36 per pass.

A polymorphic site checks cached non-null receiver identities for all
its targets before consulting the heap. This cache lasts for one native
invocation. Only the selected method contributes to the Guest counters.
An unobserved, unsupported or fourth type can still use ordinary dispatch.
Already compiled regions keep their original guarded targets.
Native code checks the live managed receiver
before charging the call or writing its frame. Inside a paid block a miss
resumes at the call instruction. If a dispatch opens a successor or an
inlined child block, the guard runs before block payment. A miss there
resumes at PC zero with all active frames intact. The initial native
entry still needs a supported prefix before the first call.

A region can inline up to twelve call targets. The first four levels allow
control flow. Levels five through eight require single-block callees.
Several calls can share a paid outer block, including adjacent calls.
For call-first successors, the region checks the retirement limit before
paying the block and enters the child frame before checking its quota.
Each expansion reserves space for the callee and the
following prefix before committing to the plan. A callee can have up to 16 blocks and a 96-byte frame, with
at most eight scalar or reference arguments and a numeric, reference or Unit result.
A reference return copies the managed value using the verified single-component
layout. Integer hashing uses a bit-preserving copy with its original instruction cost.
The compiled part is limited to 64 operations. Boolean and Char arguments
are checked before frame creation. Every expansion counts against the shared region limits. Branches,
loops, checked arithmetic, type tests, checked casts and checked heap operations are eligible.
A callee can branch to an omitted block containing allocation or a throw,
even if every successful path leaves native execution before returning. The interpreter enters that block at PC zero with a materialized
stack, before its first charge or effect. Local exception handlers and
callee initialization keep the ordinary call path.

Inline execution requires already observed stack depth, available frame
records and backed free storage disjoint from the caller.
Calls over supported 32-bit values can share a single SSA expression
graph across an acyclic control flow graph. Only pure, non-trapping
operations qualify. Branch predicates select values at joins and early
returns. Every incoming path must supply each value read after a join.
Equal costs on complementary branches count once in the budget guard.
The guard covers the upper bound on work. The published counts
include only the selected path, even for nested calls returning Unit.
Loops, omitted edges and unsupported operations use normal inline execution.
Nested receiver checks must trace back to caller inputs.
One nested polymorphic site can split this graph into separate scalar
paths. More sites use the regular inlined control flow to bound code growth.
All required type checks and aggregate cost checks precede the only
observable write, the outer result. A miss or short quota resumes at the
original call. For a call-first successor the aggregate guard also covers
block entry so a failed guard leaves the successor unpaid. No intermediate frame needs to be
written on success. A non-trapping scalar leaf can also use an aggregate
budget check. Other callees check block entry and recheck the caller's remaining
budget on return. A short callee block exits before payment. Each native
exit identifies the active call chain using immutable module metadata.
The executor publishes those frames and the exact PC before handling a
fault, suspending or continuing in the interpreter. Prior writes stay in
place. The checkpoint format contains only ordinary VM state. Free frame
regions keep their allocation headers. Checkpoint serialization writes
zeroes for their unused payloads so scratch from an earlier call cannot
change a snapshot when compiled execution elides that call frame.

Native regions can promote up to 64 exact ranges of the outer Guest frame
to typed SSA variables. Regions with heap operations or inlined calls use
promotion when a loop is present and the graph, including all inlined
targets, fits below the single-region block limit.
Prefixes, partially overlapping ranges and copy-only temporaries stay in
memory. Equal-width aliases share a variable through lossless bitcasts.

Guarded field and array accesses, batched loops, dispatch and inlined
argument and result transfers use the same bindings. A checked Rust helper
receives its current inputs in the frame. Only success replaces the result
binding. Callee frames remain memory-backed for suspension inside a call.
Every exit materializes written outer variables, including dead values
and writes before a fault. No SSA state survives the native invocation.
The benchmark-only `jit-no-ssa-untraced` mode disables
this cold compilation choice in the same executable for controlled comparisons.
