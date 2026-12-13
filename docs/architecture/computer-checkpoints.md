# Logical computer checkpoints

The Rust checkpoint API and C ABI 30 expose bounded logical capture and restoration through both JNI and FFM. World-store methods provide atomic publication and consumption; host integrations own freeze, world-action settlement, resource rebinding and activation.

Rust owns the logical execution payload. It stores verified executable bytes for the root and every live child, execution profiles and process limits, admitted capability identities, machine and session state, terminal and canonical input, redstone waits, exact writable-root namespace generation and immutable file bytes, and open handle generations. Admission rebuilds execution images from verified artifacts and checks state against those images and trusted host configuration. Rust layouts, addresses, allocation capacities, and process-local machine identity are not persisted.

The execution envelope has a fixed 84-byte little-endian header: `CPKTHIB\0` (8 bytes), format version (u32, currently 10), runtime/schema identity (SHA-256, 32 bytes), computer ID (16 bytes), filesystem generation (u64), execution length (u64), and host descriptor length (u64). Execution and opaque host descriptor bytes follow, then SHA-256 over the complete header and both payloads. Runtime identity hashes the schema identity, a zero byte, and the native C ABI as a little-endian u32. The ABI comes from the canonical Runtime minor component; `cargo xtask check` verifies agreement with the exported FFI ABI. Package revisions do not participate in identity. The earlier development identity based on the full package version is rejected; no legacy fallback is admitted. Any incompatible constituent codec or meaning change requires an ABI increment and an appropriate format/schema version change before persisted admission is exposed. A revision must preserve checkpoint compatibility in both directions.

Readers reject unsupported identity/version, another computer ID, checksum failure, truncation, trailing bytes, inconsistent filesystem generation, oversized payloads, and allocation budget exhaustion. The execution decoder also applies depth limits and contextual validation. Host descriptor interpretation and resource rebinding remain host responsibilities; native decoding alone never authorizes dispatching saved external requests.

The full filesystem payload is self-contained. Reattaching a persistent filesystem requires the exact trusted namespace generation and contents. A newer filesystem must not silently replace the namespace belonging to saved execution. Internal publication flushes the requested filesystem generation and requires it to equal the durable generation before replacing `computers/<id>/execution`. Saving writes a temporary file, syncs its data, renames it over the prior publication and syncs the parent directory. Store close serializes with these operations. Interrupted temporary files never become visible publications; a later save replaces them. Reads bound the file size before allocating and reject symlinks and tombstoned computers. Discard syncs removal, allowing the eventual host lifecycle to consume a snapshot before issuing world actions.

A full-computer test closes and reopens the store, rebuilds execution against its recovered filesystem, and resumes the same instruction/accounting state. A separate producer/consumer subprocess test restores a live managed heap and queued terminal input in a fresh process, then finishes with the uninterrupted result and retirement count. A subprocess crash test covers every atomic write phase and successful retry over an abandoned temporary file. Ordinary CI additionally runs `tools/runtime-bundler/verify-revision-compatibility.py`: it builds the current revision, prepares an adjacent package revision in an isolated offline build fixture, builds that revision and exchanges this full-computer checkpoint in both directions. Each subprocess checks its compiled package version before running. These are process interruption tests, not simulated power-loss durability evidence. Host settlement, consumption/reset policy, retained world-save generations and lifecycle wiring remain prerequisites for a supported durable contract.

Pending compilation retains the exact validated source bytes captured when the request was issued. Reconstruction uses that immutable input even if the filesystem source changed while compilation was pending; the original source/output revision guards still decide whether publication is stale.

`ComputerMachine::checkpoint` captures execution and opaque host descriptor bytes within `ComputerCheckpointLimits`. `restore_checkpoint` requires a `ComputerRestoreEnvironment` containing the expected computer ID, profile, process limits, freshly resolved capability schemas, filesystem and initial file capability. It returns a machine and host descriptors without executing Guest code. The caller must freeze and settle host actions before capture, validate/rebind restored descriptors, and durably consume the snapshot before advancing restored execution. Native admission does not enforce those host lifecycle obligations.

## Native transport (C ABI 30)

Five exports are appended to the existing transport: `compukter_checkpoint_save`, `compukter_checkpoint_restore`, `compukter_checkpoint_discard`, `compukter_checkpoint_host_size`, and `compukter_checkpoint_host_copy`. There are 50 exported functions, including explicit system installation. JNI uses Java 21 arrays; FFM uses caller-owned native buffers. Both check the exact ABI version before calls. No input pointer is retained.

Save accepts a session handle, store handle, fixed 16-byte computer ID and at most 4 MiB of opaque host descriptors. The session must belong to that store and ID. Restore accepts a store, ID, trusted installation-image bytes and current capability schemas. It returns the existing 9-byte creation wire with a fresh opaque session handle. A short output reports the required width before admission or handle publication. Restore does not execute Guest code or remove the durable snapshot.

