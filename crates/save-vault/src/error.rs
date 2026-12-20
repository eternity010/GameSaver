use gamesaver_rule_engine::RuleEngineError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VaultError {
    #[error("游戏不存在：{0}")]
    GameNotFound(String),

    #[error("游戏 `{0}` 尚未配置生效的存档规则")]
    ActiveRuleNotFound(String),

    #[error("快照不存在：{0}")]
    SnapshotNotFound(String),

    #[error("分支不存在：{game_id}/{branch}")]
    BranchNotFound { game_id: String, branch: String },

    #[error("分支已存在：{game_id}/{branch}")]
    BranchAlreadyExists { game_id: String, branch: String },

    #[error("非法分支名 `{0}`")]
    InvalidBranchName(String),

    #[error("CAS 对象缺失：{0}")]
    MissingCasObject(String),

    #[error("CAS 对象完整性校验失败 `{hash}`：{reason}")]
    CorruptedCasObject { hash: String, reason: String },

    #[error("范围 `{scope_id}` 触发熔断上限：{reason}")]
    ScopeCircuitBreaker { scope_id: String, reason: String },

    #[error("注册表操作失败：{0}")]
    Registry(String),

    #[error("原子恢复失败（已尝试回滚至 pre_restore={pre_restore_id}）：{reason}")]
    RestoreFailed {
        pre_restore_id: String,
        reason: String,
    },

    #[error("规则引擎错误：{0}")]
    RuleEngine(#[from] RuleEngineError),

    #[error("SQLite 错误：{0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("YAML 错误：{0}")]
    Yaml(#[from] serde_yaml::Error),

    #[error("编解码错误：{0}")]
    Codec(String),

    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
}
