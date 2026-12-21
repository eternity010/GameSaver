use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const ETW_SESSION_NAME: &str = "GameSaverNext-LiveKernel-v1";
pub const KERNEL_PROCESS_PROVIDER_GUID: &str = "22FB2CD6-0E7B-422B-A0C7-2FAD1FD0E716";
pub const KERNEL_FILE_PROVIDER_GUID: &str = "EDD08927-9CC4-4E65-B970-C2560FB5C289";
pub const KERNEL_REGISTRY_PROVIDER_GUID: &str = "70EB4F03-C1DE-4F73-A051-33D13D5413BD";

pub const KERNEL_PROCESS_KEYWORDS: u64 = 0x10;
pub const KERNEL_FILE_KEYWORDS: u64 = 0x1EB0;
/// CloseKey (0x0001) | SetValueKey (0x0100) | DeleteValueKey (0x0200) | CreateKey (0x1000) | OpenKey (0x2000)
/// 剔除高频只读噪音 QueryValueKey (0x0400) 与 EnumerateKey (0x0800)，保留句柄打开/关闭以解析空 KeyName
pub const KERNEL_REGISTRY_KEYWORDS: u64 = 0x3301;

#[derive(Debug, Error)]
pub enum SensorError {
    #[error("启动内核 ETW 会话失败（需要管理员权限或系统服务）：{0}")]
    EtwStartFailed(String),

    #[error("切换 ETW Provider 失败：{0}")]
    ProviderToggleFailed(String),

    #[error("ETW 传感器未处于运行状态")]
    NotRunning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RawKernelEvent {
    ProcessStart {
        ts_ms: i64,
        pid: u32,
        ppid: u32,
        session_id: u32,
        image_nt_path: String,
    },
    ProcessStop {
        ts_ms: i64,
        pid: u32,
        exit_code: i32,
    },
    FileCreate {
        ts_ms: i64,
        pid: u32,
        file_obj: u64,
        nt_path: String,
        create_disposition: u32,
    },
    FileRead {
        ts_ms: i64,
        pid: u32,
        file_obj: u64,
        bytes: u32,
    },
    FileWrite {
        ts_ms: i64,
        pid: u32,
        file_obj: u64,
        bytes: u32,
    },
    FileRename {
        ts_ms: i64,
        pid: u32,
        file_obj: u64,
        new_nt_path: String,
    },
    FileDelete {
        ts_ms: i64,
        pid: u32,
        file_obj: u64,
    },
    FileClose {
        ts_ms: i64,
        pid: u32,
        file_obj: u64,
    },
    RegSetValue {
        ts_ms: i64,
        pid: u32,
        key_nt_path: String,
        value_name: String,
        value_type: u32,
        data_len: u32,
    },
    RegDeleteVal {
        ts_ms: i64,
        pid: u32,
        key_nt_path: String,
        value_name: String,
    },
}

/// 可插拔内核事件源（生产接真实内存实时 ETW，CI 接确定性回放器）
pub trait EtwEventSource: Send {
    fn start(&mut self, sink: Sender<RawKernelEvent>) -> Result<(), SensorError>;
    fn set_io_providers_enabled(&mut self, enabled: bool) -> Result<(), SensorError>;
    fn stop(&mut self) -> Result<(), SensorError>;

    /// 是否应对活跃会话启用真实操作系统 PID 存活兜底对账（真实 ETW 返回 true，离线回放返回 false）
    fn supports_os_pid_liveness_probe(&self) -> bool {
        false
    }
}

/// 确定性离线回放源（毫秒级回放真实录制的内核事件流）
pub struct ReplayEventSource {
    events: Vec<RawKernelEvent>,
    io_enabled_history: Vec<bool>,
}

impl ReplayEventSource {
    pub fn new(events: Vec<RawKernelEvent>) -> Self {
        Self {
            events,
            io_enabled_history: Vec::new(),
        }
    }

    pub fn io_enabled_history(&self) -> &[bool] {
        &self.io_enabled_history
    }
}

impl EtwEventSource for ReplayEventSource {
    fn start(&mut self, sink: Sender<RawKernelEvent>) -> Result<(), SensorError> {
        for ev in self.events.drain(..) {
            if sink.send(ev).is_err() {
                break;
            }
        }
        Ok(())
    }

    fn set_io_providers_enabled(&mut self, enabled: bool) -> Result<(), SensorError> {
        self.io_enabled_history.push(enabled);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SensorError> {
        Ok(())
    }
}
