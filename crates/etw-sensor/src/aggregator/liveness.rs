/// 操作系统进程快照条目（用于 `AttachGameSession` 时补采已先于 IPC 派生的暖启动子进程树）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsProcessSnapshot {
    pub pid: u32,
    pub ppid: u32,
    pub image_dos_path: String,
}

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

/// 按父子关系广度优先枚举给定 `root_pid` 当前已存在的全部后代进程（含子进程与孙进程），
/// 解决 Electron/Chromium 暖启动在 `AttachGameSession` 到达 Daemon 前就已派生渲染/GPU 子进程的问题。
#[cfg(windows)]
pub fn snapshot_os_descendant_processes(root_pid: u32) -> Vec<OsProcessSnapshot> {
    use std::collections::{HashMap, HashSet, VecDeque};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    if root_pid == 0 {
        return Vec::new();
    }

    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return Vec::new();
    }

    let mut children_by_ppid: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

    if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
        loop {
            if entry.th32ProcessID != 0 && entry.th32ParentProcessID != 0 {
                children_by_ppid
                    .entry(entry.th32ParentProcessID)
                    .or_default()
                    .push(entry.th32ProcessID);
            }
            if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                break;
            }
        }
    }
    unsafe { CloseHandle(snap) };

    let mut visited = HashSet::from([root_pid]);
    let mut queue = VecDeque::from([root_pid]);
    let mut out = Vec::new();
    while let Some(ppid) = queue.pop_front() {
        let Some(children) = children_by_ppid.get(&ppid) else {
            continue;
        };
        for &pid in children {
            if !visited.insert(pid) {
                continue;
            }
            if let Some(image_dos_path) = query_process_dos_path(pid) {
                out.push(OsProcessSnapshot {
                    pid,
                    ppid,
                    image_dos_path,
                });
                queue.push_back(pid);
            }
        }
    }
    out
}

#[cfg(windows)]
fn query_process_dos_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok == 0 || len == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

#[cfg(not(windows))]
pub fn snapshot_os_descendant_processes(_root_pid: u32) -> Vec<OsProcessSnapshot> {
    Vec::new()
}
