#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::io::{self, Read, Write};
#[cfg(windows)]
use std::ptr;
#[cfg(windows)]
use std::sync::Arc;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_OPERATION_ABORTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE,
    INVALID_HANDLE_VALUE,
};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::CreateEventW;
#[cfg(windows)]
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// 持有 `FILE_FLAG_OVERLAPPED` Windows Named Pipe 句柄的线程安全所有权封装。
/// 支持不同线程并发执行 `ReadFile` 与 `WriteFile` 而绝不产生同步管道互锁。
#[cfg(windows)]
pub struct OwnedOverlappedPipe {
    raw: *mut c_void,
}

#[cfg(windows)]
unsafe impl Send for OwnedOverlappedPipe {}
#[cfg(windows)]
unsafe impl Sync for OwnedOverlappedPipe {}

#[cfg(windows)]
impl OwnedOverlappedPipe {
    /// # Safety
    /// 调用方必须保证 `raw` 为有效的、以 `FILE_FLAG_OVERLAPPED` 打开的 Windows 管道句柄并移交所有权。
    pub unsafe fn from_raw_handle(raw: *mut c_void) -> Self {
        Self { raw }
    }

    pub fn open_client(pipe_name: &str) -> io::Result<Self> {
        let wide: Vec<u16> = pipe_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { raw: handle })
    }

    pub fn raw_handle(&self) -> *mut c_void {
        self.raw
    }

    pub fn cancel_pending_io(&self) {
        if !self.raw.is_null() && self.raw != INVALID_HANDLE_VALUE {
            unsafe {
                let _ = CancelIoEx(self.raw, ptr::null());
            }
        }
    }

    pub fn split(self) -> (OverlappedPipeHalf, OverlappedPipeHalf) {
        let shared = Arc::new(self);
        (
            OverlappedPipeHalf {
                pipe: shared.clone(),
            },
            OverlappedPipeHalf { pipe: shared },
        )
    }
}

#[cfg(windows)]
impl Drop for OwnedOverlappedPipe {
    fn drop(&mut self) {
        if !self.raw.is_null() && self.raw != INVALID_HANDLE_VALUE {
            unsafe {
                let _ = CancelIoEx(self.raw, ptr::null());
                CloseHandle(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

#[cfg(windows)]
#[derive(Clone)]
pub struct OverlappedPipeHalf {
    pipe: Arc<OwnedOverlappedPipe>,
}

#[cfg(windows)]
impl OverlappedPipeHalf {
    pub fn cancel_pending_io(&self) {
        self.pipe.cancel_pending_io();
    }
}

#[cfg(windows)]
impl Read for OverlappedPipeHalf {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = event;
        let mut read_bytes: u32 = 0;

        let ok = unsafe {
            ReadFile(
                self.pipe.raw,
                buf.as_mut_ptr(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut read_bytes,
                &mut ov,
            )
        };

        let result = if ok != 0 {
            Ok(read_bytes as usize)
        } else {
            let code = unsafe { GetLastError() };
            if code == ERROR_IO_PENDING {
                let wait_ok = unsafe { GetOverlappedResult(self.pipe.raw, &ov, &mut read_bytes, 1) };
                if wait_ok != 0 {
                    Ok(read_bytes as usize)
                } else {
                    let wait_err = unsafe { GetLastError() };
                    if matches!(
                        wait_err,
                        ERROR_BROKEN_PIPE
                            | ERROR_PIPE_NOT_CONNECTED
                            | ERROR_NO_DATA
                            | ERROR_OPERATION_ABORTED
                    ) {
                        Ok(0)
                    } else {
                        Err(io::Error::from_raw_os_error(wait_err as i32))
                    }
                }
            } else if matches!(
                code,
                ERROR_BROKEN_PIPE
                    | ERROR_PIPE_NOT_CONNECTED
                    | ERROR_NO_DATA
                    | ERROR_OPERATION_ABORTED
            ) {
                Ok(0)
            } else {
                Err(io::Error::from_raw_os_error(code as i32))
            }
        };

        unsafe { CloseHandle(event) };
        result
    }
}

#[cfg(windows)]
impl Write for OverlappedPipeHalf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = event;
        let mut written: u32 = 0;

        let ok = unsafe {
            WriteFile(
                self.pipe.raw,
                buf.as_ptr(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut written,
                &mut ov,
            )
        };

        let result = if ok != 0 {
            Ok(written as usize)
        } else {
            let code = unsafe { GetLastError() };
            if code == ERROR_IO_PENDING {
                let wait_ok = unsafe { GetOverlappedResult(self.pipe.raw, &ov, &mut written, 1) };
                if wait_ok != 0 {
                    Ok(written as usize)
                } else {
                    let wait_err = unsafe { GetLastError() };
                    Err(io::Error::from_raw_os_error(wait_err as i32))
                }
            } else {
                Err(io::Error::from_raw_os_error(code as i32))
            }
        };

        unsafe { CloseHandle(event) };
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        // WriteFile 已直接写入内核管道缓冲，不调用阻塞式 FlushFileBuffers
        Ok(())
    }
}
