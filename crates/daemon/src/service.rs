#[cfg(windows)]
use crate::security::DaemonError;
#[cfg(windows)]
use crate::server::{windows_pipe::serve_named_pipe_loop, DaemonServerConfig};
#[cfg(windows)]
use gamesaver_etw_sensor::WindowsLiveEtwSource;
#[cfg(windows)]
use std::ffi::OsString;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::sync::Arc;
#[cfg(windows)]
use std::time::Duration;
#[cfg(windows)]
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
#[cfg(windows)]
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
#[cfg(windows)]
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
#[cfg(windows)]
use windows_service::{define_windows_service, service_dispatcher};

pub const WINDOWS_SERVICE_NAME: &str = "GameSaverNextDaemon";
pub const WINDOWS_SERVICE_DISPLAY_NAME: &str = "GameSaver Next Telemetry Service";

#[cfg(windows)]
define_windows_service!(ffi_service_main, service_main_entry);

#[cfg(windows)]
pub fn run_as_windows_service() -> Result<(), DaemonError> {
    service_dispatcher::start(WINDOWS_SERVICE_NAME, ffi_service_main)
        .map_err(|e| DaemonError::Service(e.to_string()))
}

#[cfg(windows)]
fn service_main_entry(_args: Vec<OsString>) {
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_for_handler = shutdown.clone();

    let status_handle = match service_control_handler::register(
        WINDOWS_SERVICE_NAME,
        move |control_event| match control_event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                shutdown_for_handler.store(true, Ordering::SeqCst);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        },
    ) {
        Ok(h) => h,
        Err(_) => return,
    };

    let _ = status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    });

    let _ = serve_named_pipe_loop(
        DaemonServerConfig::default(),
        || Box::new(WindowsLiveEtwSource::new()),
        shutdown,
    );

    let _ = status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    });
}

#[cfg(windows)]
fn wait_for_service_stopped(service: &windows_service::service::Service, max_wait: Duration) {
    let deadline = std::time::Instant::now() + max_wait;
    while std::time::Instant::now() < deadline {
        match service.query_status() {
            Ok(st) if st.current_state == ServiceState::Stopped => return,
            Err(_) => return,
            _ => std::thread::sleep(Duration::from_millis(150)),
        }
    }
}

#[cfg(windows)]
pub fn install_windows_service(exe_path: std::path::PathBuf) -> Result<(), DaemonError> {
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(|e| DaemonError::Service(format!("打开 SCM 失败（需要管理员权限）：{e}")))?;

    let info = ServiceInfo {
        name: OsString::from(WINDOWS_SERVICE_NAME),
        display_name: OsString::from(WINDOWS_SERVICE_DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe_path,
        launch_arguments: Vec::new(),
        dependencies: Vec::new(),
        account_name: None, // LocalSystem（仅做只读 ETW 遥测）
        account_password: None,
    };

    let access = ServiceAccess::CHANGE_CONFIG
        | ServiceAccess::START
        | ServiceAccess::STOP
        | ServiceAccess::QUERY_STATUS;

    let service = match manager.open_service(WINDOWS_SERVICE_NAME, access) {
        Ok(existing) => {
            if let Ok(st) = existing.query_status() {
                if st.current_state != ServiceState::Stopped {
                    let _ = existing.stop();
                    wait_for_service_stopped(&existing, Duration::from_secs(6));
                }
            }
            existing
                .change_config(&info)
                .map_err(|e| DaemonError::Service(format!("更新已有服务配置失败：{e}")))?;
            existing
        }
        Err(_) => manager
            .create_service(&info, access)
            .map_err(|e| DaemonError::Service(format!("注册服务失败：{e}")))?,
    };

    let _ = service.set_description(
        "GameSaver v2 只读内核 ETW 存档遥测与进程守护服务（永不修改用户目录或注册表）",
    );

    if let Ok(st) = service.query_status() {
        if st.current_state != ServiceState::Running
            && st.current_state != ServiceState::StartPending
        {
            service
                .start(&[] as &[&str])
                .map_err(|e| DaemonError::Service(format!("启动服务失败：{e}")))?;
        }
    } else {
        let _ = service.start(&[] as &[&str]);
    }
    Ok(())
}

#[cfg(windows)]
pub fn uninstall_windows_service() -> Result<(), DaemonError> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|e| DaemonError::Service(format!("打开 SCM 失败：{e}")))?;
    let service = match manager.open_service(
        WINDOWS_SERVICE_NAME,
        ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
    ) {
        Ok(s) => s,
        Err(_) => return Ok(()),
    };
    if let Ok(st) = service.query_status() {
        if st.current_state != ServiceState::Stopped {
            let _ = service.stop();
            wait_for_service_stopped(&service, Duration::from_secs(6));
        }
    }
    service
        .delete()
        .map_err(|e| DaemonError::Service(format!("卸载服务失败：{e}")))?;
    Ok(())
}
