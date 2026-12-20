use gamesaver_ipc_proto::IpcError;
use gamesaver_rule_engine::RuleEngineError;
use gamesaver_save_vault::VaultError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SessionError {
    #[error("游戏主程序不存在：{0}")]
    ExecutableNotFound(String),

    #[error("启动游戏进程失败：{0}")]
    LaunchFailed(String),

    #[error("存档文件被其他进程持续锁定（{holders}），请关闭相关进程后重试")]
    FilesPersistentlyLocked { holders: String },

    #[error("连接 Daemon Named Pipe 失败：{0}")]
    DaemonConnect(String),

    #[error("IPC 通信错误：{0}")]
    Ipc(#[from] IpcError),

    #[error("Vault 错误：{0}")]
    Vault(#[from] VaultError),

    #[error("规则引擎错误：{0}")]
    RuleEngine(#[from] RuleEngineError),

    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
}
