#![allow(dead_code)]

mod array_copy;
mod channel;
pub(crate) mod checkpoint;
mod error;
mod external_roots;
mod frame;
mod gc;
mod heap;
mod heap_ops;
mod host;
mod image;
#[cfg(feature = "baseline-jit")]
pub(crate) mod jit;
mod layout;
mod machine;
mod math;
mod matrix;
mod numeric;
mod prepared;
#[cfg(feature = "execution-prototype")]
pub(crate) mod prototype;
mod record;
mod requests;
mod session;
mod task;
mod text;
mod value;

pub use error::{
    AdmissionError, DiagnosticError, EntryArgumentLimit, GuestTrap, ResidentStorageComponent,
    RunError, VmFault,
};
pub use host::{
    AccountingSnapshot, AdvanceOutcome, CapabilityBinding, EntryArgumentLimits, EntryValue,
    ExecutionProfile, HostArguments, HostFailure, HostFailureKind, HostMergeEntry,
    HostMergeEntrySource, HostMergeGroup, HostMergeSchema, HostRecordField, HostRecordMember,
    HostRecordScalar, HostRecordSchema, HostRecordValue, HostRequestBatchView, HostRequestView,
    HostResponse, HostValueInput, HostValueType, HostValueView, ManagedAllocationFailure,
    OperationSchema, OwnedHostFailure, QuotaExhaustion, QuotaKind, RequestId, ResumeError, TaskId,
    MAXIMUM_HOST_BYTE_ARRAY_BYTES, MAXIMUM_HOST_FAILURE_DETAIL_BYTES,
};
pub(crate) use image::{prepare_program, PreparedProgram};
pub(crate) use machine::FailureStack;
pub use session::Session;

#[cfg(test)]
pub(crate) mod fixtures;
#[cfg(test)]
mod gc_tests;
#[cfg(test)]
mod heap_tests;
#[cfg(test)]
mod requests_tests;
#[cfg(test)]
pub(crate) mod session_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod text_tests;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct FunctionKey {
    pub module: u32,
    pub function: u32,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct TypeKey {
    pub module: u32,
    pub ty: u32,
}

#[path = "checkpoint/keys.rs"]
mod checkpoint_state;
