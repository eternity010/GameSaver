/// 检查给定操作系统 PID 是否仍处于存活状态，用于 ETW `ProcessStop` 偶发丢事件时的兜底收口。
///
/// 策略（保守不误杀）：
/// - Windows：`OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` 成功且 `GetExitCodeProcess == STILL_ACTIVE` 判为存活；
///   若因权限受限返回 `ERROR_ACCESS_DENIED`（如受保护反作弊进程），保守视为存活；
///   若进程已不存在（`ERROR_INVALID_PARAMETER` 等）或退出码不再为 `STILL_ACTIVE`，判定为已退出。
/// - 非 Windows：保守返回 `true`。
#[cfg(windows)]
pub fn is_os_pid_alive(pid: u32) -> bool {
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
pub fn is_os_pid_alive(_pid: u32) -> bool {
    true
}