Status 43 means no checkpoint, 44 incompatible context or format, 45 corrupt state/integrity, and 46 a checkpoint size/allocation limit. JNI/FFM map absence to a nullable restoration and the other three to typed checkpoint failures. Corruption never falls back to boot. Existing store/handle failures retain their existing codes. Host size/copy exposes the validated opaque descriptors for host rebinding; short copy reports the actual size without writing bytes. The descriptor cache is released after the first successful advance. The caller must bind descriptors and durably discard the publication before that advance, or explicitly discard on reset.

Computer filesystem admission flushes its last admitted generation before reading recovery state. Immediate reboot must not reopen an older on-disk namespace or replace pending generation bookkeeping with that older state. Native I/O stays on the persistence worker; admission waits for its barrier. This does not authorize concurrent writers for one computer identity.

## Guest filesystem transfers

Filesystem capability ABI 2 retains process-owned immutable read snapshots, sorted directory-name snapshots, guarded move sources and private append-only replacement drafts. Checkpoints preserve their non-reused positive IDs, positions, pinned bytes, staged bytes, destination revision guards and poisoned-write state. Restore validates IDs, paths, rights, ordering, positions, file sizes and aggregate storage/handle limits against the trusted filesystem configuration. Captured read content may legitimately outlive its path. A draft is never published by capture, close or process exit; commit alone performs the native guarded atomic replacement. A failed append poisons the draft so a later commit cannot publish a prefix. These additions require native ABI 23 and logical checkpoint envelope/schema 3; ABI 22 checkpoints are incompatible and retain their filesystem through cold boot.

Terminal history is retained in logical envelope/schema 5 (Runtime 0.24.0), bounded to 512 complete rows.
Restore validates history cells, alignment, retained row identity and capacity. Older checkpoint schemas
remain incompatible and use the existing filesystem-preserving cold-boot fallback.

## Writable root storage (Runtime 0.25.0)

Logical envelope/schema 6 includes the entire mutable filesystem. No packaged-image identity or readonly ROM subtree is restored separately. A newer installation package therefore does not change a restored machine. Namespace checkpoints and journal records use version 2 and include every root descendant, with parent directories encoded explicitly. Flat bounded batch journal records publish system updates atomically after all referenced file objects are durable. Old namespace and execution formats are rejected rather than migrated.

C ABI 25 removes the former checkpoint-restore boot flag: direct and booted programs own the same private writable root. Restore admits the captured program and current capabilities without selecting another namespace policy.

## Process replacement (Runtime 0.26.0)

Envelope/schema 7 permits a nonzero root execution scope after explicit replacement. Every live
scope remains unique, strictly increases down the process stack and is below the lifetime start
counter. Root executable authority describes the current replacement, without retaining the retired
root artifact. A nested replacement preserves its parent's suspended run request. Retired work is
included in cumulative counters, while retired tasks, pending I/O, drafts and external routes are
absent. The host receives one atomic old/new scope outcome before it can save the machine; host
scope descriptions and addon/timer ownership must be updated before checkpoint publication.

## Demand-grown heap (Runtime 0.27.0)

Envelope/schema 8 stores the initialized heap prefix and its full logical quota separately.
Each new heap backs at most 4 KiB, then grows geometrically up to its granted quota before
allocator mutation. Only the terminal free block may span unbacked bytes; all block headers,
free-list links and allocated payloads, including incomplete reservations, must be backed.
Restore rejects violations and preserves the saved prefix length. Subsequent allocation can
grow the buffer without changing logical Ref32 offsets. Allocation capacity is not serialized.
C ABI 27 marks the incompatible persisted-state contract; older execution envelopes use filesystem-preserving cold boot.

## Demand-grown frames (Runtime 0.28.0)

Envelope/schema 9 stores the frame arena's logical quota and initialized byte prefix separately,
plus lazy record vectors for the active stack and each task slot. Restore preserves the prefix
and initialized record lengths, checks every depth against its buffer and admitted call limit,
and validates scheduler ownership and EMPTY tails. All live frame bytes and free-list headers
must be backed. Only the terminal free region may span unbacked bytes. Partition, overlap,
quota and header bounds remain mandatory. Static storage uses the same allocator but backs its
entire reservation.

Arenas initially back only an eight-byte free header. Growth precedes allocator mutation and
uses max(required bytes, twice the previous prefix, 256), capped by the quota. Frame offsets stay
stable. Record buffers grow geometrically within the call limit. Cooperative switches exchange
owned vectors without allocation or copies; suspended-task GC scans retain logical task/depth
order. Storage-plan counters remain admitted upper bounds, including task-vector descriptors;
benchmark-only counters distinguish backing from capacity. Neither arena nor record buffers
shrink during execution. C ABI 28 marks this incompatible persisted-state encoding.


## Supervised processes

Envelope 10 stores the runnable cursor, stable PIDs, ownership, pending mailbox receives, bounded messages, recent exits and logs. A process scope identifies one executable lifetime. Replacing an executable preserves its PID and retires its resource scope. A restored service retains its endpoint and pending receive. An older incompatible execution envelope selects a cold boot with the same filesystem.
