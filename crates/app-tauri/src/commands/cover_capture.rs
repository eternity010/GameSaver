use crate::commands::covers::{save_cover_bytes_inner, CoverAssetView};
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use std::time::Duration;
use tauri::{AppHandle, Manager, State};

const MAX_SNIP_WAIT_SECS: u64 = 45;
const MAX_COVER_WIDTH: u32 = 1600;
const MAX_DIB_DIMENSION: u32 = 8192;

/// 将 Windows 剪贴板 `CF_DIB` / `CF_DIBV5` 原始位图数据转换为标准 PNG 字节流：
/// - 完整支持 24bpp (`BI_RGB`) 与 32bpp (`BI_RGB` / `BI_BITFIELDS`)，兼容自底向上与自顶向下扫描行；
/// - 超过 1600px 宽的超清截屏自动按比例缩小，兼顾清晰度与云端封面同步体积。
pub fn dib_to_png_bytes(dib: &[u8]) -> Result<Vec<u8>, AppErrorPayload> {
    if dib.len() < 40 {
        return Err(AppErrorPayload::validation("剪贴板位图头数据不完整"));
    }
    let header_size = u32::from_le_bytes(dib[0..4].try_into().unwrap()) as usize;
    if header_size < 40 || header_size > dib.len() {
        return Err(AppErrorPayload::validation("不支持的剪贴板位图头格式"));
    }

    let raw_w = i32::from_le_bytes(dib[4..8].try_into().unwrap());
    let raw_h = i32::from_le_bytes(dib[8..12].try_into().unwrap());
    let bit_count = u16::from_le_bytes(dib[14..16].try_into().unwrap());
    let compression = u32::from_le_bytes(dib[16..20].try_into().unwrap());
    let clr_used = u32::from_le_bytes(dib[32..36].try_into().unwrap()) as usize;

    if raw_w <= 0 || raw_h == 0 {
        return Err(AppErrorPayload::validation("剪贴板图片尺寸无效"));
    }
    let width = raw_w as u32;
    let top_down = raw_h < 0;
    let height = raw_h.unsigned_abs();
    if width > MAX_DIB_DIMENSION || height > MAX_DIB_DIMENSION {
        return Err(AppErrorPayload::validation("剪贴板图片尺寸超出安全上限"));
    }
    if !matches!(bit_count, 24 | 32) {
        return Err(AppErrorPayload::validation(format!(
            "暂不支持 {bit_count} 位剪贴板位图，请改用 PNG/JPG 或系统截屏"
        )));
    }
    // 0 = BI_RGB, 3 = BI_BITFIELDS
    if compression != 0 && !(compression == 3 && bit_count == 32) {
        return Err(AppErrorPayload::validation(
            "不支持的剪贴板位图压缩格式，请使用系统截屏工具重试",
        ));
    }

    // BI_BITFIELDS 在 40 字节 BITMAPINFOHEADER 后额外紧跟 12 字节 RGB 掩码；V4/V5 头已内置掩码
    let extra_masks = if compression == 3 && header_size == 40 {
        12usize
    } else {
        0usize
    };
    let palette_bytes = clr_used.saturating_mul(4);
    let pixel_offset = header_size
        .saturating_add(extra_masks)
        .saturating_add(palette_bytes);

    let bpp = (bit_count / 8) as usize;
    let row_stride = ((width as usize * bpp) + 3) & !3;
    let needed = pixel_offset.saturating_add(row_stride.saturating_mul(height as usize));
    if needed > dib.len() {
        return Err(AppErrorPayload::validation("剪贴板位图像素数据截断"));
    }

    // 提取通道位移（处理 32bpp BI_BITFIELDS 非标准通道顺序）
    let (r_mask, g_mask, b_mask) = if compression == 3 && dib.len() >= 52 {
        let m_off = 40;
        let rm = u32::from_le_bytes(dib[m_off..m_off + 4].try_into().unwrap());
        let gm = u32::from_le_bytes(dib[m_off + 4..m_off + 8].try_into().unwrap());
        let bm = u32::from_le_bytes(dib[m_off + 8..m_off + 12].try_into().unwrap());
        if rm != 0 && gm != 0 && bm != 0 {
            (rm, gm, bm)
        } else {
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF)
        }
    } else {
        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF)
    };
    let r_shift = r_mask.trailing_zeros();
    let g_shift = g_mask.trailing_zeros();
    let b_shift = b_mask.trailing_zeros();

    let mut rgb = vec![0u8; (width as usize) * (height as usize) * 3];
    for y in 0..height as usize {
        let src_row_idx = if top_down {
            y
        } else {
            (height as usize) - 1 - y
        };
        let src_row = &dib[pixel_offset + src_row_idx * row_stride..];
        let dst_row = &mut rgb[y * (width as usize) * 3..];
        if bit_count == 24 {
            for x in 0..width as usize {
                let s = x * 3;
                let d = x * 3;
                dst_row[d] = src_row[s + 2];
                dst_row[d + 1] = src_row[s + 1];
                dst_row[d + 2] = src_row[s];
            }
        } else {
            for x in 0..width as usize {
                let s = x * 4;
                let d = x * 3;
                let px = u32::from_le_bytes(src_row[s..s + 4].try_into().unwrap());
                dst_row[d] = ((px & r_mask) >> r_shift) as u8;
                dst_row[d + 1] = ((px & g_mask) >> g_shift) as u8;
                dst_row[d + 2] = ((px & b_mask) >> b_shift) as u8;
            }
        }
    }

    let (final_w, final_h, final_rgb) = if width > MAX_COVER_WIDTH {
        downscale_rgb(&rgb, width, height, MAX_COVER_WIDTH)
    } else {
        (width, height, rgb)
    };

    encode_rgb_png(final_w, final_h, &final_rgb)
}

