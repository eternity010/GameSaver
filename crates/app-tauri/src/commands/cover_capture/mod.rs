mod gdi;
mod hotkey;

pub use gdi::{decode_data_url_image, dib_to_png_bytes, CapturedScreenFrame};
pub use hotkey::{
    start_global_cover_hotkey_listener, CaptureArmView, CoverCaptureFailedPayload,
    CoverCaptureReadyPayload,
};

use crate::commands::covers::{save_cover_bytes_inner, CoverAssetView};
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use std::time::Duration;
use tauri::{AppHandle, Manager, State};

const MAX_DELAY_MS: u64 = 10_000;

/// 预约全局快捷键 `Ctrl + Alt + S` 截图会话（学习 v1：不调用系统截屏，切到游戏按快捷键直接抓取游戏窗口）
#[tauri::command]
pub fn library_arm_cover_capture(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<CaptureArmView, AppErrorPayload> {
    let _ = state.vault.get_game(&game_id)?;
    hotkey::arm_capture(&app, &game_id)
}

#[tauri::command]
pub fn library_discard_cover_capture(capture_id: String) -> Result<(), AppErrorPayload> {
    hotkey::discard_capture(&capture_id);
    Ok(())
}

struct WindowRevealGuard(Option<tauri::WebviewWindow>);

impl Drop for WindowRevealGuard {
    fn drop(&mut self) {
        if let Some(win) = self.0.take() {
            let _ = win.show();
            let _ = win.unminimize();
            let _ = win.set_focus();
        }
    }
}

/// 直接抓取当前显示器画面供应用内 16:9 裁剪器框选（无需外部工具，自动隐藏片刻并借助 RAII 无条件恢复主窗口）
#[tauri::command]
pub async fn library_capture_screen_frame(
    app: AppHandle,
    delay_ms: Option<u64>,
) -> Result<CapturedScreenFrame, AppErrorPayload> {
    let main_win = app.get_webview_window("main");
    let anchor_hwnd = main_win
        .as_ref()
        .and_then(|w| w.hwnd().ok())
        .map(|h| h.0 as isize);

    let wait_ms = delay_ms.unwrap_or(240).clamp(200, MAX_DELAY_MS);
    if let Some(win) = &main_win {
        let _ = win.hide();
    }
    let _reveal_guard = WindowRevealGuard(main_win);

    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    tokio::task::spawn_blocking(move || gdi::capture_monitor_screen_png(anchor_hwnd))
        .await
        .map_err(|e| AppErrorPayload::internal(e.to_string()))?
}

#[tauri::command]
pub fn library_set_cover_data_url(
    state: State<'_, DesktopAppState>,
    game_id: String,
    data_url: String,
) -> Result<CoverAssetView, AppErrorPayload> {
    let bytes = decode_data_url_image(&data_url)?;
    save_cover_bytes_inner(&state, &game_id, &bytes)
}

#[tauri::command]
pub fn library_set_cover_clipboard(
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<CoverAssetView, AppErrorPayload> {
    let _ = state.vault.get_game(&game_id)?;
    let bytes = gdi::read_clipboard_image_bytes()?;
    save_cover_bytes_inner(&state, &game_id, &bytes)
}

#[cfg(test)]
mod tests {
    use super::gdi::{capture_buffer_len, MAX_CAPTURE_PIXELS};
    use super::hotkey::retry_registration;
    use super::*;
    use crate::commands::covers::encode_base64;
    use std::time::Instant;

    fn make_24bit_dib(width: u32, height: u32, top_down: bool) -> Vec<u8> {
        let row_stride = ((width as usize * 3) + 3) & !3;
        let mut dib = vec![0u8; 40 + row_stride * height as usize];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&(width as i32).to_le_bytes());
        let h_i32 = if top_down { -(height as i32) } else { height as i32 };
        dib[8..12].copy_from_slice(&h_i32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        for y in 0..height as usize {
            for x in 0..width as usize {
                let off = 40 + y * row_stride + x * 3;
                dib[off] = 0x10;
                dib[off + 1] = 0x80;
                dib[off + 2] = 0xEE;
            }
        }
        dib
    }

    #[test]
    fn converts_dibs_decodes_base64_and_enforces_capture_pixel_bounds() {
        let png24 = dib_to_png_bytes(&make_24bit_dib(16, 9, false)).unwrap();
        assert!(png24.starts_with(b"\x89PNG\r\n\x1a\n"));

        let data_url = format!("data:image/png;base64,{}", encode_base64(&png24));
        assert_eq!(decode_data_url_image(&data_url).unwrap(), png24);

        let big = dib_to_png_bytes(&make_24bit_dib(2000, 1000, true)).unwrap();
        let reader = png::Decoder::new(std::io::Cursor::new(&big))
            .read_info()
            .unwrap();
        assert_eq!((reader.info().width, reader.info().height), (1600, 800));

        assert!(capture_buffer_len(3840, 2160).is_ok());
        assert!(capture_buffer_len(MAX_CAPTURE_PIXELS as u32, 2).is_err());
    }

    #[test]
    fn hotkey_registration_retries_after_conflict_without_duplicate_attempts() {
        let mut registered = false;
        let mut last_attempt = None;
        assert!(retry_registration(&mut registered, &mut last_attempt, || Err("1409".into()))
            .unwrap()
            .is_err());
        assert!(!registered);
        assert!(
            retry_registration(&mut registered, &mut last_attempt, || {
                panic!("should throttle retries within 1s")
            })
            .is_none()
        );
        last_attempt = Some(Instant::now() - Duration::from_secs(2));
        assert!(retry_registration(&mut registered, &mut last_attempt, || Ok(()))
            .unwrap()
            .is_ok());
        assert!(registered);
        assert!(
            retry_registration(&mut registered, &mut last_attempt, || {
                panic!("already registered")
            })
            .is_none()
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_gdi_capture_following_cc5_unbind_order_produces_valid_png() {
        let frame = gdi::capture_monitor_screen_png(None).expect("GDI capture should succeed");
        assert!(frame.width >= 320 && frame.height >= 240);
        let decoded = decode_data_url_image(&frame.data_url).unwrap();
        assert!(decoded.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}
