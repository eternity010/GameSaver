use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use tauri::{AppHandle, Manager};

const FILE_NAME: &str = "window-placement.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPlacement {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

impl SavedPlacement {
    pub fn validate(&self) -> Result<(), String> {
        let width = self.right.checked_sub(self.left);
        let height = self.bottom.checked_sub(self.top);
        if [width, height]
            .into_iter()
            .all(|extent| extent.is_some_and(|v| (100..=32_768).contains(&v)))
        {
            Ok(())
        } else {
            Err("主窗口位置记录的尺寸无效".into())
        }
    }
}

pub fn decode_placement(bytes: &[u8]) -> Result<SavedPlacement, String> {
    let saved: SavedPlacement =
        serde_json::from_slice(bytes).map_err(|e| format!("读取主窗口位置失败：{e}"))?;
    saved.validate()?;
    Ok(saved)
}

pub fn load_placement(data_dir: &Path) -> Result<Option<SavedPlacement>, String> {
    let path = data_dir.join(FILE_NAME);
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path).map_err(|e| format!("读取主窗口状态文件失败：{e}"))?;
    decode_placement(&bytes).map(Some)
}

pub fn persist_placement(data_dir: &Path, placement: &SavedPlacement) -> Result<(), String> {
    placement.validate()?;
    fs::create_dir_all(data_dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
    let bytes =
        serde_json::to_vec_pretty(placement).map_err(|e| format!("编码主窗口位置失败：{e}"))?;
    let target = data_dir.join(FILE_NAME);
    let tmp = data_dir.join(format!("{FILE_NAME}.tmp"));
    fs::write(&tmp, &bytes).map_err(|e| format!("写入主窗口临时状态失败：{e}"))?;
    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    fs::rename(&tmp, &target).map_err(|e| format!("替换主窗口状态文件失败：{e}"))?;
    Ok(())
}

#[cfg(windows)]
mod win32 {
    use super::{load_placement, persist_placement, SavedPlacement};
    use std::mem::size_of;
    use std::path::Path;
    use tauri::WebviewWindow;
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, SetWindowPlacement, SW_HIDE, SW_SHOWMAXIMIZED, SW_SHOWNORMAL,
        WINDOWPLACEMENT,
    };

    pub(super) fn new_placement() -> WINDOWPLACEMENT {
        WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..unsafe { std::mem::zeroed() }
        }
    }

    pub(super) fn from_native(placement: WINDOWPLACEMENT) -> SavedPlacement {
        let bounds = placement.rcNormalPosition;
        SavedPlacement {
            left: bounds.left,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.bottom,
            maximized: placement.showCmd == SW_SHOWMAXIMIZED as u32,
        }
    }

    pub(super) fn into_native(saved: &SavedPlacement) -> WINDOWPLACEMENT {
        WINDOWPLACEMENT {
            showCmd: if saved.maximized {
                SW_SHOWMAXIMIZED
            } else {
                SW_SHOWNORMAL
            } as u32,
            rcNormalPosition: RECT {
                left: saved.left,
                top: saved.top,
                right: saved.right,
                bottom: saved.bottom,
            },
            ..new_placement()
        }
    }

    pub(super) fn apply_saved_placement(
        saved: &SavedPlacement,
        mut apply: impl FnMut(&WINDOWPLACEMENT) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut placement = into_native(saved);
        let show_command = placement.showCmd;
        placement.showCmd = SW_HIDE as u32;
        apply(&placement)?;
        placement.showCmd = show_command;
        apply(&placement)
    }

    fn window_handle(window: &WebviewWindow) -> Result<HWND, String> {
        window
            .hwnd()
            .map(|h| h.0 as HWND)
            .map_err(|e| format!("读取主窗口句柄失败：{e}"))
    }

    pub(super) fn restore_and_show(window: &WebviewWindow, data_dir: &Path) -> Result<bool, String> {
        let Some(saved) = load_placement(data_dir)? else {
            return Ok(false);
        };
        let hwnd = window_handle(window)?;
        apply_saved_placement(&saved, |placement| {
            if unsafe { SetWindowPlacement(hwnd, placement) } == 0 {
                return Err(format!(
                    "恢复主窗口位置失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub(super) fn capture_and_save(window: &WebviewWindow, data_dir: &Path) -> Result<(), String> {
        let hwnd = window_handle(window)?;
        let mut placement = new_placement();
        if unsafe { GetWindowPlacement(hwnd, &mut placement) } == 0 {
            return Err(format!(
                "获取主窗口位置失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        persist_placement(data_dir, &from_native(placement))
    }
}

pub fn show_main_window(app: &AppHandle, data_dir: &Path) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    #[cfg(windows)]
    {
        if matches!(win32::restore_and_show(&window, data_dir), Ok(true)) {
            return;
        }
    }
    let _ = data_dir;
    let _ = window.show();
}

pub fn save_main_window(app: &AppHandle, data_dir: &Path) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    #[cfg(windows)]
    {
        let _ = win32::capture_and_save(&window, data_dir);
    }
    let _ = (window, data_dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn round_trips_negative_multi_monitor_coordinates() {
        let tmp = TempDir::new().unwrap();
        assert!(load_placement(tmp.path()).unwrap().is_none());
        let saved = SavedPlacement {
            left: -1440,
            top: -160,
            right: -160,
            bottom: 660,
            maximized: true,
        };
        persist_placement(tmp.path(), &saved).unwrap();
        let reopened = load_placement(tmp.path()).unwrap().unwrap();
        assert_eq!(reopened, saved);
    }

    #[test]
    fn rejects_corrupt_or_overflowing_geometry() {
        assert!(decode_placement(b"not-json").is_err());
        assert!(
            decode_placement(br#"{"left":4,"top":100,"right":0,"bottom":900,"maximized":false}"#)
                .is_err()
        );
        assert!(decode_placement(
            br#"{"left":-2147483648,"top":100,"right":2147483647,"bottom":900,"maximized":false}"#
        )
        .is_err());
    }

    #[cfg(windows)]
    #[test]
    fn minimized_window_reopens_at_normal_size_and_applies_bounds_before_reveal() {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SW_HIDE, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL,
        };

        let mut native = win32::new_placement();
        native.showCmd = SW_SHOWMINIMIZED as u32;
        native.rcNormalPosition = RECT {
            left: 100,
            top: 200,
            right: 1380,
            bottom: 1020,
        };
        let saved = win32::from_native(native);
        assert!(!saved.maximized);
        let restored = win32::into_native(&saved);
        assert_eq!(restored.showCmd, SW_SHOWNORMAL as u32);
        assert_eq!(
            restored.rcNormalPosition.right - restored.rcNormalPosition.left,
            1280
        );

        for (maximized, show_cmd) in [(false, SW_SHOWNORMAL), (true, SW_SHOWMAXIMIZED)] {
            let s = SavedPlacement {
                left: -1400,
                top: 160,
                right: -120,
                bottom: 980,
                maximized,
            };
            let mut cmds = Vec::new();
            win32::apply_saved_placement(&s, |p| {
                assert_eq!(
                    [
                        p.rcNormalPosition.left,
                        p.rcNormalPosition.top,
                        p.rcNormalPosition.right,
                        p.rcNormalPosition.bottom
                    ],
                    [-1400, 160, -120, 980]
                );
                cmds.push(p.showCmd);
                Ok(())
            })
            .unwrap();
            assert_eq!(cmds, [SW_HIDE as u32, show_cmd as u32]);
        }
    }
}
