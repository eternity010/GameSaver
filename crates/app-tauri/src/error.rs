use gamesaver_body_archive_ext::BodyArchiveError;
use gamesaver_rule_engine::RuleEngineError;
use gamesaver_save_vault::VaultError;
use gamesaver_session_runtime::SessionError;
use gamesaver_sync_engine::SyncError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppErrorPayload {
    pub code: String,
    pub message: String,
    pub recoverable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl AppErrorPayload {
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        recoverable: bool,
        detail: Option<String>,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            recoverable,
            detail,
        }
    }

    pub fn validation(msg: impl Into<String>) -> Self {
        Self::new("VALIDATION_ERROR", msg, true, None)
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new("INTERNAL", msg, true, None)
    }
}

impl From<VaultError> for AppErrorPayload {
    fn from(err: VaultError) -> Self {
        match &err {
            VaultError::GameNotFound(_) => {
                Self::new("GAME_NOT_FOUND", err.to_string(), false, None)
            }
            VaultError::CorruptedCasObject { .. } | VaultError::MissingCasObject(_) => {
                Self::new("CORRUPTED_CAS", err.to_string(), false, None)
            }
            _ => Self::new("INTERNAL", err.to_string(), true, None),
        }
    }
}

impl From<RuleEngineError> for AppErrorPayload {
    fn from(err: RuleEngineError) -> Self {
        Self::new("VALIDATION_ERROR", err.to_string(), true, None)
    }
}

impl From<SessionError> for AppErrorPayload {
    fn from(err: SessionError) -> Self {
        match &err {
            SessionError::FilesPersistentlyLocked { holders } => Self::new(
                "FILE_LOCKED",
                err.to_string(),
                true,
                Some(holders.clone()),
            ),
            SessionError::DaemonConnect(_) => {
                Self::new("DAEMON_UNAVAILABLE", err.to_string(), true, None)
            }
            _ => Self::new("INTERNAL", err.to_string(), true, None),
        }
    }
}

impl From<SyncError> for AppErrorPayload {
    fn from(err: SyncError) -> Self {
        match &err {
            SyncError::PassphraseRequired | SyncError::BadPassphrase => {
                Self::new("E2E_LOCKED", err.to_string(), true, None)
            }
            SyncError::RateLimited(_) => {
                Self::new("REMOTE_RATE_LIMITED", err.to_string(), true, None)
            }
            _ => Self::new("INTERNAL", err.to_string(), true, None),
        }
    }
}

impl From<BodyArchiveError> for AppErrorPayload {
    fn from(err: BodyArchiveError) -> Self {
        match &err {
            BodyArchiveError::Cancelled => {
                Self::new("TRANSFER_CANCELLED", err.to_string(), true, None)
            }
            BodyArchiveError::InsufficientDiskSpace { .. } => {
                Self::new("INSUFFICIENT_DISK_SPACE", err.to_string(), true, None)
            }
            BodyArchiveError::TransferAlreadyRunning(_) => {
                Self::new("TRANSFER_ALREADY_RUNNING", err.to_string(), true, None)
            }
            BodyArchiveError::TransferNotFound(_) => {
                Self::new("TRANSFER_NOT_FOUND", err.to_string(), false, None)
            }
            _ => Self::new("INTERNAL", err.to_string(), true, None),
        }
    }
}
