//! Worker Host 的公共端口。传输、进程控制和代次实现保留在插件中。
pub mod protocol;
pub use protocol::*;
mod fault;
pub use fault::*;
mod data;
pub use data::*;
mod io;
pub use io::LocalWorkerIo;
mod api;
pub use api::*;
pub const MAX_MODEL_INPUT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_MODEL_FRAME_BYTES: usize = MAX_MODEL_INPUT_BYTES + 4096;
pub mod rpc {
    pub use crate::{
        LocalWorkerIo, ReadOnlyWorker, WorkerCandidateProfile, WorkerCandidateSource,
        WorkerHostObservation, WorkerReadError, WorkerReadiness, WorkerRpcConfig,
    };
}
pub mod remote {
    pub use crate::{MAX_MODEL_FRAME_BYTES, MAX_MODEL_INPUT_BYTES};
    pub use crate::{
        MeasuredText, MigratedWorkerState, ReadOnlyRemote, RemoteError, RemoteHealthConfig,
        StatefulTextReply, StatefulTextSnapshot, WorkerProbeState, WorkerStateMigration,
        WorkerStateSnapshot,
    };
}
