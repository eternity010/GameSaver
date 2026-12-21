#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::ptr;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("创建或连接 Named Pipe 失败：{0}")]
    Pipe(String),

    #[error("客户端令牌 SID 核验失败：{0}")]
    ClientAuth(String),

    #[error("ETW 传感器错误：{0}")]
    Sensor(#[from] gamesaver_etw_sensor::SensorError),

    #[error("IPC 协议错误：{0}")]
    Ipc(#[from] gamesaver_ipc_proto::IpcError),

    #[error("Windows 服务控制错误：{0}")]
    Service(String),

    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct VerifiedClientIdentity {
    pub pid: u32,
    pub session_id: u32,
    pub user_sid: String,
}

/// 管道 DACL（严格遵守 Windows Canonical Order：显式 Deny ACE 在前、Allow ACE 在后）：
/// 显式拒绝 Anonymous 与 Network，仅允许 LocalSystem 完全控制与 Interactive Users 读写。
#[cfg(windows)]
pub const PIPE_DACL_SDDL: &str = "D:(D;;GA;;;AN)(D;;GA;;;NU)(A;;GA;;;SY)(A;;GRGW;;;IU)";

#[cfg(windows)]
pub struct OwnedSecurityDescriptor {
    raw: *mut c_void,
}

#[cfg(windows)]
impl OwnedSecurityDescriptor {
    pub fn from_sddl(sddl: &str) -> Result<Self, DaemonError> {
        use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
        const SDDL_REVISION_1: u32 = 1;

        let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sd_ptr: *mut c_void = ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd_ptr,
                ptr::null_mut(),
            )
        };
        if ok == 0 || sd_ptr.is_null() {
            return Err(DaemonError::Pipe(format!(
                "解析 SDDL 安全描述符失败：{}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(Self { raw: sd_ptr })
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.raw
    }
}

#[cfg(windows)]
impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

/// 通过 `GetNamedPipeClientProcessId` + `OpenProcessToken` + `TokenUser` 实测客户端真实 SID（绝不信任自报）
///
/// # Safety
/// `pipe_handle` 必须为当前进程内有效的已连接 Windows Named Pipe 句柄。
#[cfg(windows)]
pub unsafe fn verify_pipe_client_sid(
    pipe_handle: *mut c_void,
) -> Result<VerifiedClientIdentity, DaemonError> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenSessionId, TokenUser, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let mut client_pid: u32 = 0;
    let ok = unsafe { GetNamedPipeClientProcessId(pipe_handle, &mut client_pid) };
    if ok == 0 || client_pid == 0 {
        return Err(DaemonError::ClientAuth(format!(
            "GetNamedPipeClientProcessId 失败：{}",
            std::io::Error::last_os_error()
        )));
    }

    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, client_pid) };
    if proc_handle.is_null() {
        return Err(DaemonError::ClientAuth(format!(
            "OpenProcess({client_pid}) 失败：{}",
            std::io::Error::last_os_error()
        )));
    }

    let mut token_handle: *mut c_void = ptr::null_mut();
    let tok_ok = unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token_handle) };
    unsafe { CloseHandle(proc_handle) };
    if tok_ok == 0 || token_handle.is_null() {
        return Err(DaemonError::ClientAuth(format!(
            "OpenProcessToken({client_pid}) 失败：{}",
            std::io::Error::last_os_error()
        )));
    }

    let mut session_id: u32 = 0;
    let mut sid_len: u32 = std::mem::size_of::<u32>() as u32;
    unsafe {
        let _ = GetTokenInformation(
            token_handle,
            TokenSessionId,
            (&mut session_id as *mut u32).cast(),
            sid_len,
            &mut sid_len,
        );
    }

    let mut needed: u32 = 0;
    unsafe {
        GetTokenInformation(token_handle, TokenUser, ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        unsafe { CloseHandle(token_handle) };
        return Err(DaemonError::ClientAuth("获取 TokenUser 长度失败".to_string()));
    }

    let mut buf = vec![0u8; needed as usize];
    let info_ok = unsafe {
        GetTokenInformation(
            token_handle,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    unsafe { CloseHandle(token_handle) };
    if info_ok == 0 {
        return Err(DaemonError::ClientAuth(format!(
            "GetTokenInformation(TokenUser) 失败：{}",
            std::io::Error::last_os_error()
        )));
    }

    let token_user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let mut sid_wstr: *mut u16 = ptr::null_mut();
    let conv_ok = unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_wstr) };
    if conv_ok == 0 || sid_wstr.is_null() {
        return Err(DaemonError::ClientAuth("ConvertSidToStringSidW 失败".to_string()));
    }

    let mut len = 0usize;
    unsafe {
        while *sid_wstr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(sid_wstr, len);
        let sid = String::from_utf16_lossy(slice);
        LocalFree(sid_wstr.cast());
        Ok(VerifiedClientIdentity {
            pid: client_pid,
            session_id,
            user_sid: sid,
        })
    }
}

pub fn current_process_rss_bytes() -> u64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let ok = unsafe {
            K32GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        };
        if ok != 0 {
            counters.WorkingSetSize as u64
        } else {
            0
        }
    }
    #[cfg(not(windows))]
    {
        0
    }
}
