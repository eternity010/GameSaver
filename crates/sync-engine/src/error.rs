use gamesaver_rule_engine::RuleEngineError;
use gamesaver_save_vault::VaultError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("远端对象不存在：{0}")]
    NotFound(String),

    #[error("远端后端不支持该操作：{0}")]
    UnsupportedOperation(String),

    #[error("远端存储认证失败或令牌已过期：{0}")]
    AuthFailed(String),

    #[error("远端触发限流（重试次数已耗尽）：{0}")]
    RateLimited(String),

    #[error("远端存储 IO 失败：{0}")]
    Storage(String),

    #[error("端到端加密口令或恢复密钥无效")]
    BadPassphrase,

    #[error("需要提供同步口令以解锁端到端加密仓库")]
    PassphraseRequired,

    #[error("加密信封或密文完整性校验失败：{0}")]
    CryptoIntegrity(String),

    #[error("Packfile 损坏或格式无效：{0}")]
    CorruptedPack(String),

    #[error("本地仓库处于脏状态，自动快进已跳过以保护未提交进度")]
    WorkspaceDirty,

    #[error("冲突分支不存在或状态无效：{0}")]
    InvalidConflictState(String),

    #[error("传输任务已取消")]
    Cancelled,

    #[error("编解码失败：{0}")]
    Codec(String),

    #[error("Vault 错误：{0}")]
    Vault(#[from] VaultError),

    #[error("规则引擎错误：{0}")]
    RuleEngine(#[from] RuleEngineError),

    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
}
