use super::gdi::{capture_hwnd_png, CapturedScreenFrame};
use crate::error::AppErrorPayload;
use crate::events::{emit_event, EVENT_COVER_CAPTURE_FAILED, EVENT_COVER_CAPTURE_READY};
use crate::state::DesktopAppState;
use gamesaver_rule_engine::path_starts_with_ci;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use uuid::Uuid;

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(120);
const HOTKEY_POLL_INTERVAL: Duration = Duration::from_millis(25);
const HOTKEY_ID: i32 = 0x4753;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureArmView {
    pub capture_id: String,
    pub shortcut: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverCaptureReadyPayload {
    pub capture_id: String,
    pub game_id: String,
    pub data_url: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverCaptureFailedPayload {
    pub capture_id: String,
    pub game_id: String,
    pub message: String,
    pub still_armed: bool,
}

struct PendingCapture {
    capture_id: String,
    game_id: String,
    armed_at: Instant,
}

#[derive(Default)]
struct ListenerState {
    registered: bool,
    error: Option<String>,
    thread: Option<thread::JoinHandle<()>>,
}

static ACTIVE_CAPTURE: OnceLock<Mutex<Option<PendingCapture>>> = OnceLock::new();
static HOTKEY_LISTENER: OnceLock<(Mutex<ListenerState>, Condvar)> = OnceLock::new();

fn active_capture() -> &'static Mutex<Option<PendingCapture>> {
    ACTIVE_CAPTURE.get_or_init(|| Mutex::new(None))
}

fn listener_state() -> &'static (Mutex<ListenerState>, Condvar) {
    HOTKEY_LISTENER.get_or_init(Default::default)
}

fn record_listener_status(registered: bool, error: Option<String>) {
    let (lock, ready) = listener_state();
    let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
    state.registered = registered;
    state.error = error;
    ready.notify_all();
}

pub(crate) fn retry_registration(
    registered: &mut bool,
    last_attempt: &mut Option<Instant>,
    register: impl FnOnce() -> Result<(), String>,
) -> Option<Result<(), String>> {
    if *registered || last_attempt.is_some_and(|a| a.elapsed() < Duration::from_secs(1)) {
        return None;
    }
    *last_attempt = Some(Instant::now());
    let res = register();
    *registered = res.is_ok();
    Some(res)
}

/// 启动全局 `Ctrl + Alt + S` 截图热键单例监听线程（学习 v1 CC4：冲突每秒受控重试，退出自动注销）。
pub fn start_global_cover_hotkey_listener(app: AppHandle) -> Result<(), AppErrorPayload> {
    #[cfg(not(windows))]
    {
        let _ = app;
        return Err(AppErrorPayload::validation("当前平台暂不支持全局截图热键"));
    }

    #[cfg(windows)]
    {
        let (lock, ready) = listener_state();
        let mut state = lock
            .lock()
            .map_err(|_| AppErrorPayload::internal("读取截图热键状态失败"))?;
        if state.thread.as_ref().is_some_and(|h| h.is_finished()) {
            state.thread.take();
            state.registered = false;
        }
        if state.thread.is_none() {
            state.error = None;
            let handle = thread::Builder::new()
                .name("cover-hotkey".into())
                .spawn(move || {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_hotkey_loop(app);
                    }));
                    record_listener_status(
                        false,
                        Some("截图快捷键监听已退出，请重新点击截取封面".to_string()),
                    );
                })
                .map_err(|e| AppErrorPayload::internal(format!("启动截图热键监听失败：{e}")))?;
            state.thread = Some(handle);
        }
        if !state.registered && state.error.is_none() {
            state = ready
                .wait_timeout_while(state, Duration::from_secs(2), |s| {
                    !s.registered && s.error.is_none()
                })
                .map_err(|_| AppErrorPayload::internal("等待截图热键初始化失败"))?
                .0;
        }
        if state.registered {
            Ok(())
        } else {
            Err(AppErrorPayload::validation(state.error.clone().unwrap_or_else(
                || "全局热键 Ctrl + Alt + S 正在初始化，请稍后重试".to_string(),
            )))
        }
    }
}

pub fn arm_capture(app: &AppHandle, game_id: &str) -> Result<CaptureArmView, AppErrorPayload> {
    start_global_cover_hotkey_listener(app.clone())?;
    let capture_id = Uuid::new_v4().to_string();
    let mut active = active_capture()
        .lock()
        .map_err(|_| AppErrorPayload::internal("锁定封面截图状态失败"))?;
    *active = Some(PendingCapture {
        capture_id: capture_id.clone(),
        game_id: game_id.to_string(),
        armed_at: Instant::now(),
    });
    Ok(CaptureArmView {
        capture_id,
        shortcut: "Ctrl + Alt + S".to_string(),
    })
}

pub fn discard_capture(capture_id: &str) {
    if let Ok(mut active) = active_capture().lock() {
        if capture_id.is_empty()
            || active
                .as_ref()
                .is_some_and(|s| s.capture_id == capture_id)
        {
            *active = None;
        }
    }
}

#[cfg(windows)]
struct RegisteredHotkey(bool);

#[cfg(windows)]
impl Drop for RegisteredHotkey {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(
                    std::ptr::null_mut(),
                    HOTKEY_ID,
                );
            }
        }
    }
}