fn downscale_rgb(src: &[u8], w: u32, h: u32, max_w: u32) -> (u32, u32, Vec<u8>) {
    let dst_w = max_w.min(w).max(1);
    let dst_h = (((h as u64) * (dst_w as u64)) / (w as u64)).max(1) as u32;
    let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 3];

    for dy in 0..dst_h as usize {
        let sy0 = (dy * h as usize) / dst_h as usize;
        let sy1 = (((dy + 1) * h as usize) / dst_h as usize)
            .max(sy0 + 1)
            .min(h as usize);
        for dx in 0..dst_w as usize {
            let sx0 = (dx * w as usize) / dst_w as usize;
            let sx1 = (((dx + 1) * w as usize) / dst_w as usize)
                .max(sx0 + 1)
                .min(w as usize);
            let mut r_sum = 0u32;
            let mut g_sum = 0u32;
            let mut b_sum = 0u32;
            let mut count = 0u32;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let i = (sy * w as usize + sx) * 3;
                    r_sum += src[i] as u32;
                    g_sum += src[i + 1] as u32;
                    b_sum += src[i + 2] as u32;
                    count += 1;
                }
            }
            let di = (dy * dst_w as usize + dx) * 3;
            dst[di] = (r_sum / count) as u8;
            dst[di + 1] = (g_sum / count) as u8;
            dst[di + 2] = (b_sum / count) as u8;
        }
    }

    (dst_w, dst_h, dst)
}

fn encode_rgb_png(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, AppErrorPayload> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| AppErrorPayload::internal(format!("编码 PNG 头失败：{e}")))?;
        writer
            .write_image_data(rgb)
            .map_err(|e| AppErrorPayload::internal(format!("编码 PNG 像素失败：{e}")))?;
    }
    Ok(out)
}

#[cfg(windows)]
fn clipboard_sequence_number() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
fn clipboard_sequence_number() -> u32 {
    0
}

#[cfg(windows)]
fn read_clipboard_format_bytes(format: u32) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::DataExchange::GetClipboardData;
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    unsafe {
        let handle = GetClipboardData(format);
        if handle.is_null() {
            return None;
        }
        let size = GlobalSize(handle);
        if size == 0 {
            return None;
        }
        let ptr = GlobalLock(handle) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        GlobalUnlock(handle);
        Some(bytes)
    }
}

