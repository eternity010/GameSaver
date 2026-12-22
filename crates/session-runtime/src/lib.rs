pub mod error;
pub mod lock_check;
pub mod orchestrator;
#[cfg(windows)]
pub mod pipe_client;

pub use error::SessionError;
pub use lock_check::{
    find_locking_processes, is_process_alive, probe_file_readable_non_exclusive, FileLockProbe,
    LockingProcessInfo,
};
pub use orchestrator::{
    ActiveSessionView, ExitRetryConfig, ExitedSessionTask, HotSnapshotConfig, LaunchOptions,
    LaunchOutcome, SessionCandidateDigest, SessionExitDiagnostics, SessionNotification,
    SessionOrchestrator,
};
#[cfg(windows)]
pub use pipe_client::DaemonPipeClient;