#[cfg(windows)]
fn run_hotkey_loop(app: AppHandle) {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE, WM_HOTKEY};

    unsafe {
        let mut msg = std::mem::zeroed::<MSG>();
        let _ = PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE);
        let mut registration = RegisteredHotkey(false);
        let mut last_attempt = None::<Instant>;

        loop {
            if let Some(res) = retry_registration(&mut registration.0, &mut last_attempt, || {
                if RegisterHotKey(
                    std::ptr::null_mut(),
                    HOTKEY_ID,
                    MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                    b'S' as u32,
                ) != 0
                {
                    Ok(())
                } else {
                    Err(format!(
                        "Ctrl + Alt + S 注册失败，可能与其他程序冲突（错误码 {}）",
                        GetLastError()
                    ))
                }
            }) {
                match res {
                    Ok(()) => record_listener_status(true, None),
                    Err(err) => record_listener_status(false, Some(err)),
                }
            }

            let mut triggered = false;
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_HOTKEY && msg.wParam == HOTKEY_ID as usize {
                    triggered = true;
                    break;
                }
            }
            if registration.0 && triggered {
                handle_hotkey(&app);
            }
            expire_pending_if_needed(&app);
            thread::sleep(HOTKEY_POLL_INTERVAL);
        }
    }
}

#[cfg(windows)]
fn handle_hotkey(app: &AppHandle) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return;
    }

    let main_hwnd = app
        .get_webview_window("main")
        .and_then(|w| w.hwnd().ok())
        .map(|h| h.0 as isize);

    let armed = active_capture()
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());

    let (capture_id, game_id) = match armed {
        Some(pending) => {
            // 若当前前台仍是 GameSaver 主窗口，温和提示并放回等待会话，绝不误截自己
            if main_hwnd == Some(hwnd as isize) {
                let cid = pending.capture_id.clone();
                let gid = pending.game_id.clone();
                if let Ok(mut guard) = active_capture().lock() {
                    *guard = Some(pending);
                }
                emit_event(
                    app,
                    EVENT_COVER_CAPTURE_FAILED,
                    CoverCaptureFailedPayload {
                        capture_id: cid,
                        game_id: gid,
                        message: "请先切换到游戏或目标窗口，再按 Ctrl + Alt + S 截屏".to_string(),
                        still_armed: true,
                    },
                );
                return;
            }
            (pending.capture_id, pending.game_id)
        }
        None => {
            // 免预约模式：游玩任意已纳管游戏时，直接按 Ctrl + Alt + S 自动匹配前景游戏窗口并截图
            if main_hwnd == Some(hwnd as isize) {
                return;
            }
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            let Some(matched_game_id) = match_foreground_game(app, pid) else {
                return;
            };
            (Uuid::new_v4().to_string(), matched_game_id)
        }
    };

    match capture_hwnd_png(hwnd as isize) {
        Ok(CapturedScreenFrame {
            data_url,
            width,
            height,
        }) => {
            bring_main_window_front(app);
            emit_event(
                app,
                EVENT_COVER_CAPTURE_READY,
                CoverCaptureReadyPayload {
                    capture_id,
                    game_id,
                    data_url,
                    width,
                    height,
                },
            );
        }
        Err(err) => {
            bring_main_window_front(app);
            emit_event(
                app,
                EVENT_COVER_CAPTURE_FAILED,
                CoverCaptureFailedPayload {
                    capture_id,
                    game_id,
                    message: err.message,
                    still_armed: false,
                },
            );
        }
    }
}

#[cfg(windows)]
fn match_foreground_game(app: &AppHandle, pid: u32) -> Option<String> {
    let state = app.try_state::<DesktopAppState>()?;
    // 1. 优先匹配当前 ETW 正在守护的活跃游戏会话进程树（含启动器转交后的子进程 PID）
    if let Ok(orch) = state.orchestrator.lock() {
        if let Some(gid) = orch.find_game_by_tracked_pid(pid) {
            return Some(gid);
        }
    }
    // 2. 回退通过进程完整路径匹配已纳管游戏目录（兼容多子进程或未挂会话的窗口）
    let exe_path = query_process_image_path(pid)?;
    let games = state.vault.list_games().ok()?;
    games
        .into_iter()
        .find(|g| path_starts_with_ci(&exe_path, &g.install_root))
        .map(|g| g.game_id)
}

#[cfg(windows)]
fn query_process_image_path(pid: u32) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 4096];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) != 0;
        CloseHandle(handle);
        if !ok || size == 0 {
            return None;
        }
        Some(PathBuf::from(OsString::from_wide(&buf[..size as usize])))
    }
}

#[cfg(windows)]
fn expire_pending_if_needed(app: &AppHandle) {
    let expired = active_capture().lock().ok().and_then(|mut guard| {
        if guard
            .as_ref()
            .is_some_and(|s| s.armed_at.elapsed() > CAPTURE_TIMEOUT)
        {
            guard.take()
        } else {
            None
        }
    });
    if let Some(session) = expired {
        bring_main_window_front(app);
        emit_event(
            app,
            EVENT_COVER_CAPTURE_FAILED,
            CoverCaptureFailedPayload {
                capture_id: session.capture_id,
                game_id: session.game_id,
                message: "快捷键截屏等待已超时，请重新点击预约或在游戏内直接按 Ctrl + Alt + S"
                    .to_string(),
                still_armed: false,
            },
        );
    }
}

#[cfg(windows)]
fn bring_main_window_front(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}