#[cfg(windows)]
fn read_clipboard_image_bytes() -> Result<Vec<u8>, AppErrorPayload> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, OpenClipboard, RegisterClipboardFormatW,
    };
    use windows_sys::Win32::UI::Shell::DragQueryFileW;

    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;

    let png_name: Vec<u16> = "PNG\0".encode_utf16().collect();
    let cf_png = unsafe { RegisterClipboardFormatW(png_name.as_ptr()) };

    // 剪贴板可能短暂被截屏工具持有，重试最多 8 次
    let mut opened = false;
    for _ in 0..8 {
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    if !opened {
        return Err(AppErrorPayload::validation("无法打开系统剪贴板，请稍后重试"));
    }

    let extracted: Result<Vec<u8>, AppErrorPayload> = (|| {
        // 1. 优先读取原生 PNG 格式（Windows 截屏与浏览器复制常直接提供无损 PNG；若超大则走 DIB 路径自动等比缩放）
        if cf_png != 0 {
            if let Some(png_bytes) = read_clipboard_format_bytes(cf_png) {
                if png_bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                    && png_bytes.len() <= 8 * 1024 * 1024
                {
                    return Ok(png_bytes);
                }
            }
        }
        // 2. 读取 CF_DIBV5 / CF_DIB 位图并转为标准 PNG
        if let Some(dib5) = read_clipboard_format_bytes(CF_DIBV5) {
            if let Ok(png) = dib_to_png_bytes(&dib5) {
                return Ok(png);
            }
        }
        if let Some(dib) = read_clipboard_format_bytes(CF_DIB) {
            return dib_to_png_bytes(&dib);
        }
        // 3. 兼容用户在资源管理器中直接 Ctrl+C 复制的图片文件 (CF_HDROP)
        unsafe {
            let hdrop = windows_sys::Win32::System::DataExchange::GetClipboardData(CF_HDROP);
            if !hdrop.is_null() {
                let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
                let mut first_path = None;
                if count > 0 {
                    let len = DragQueryFileW(hdrop, 0, std::ptr::null_mut(), 0) as usize;
                    if len > 0 && len < 4096 {
                        let mut buf = vec![0u16; len + 1];
                        DragQueryFileW(hdrop, 0, buf.as_mut_ptr(), (len + 1) as u32);
                        first_path = Some(OsString::from_wide(&buf[..len]));
                    }
                }
                if let Some(p) = first_path {
                    let path = std::path::PathBuf::from(p);
                    if path.is_file() {
                        return std::fs::read(&path).map_err(|e| {
                            AppErrorPayload::validation(format!("读取剪贴板图片文件失败：{e}"))
                        });
                    }
                }
            }
        }

        Err(AppErrorPayload::validation(
            "剪贴板中未找到图片（请先使用 Win+Shift+S 截屏或复制图片）",
        ))
    })();

    unsafe {
        CloseClipboard();
    }
    extracted
}

#[cfg(not(windows))]
fn read_clipboard_image_bytes() -> Result<Vec<u8>, AppErrorPayload> {
    Err(AppErrorPayload::validation("当前平台暂不支持系统剪贴板截图读取"))
}

