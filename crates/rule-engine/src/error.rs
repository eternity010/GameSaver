use thiserror::Error;

#[derive(Debug, Error)]
pub enum RuleEngineError {
    #[error("无效的路径模板 `{template}`：{reason}")]
    InvalidPathTemplate { template: String, reason: String },

    #[error("路径安全校验失败 `{path}`：{reason}")]
    UnsafePath { path: String, reason: String },

    #[error("注册表路径安全校验失败 `{path}`：{reason}")]
    UnsafeRegistryPath { path: String, reason: String },

    #[error("缺少变量 `{var}`，无法展开模板 `{template}`")]
    MissingVariable { var: String, template: String },

    #[error("YAML 解析或序列化失败：{0}")]
    Yaml(#[from] serde_yaml::Error),

    #[error("JSON 解析失败：{0}")]
    Json(#[from] serde_json::Error),

    #[error("二进制索引编解码失败：{0}")]
    BinaryCodec(String),

    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),

    #[error("插件规则无效 `{plugin_id}`：{reason}")]
    InvalidPlugin { plugin_id: String, reason: String },

    #[error("远端知识库拉取失败：{0}")]
    ManifestFetch(String),
}
