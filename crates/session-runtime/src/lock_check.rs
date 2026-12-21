use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileLockProbe {
    Readable,
    Locked,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockingProcessInfo {
    pub pid: u32,
    pub app_name: String,
}

/// 尝试以完全共享只读模式打开文件：若对方持有独占锁（`share_mode = 0`）则返回 `Locked`。
pub fn probe_file_readable_non_exclusive(path: &Path) -> FileLockProbe {
    if !path.exists() {
        return FileLockProbe::Missing;
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ (1) | FILE_SHARE_WRITE (2) | FILE_SHARE_DELETE (4)
        match OpenOptions::new().read(true).share_mode(7).open(path) {
            Ok(_) => FileLockProbe::Readable,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileLockProbe::Missing,
            Err(_) => FileLockProbe::Locked,
        }
    }

    #[cfg(not(windows))]
    {
        match OpenOptions::new().read(true).open(path) {
            Ok(_) => FileLockProbe::Readable,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileLockProbe::Missing,
            Err(_) => FileLockProbe::Locked,
        }
    }
}

/// 调用 Windows Restart Manager (`RmStartSession` + `RmRegisterResources` + `RmGetList`)
/// 精确识别当前持有指定文件锁的进程名与 PID，用于退出提交重试诊断。
pub fn find_locking_processes(paths: &[PathBuf]) -> Vec<LockingProcessInfo> {
    if paths.is_empty() {
        return Vec::new();
    }

    #[cfg(windows)]
    {
        use std::ptr;
        use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
        use windows_sys::Win32::System::RestartManager::{
            RmEndSession, RmGetList, RmRegisterResources, RmStartSession, RM_PROCESS_INFO,
        };

        let mut session_handle: u32 = 0;
        let mut session_key = [0u16; 64];
        let start_rc = unsafe { RmStartSession(&mut session_handle, 0, session_key.as_mut_ptr()) };
        if start_rc != ERROR_SUCCESS {
            return Vec::new();
        }

        let wide_paths: Vec<Vec<u16>> = paths
            .iter()
            .map(|p| {
                p.to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect()
            })
            .collect();
        let ptrs: Vec<*const u16> = wide_paths.iter().map(|w| w.as_ptr()).collect();

        let reg_rc = unsafe {
            RmRegisterResources(
                session_handle,
                ptrs.len() as u32,
                ptrs.as_ptr(),
                0,
                ptr::null(),
                0,
                ptr::null(),
            )
        };
        if reg_rc != ERROR_SUCCESS {
            unsafe { RmEndSession(session_handle) };
            return Vec::new();
        }

        let mut needed: u32 = 0;
        let mut count: u32 = 0;
        let mut reboot_reasons: u32 = 0;
        let rc1 = unsafe {
            RmGetList(
                session_handle,
                &mut needed,
                &mut count,
                ptr::null_mut(),
                &mut reboot_reasons,
            )
        };

        let mut out = Vec::new();
        if rc1 == ERROR_MORE_DATA && needed > 0 {
            let mut infos: Vec<RM_PROCESS_INFO> = vec![unsafe { std::mem::zeroed() }; needed as usize];
            count = needed;
            let rc2 = unsafe {
                RmGetList(
                    session_handle,
                    &mut needed,
                    &mut count,
                    infos.as_mut_ptr(),
                    &mut reboot_reasons,
                )
            };
            if rc2 == ERROR_SUCCESS {
                for info in infos.into_iter().take(count as usize) {
                    let end = info
                        .strAppName
                        .iter()
                        .position(|c| *c == 0)
                        .unwrap_or(info.strAppName.len());
                    let app_name = String::from_utf16_lossy(&info.strAppName[..end]);
                    out.push(LockingProcessInfo {
                        pid: info.Process.dwProcessId,
                        app_name,
                    });
                }
            }
        }

        unsafe { RmEndSession(session_handle) };
        out
    }

    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// 轻量只读检测指定 PID 是否仍处于存活态（供 Daemon 重连后对账孤儿会话使用）。
#[cfg(windows)]
pub fn is_process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return false;
    }

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut exit_code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        if ok == 0 {
            return true;
        }
        exit_code == STILL_ACTIVE as u32
    }
}

#[cfg(not(windows))]
pub fn is_process_alive(_pid: u32) -> bool {
    true
}