#[cfg(windows)]
fn launch_windows_screenclip() -> Result<(), AppErrorPayload> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let op: Vec<u16> = "open\0".encode_utf16().collect();
    let uri: Vec<u16> = "ms-screenclip:\0".encode_utf16().collect();
    let ret = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            uri.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (ret as isize) <= 32 {
        return Err(AppErrorPayload::internal(
            "无法调起 Windows 系统截屏工具（ms-screenclip:），请手动按 Win+Shift+S 截屏后点击粘贴",
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn launch_windows_screenclip() -> Result<(), AppErrorPayload> {
    Err(AppErrorPayload::validation("当前平台暂不支持框选截屏"))
}

#[tauri::command]
pub fn library_set_cover_clipboard(
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<CoverAssetView, AppErrorPayload> {
    let _ = state.vault.get_game(&game_id)?;
    let bytes = read_clipboard_image_bytes()?;
    save_cover_bytes_inner(&state, &game_id, &bytes)
}

#[tauri::command]
pub async fn library_capture_cover_snip(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    game_id: String,
) -> Result<CoverAssetView, AppErrorPayload> {
    let _ = state.vault.get_game(&game_id)?;
    let main_win = app.get_webview_window("main");

    let initial_seq = clipboard_sequence_number();
    let mut was_minimized = false;
    if let Some(win) = &main_win {
        if win.minimize().is_ok() {
            was_minimized = true;
        }
    }

    tokio::time::sleep(Duration::from_millis(240)).await;
    if let Err(e) = launch_windows_screenclip() {
        if was_minimized {
            if let Some(win) = &main_win {
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
        }
        return Err(e);
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(MAX_SNIP_WAIT_SECS);
    let started_at = tokio::time::Instant::now();
    let mut captured_bytes: Option<Vec<u8>> = None;

    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(160)).await;
        let cur_seq = clipboard_sequence_number();
        if cur_seq != initial_seq {
            // 留一点时间让截图工具把所有格式刷新完
            tokio::time::sleep(Duration::from_millis(120)).await;
            if let Ok(bytes) = tokio::task::spawn_blocking(read_clipboard_image_bytes)
                .await
                .map_err(|e| AppErrorPayload::internal(e.to_string()))?
            {
                captured_bytes = Some(bytes);
                break;
            }
        }

        // 若用户按 Esc 取消截屏并手动切回 GameSaver 主窗口，提前优雅收口不再干等超时
        if was_minimized && started_at.elapsed() >= Duration::from_millis(1500) {
            if let Some(win) = &main_win {
                let restored = win.is_minimized().map(|m| !m).unwrap_or(false);
                let focused = win.is_focused().unwrap_or(false);
                if restored && focused {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    if clipboard_sequence_number() != initial_seq {
                        if let Ok(Ok(bytes)) =
                            tokio::task::spawn_blocking(read_clipboard_image_bytes).await
                        {
                            captured_bytes = Some(bytes);
                        }
                    }
                    break;
                }
            }
        }
    }

    if was_minimized {
        if let Some(win) = &main_win {
            let _ = win.unminimize();
            let _ = win.set_focus();
        }
    }

    let bytes = captured_bytes.ok_or_else(|| {
        AppErrorPayload::validation("未捕获到新截图（如已按 Esc 取消，可重新点击框选截屏或直接粘贴）")
    })?;
    save_cover_bytes_inner(&state, &game_id, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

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
                dib[off] = 0x10; // B
                dib[off + 1] = 0x80; // G
                dib[off + 2] = 0xEE; // R
            }
        }
        dib
    }

    fn make_32bit_bitfields_dib(width: u32, height: u32) -> Vec<u8> {
        let mut dib = vec![0u8; 40 + 12 + (width as usize * height as usize * 4)];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&(width as i32).to_le_bytes());
        dib[8..12].copy_from_slice(&(-(height as i32)).to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        dib[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        dib[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
        dib[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        dib[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
        for i in 0..(width as usize * height as usize) {
            let off = 52 + i * 4;
            dib[off..off + 4].copy_from_slice(&0x0033_66CCu32.to_le_bytes());
        }
        dib
    }

    #[test]
    fn converts_24bit_and_32bit_bitfields_dibs_to_valid_png_and_downscales_oversized() {
        let png24 = dib_to_png_bytes(&make_24bit_dib(16, 9, false)).unwrap();
        assert!(png24.starts_with(b"\x89PNG\r\n\x1a\n"));

        let png32 = dib_to_png_bytes(&make_32bit_bitfields_dib(20, 12)).unwrap();
        assert!(png32.starts_with(b"\x89PNG\r\n\x1a\n"));

        // 超过 1600px 宽的截图应自动等比缩放到 1600px 宽
        let big = dib_to_png_bytes(&make_24bit_dib(2000, 1000, true)).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&big));
        let reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().width, 1600);
        assert_eq!(reader.info().height, 800);

        // 非法截断头返回校验错误而非 panic
        assert_eq!(dib_to_png_bytes(&[0u8; 12]).unwrap_err().code, "VALIDATION_ERROR");
    }
}
