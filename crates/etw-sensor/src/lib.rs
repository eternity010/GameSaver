pub mod aggregator;
pub mod events;
pub mod nt_paths;
#[cfg(windows)]
pub mod windows_live;

pub use aggregator::{
    is_os_pid_alive, snapshot_os_descendant_processes, AggregatorConfig, OsProcessSnapshot,
    TelemetryAggregator,
};
pub use events::{
    EtwEventSource, RawKernelEvent, ReplayEventSource, SensorError, ETW_SESSION_NAME,
    KERNEL_FILE_KEYWORDS, KERNEL_FILE_PROVIDER_GUID, KERNEL_PROCESS_KEYWORDS,
    KERNEL_PROCESS_PROVIDER_GUID, KERNEL_REGISTRY_KEYWORDS, KERNEL_REGISTRY_PROVIDER_GUID,
};
pub use nt_paths::NtPathMapper;
#[cfg(windows)]
pub use windows_live::{
    extract_create_disposition, is_file_delete_event_id, RegistryKeyHandleCache,
    WindowsLiveEtwSource,
};
