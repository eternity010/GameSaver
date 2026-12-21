use crate::commands::covers::{encode_base64, save_cover_bytes_inner, CoverAssetView};
use crate::error::AppErrorPayload;
use crate::state::DesktopAppState;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tauri::{AppHandle, Manager, State};

const MAX_COVER_WIDTH: u32 = 1600;
const MAX_CAPTURE_PREVIEW_WIDTH: u32 = 1920;
const MAX_DIB_DIMENSION: u32 = 8192;
const MAX_DELAY_MS: u64 = 10_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturedScreenFrame {
    pub data_url: String,
    pub width: u32,
    pub height: u32,
}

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
            "暂不支持 {bit_count} 位剪贴板位图，请改用 PNG/JPG 或内置截屏"
        )));
    }
    if compression != 0 && !(compression == 3 && bit_count == 32) {
        return Err(AppErrorPayload::validation(
            "不支持的剪贴板位图压缩格式，请使用内置截屏重试",
        ));
    }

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

pub fn decode_data_url_image(data_url: &str) -> Result<Vec<u8>, AppErrorPayload> {
    let trimmed = data_url.trim();
    let Some((header, b64)) = trimmed.split_once(',') else {
        return Err(AppErrorPayload::validation("无效的图片 Data URL"));
    };
    if !header.starts_with("data:image/") || !header.ends_with(";base64") {
        return Err(AppErrorPayload::validation("仅支持 Base64 编码的图片数据"));
    }
    decode_base64(b64)
}

fn decode_base64(input: &str) -> Result<Vec<u8>, AppErrorPayload> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return Err(AppErrorPayload::validation("图片 Base64 数据长度无效"));
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks_exact(4) {
        let mut vals = [0u8; 4];
        let mut pad = 0usize;
        for (i, &b) in chunk.iter().enumerate() {
            if b == b'=' {
                pad += 1;
                vals[i] = 0;
            } else if let Some(v) = decode_b64_char(b) {
                vals[i] = v;
            } else {
                return Err(AppErrorPayload::validation("图片 Base64 包含非法字符"));
            }
        }
        out.push((vals[0] << 2) | (vals[1] >> 4));
        if pad < 2 {
            out.push((vals[1] << 4) | (vals[2] >> 2));
        }
        if pad == 0 {
            out.push((vals[2] << 6) | vals[3]);
        }
    }
    Ok(out)
}

fn decode_b64_char(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// 纯 Win32 GDI 屏幕捕获（不调用外部截屏程序，不依赖剪贴板），捕获主窗口所在显示器的完整物理画面。
#[cfg(windows)]
fn capture_monitor_screen_png(anchor_hwnd: Option<isize>) -> Result<CapturedScreenFrame, AppErrorPayload> {
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, GetMonitorInfoW, MonitorFromWindow, ReleaseDC, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, MONITORINFO,
        MONITOR_DEFAULTTONEAREST, SRCCOPY,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
    };

    unsafe {
        let (left, top, width, height) = if let Some(raw_hwnd) = anchor_hwnd {
            let hmon = MonitorFromWindow(raw_hwnd as HWND, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..std::mem::zeroed()
            };
            if !hmon.is_null() && GetMonitorInfoW(hmon, &mut info) != 0 {
                let r = info.rcMonitor;
                (r.left, r.top, r.right - r.left, r.bottom - r.top)
            } else {
                (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
            }
        } else {
            (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
        };

        if width <= 0 || height <= 0 || width as u32 > MAX_DIB_DIMENSION || height as u32 > MAX_DIB_DIMENSION {
            return Err(AppErrorPayload::internal("读取屏幕分辨率异常，无法截屏"));
        }

        let screen_dc = GetDC(std::ptr::null_mut());
        if screen_dc.is_null() {
            return Err(AppErrorPayload::internal("获取桌面绘图上下文失败"));
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return Err(AppErrorPayload::internal("创建内存绘图上下文失败"));
        }
        let hbitmap = CreateCompatibleBitmap(screen_dc, width, height);
        if hbitmap.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return Err(AppErrorPayload::internal("创建屏幕位图缓冲区失败"));
        }

        let old_obj = SelectObject(mem_dc, hbitmap);
        let blt_ok = BitBlt(
            mem_dc,
            0,
            0,
            width,
            height,
            screen_dc,
            left,
            top,
            SRCCOPY | CAPTUREBLT,
        ) != 0;

        let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
        let mut dib_ok = false;
        if blt_ok {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // 负高度：自顶向下扫描行
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed()],
            };
            let lines = GetDIBits(
                mem_dc,
                hbitmap,
                0,
                height as u32,
                bgra.as_mut_ptr().cast(),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            dib_ok = lines > 0;
        }

        SelectObject(mem_dc, old_obj);
        DeleteObject(hbitmap);
        DeleteDC(mem_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);

        if !blt_ok || !dib_ok {
            return Err(AppErrorPayload::internal("截取当前屏幕画面失败"));
        }

        let w = width as u32;
        let h = height as u32;
        let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
        for (px, dst) in bgra.chunks_exact(4).zip(rgb.chunks_exact_mut(3)) {
            dst[0] = px[2];
            dst[1] = px[1];
            dst[2] = px[0];
        }

        let (out_w, out_h, out_rgb) = if w > MAX_CAPTURE_PREVIEW_WIDTH {
            downscale_rgb(&rgb, w, h, MAX_CAPTURE_PREVIEW_WIDTH)
        } else {
            (w, h, rgb)
        };
        let png_bytes = encode_rgb_png(out_w, out_h, &out_rgb)?;
        Ok(CapturedScreenFrame {
            data_url: format!("data:image/png;base64,{}", encode_base64(&png_bytes)),
            width: out_w,
            height: out_h,
        })
    }
}

#[cfg(not(windows))]
fn capture_monitor_screen_png(_anchor_hwnd: Option<isize>) -> Result<CapturedScreenFrame, AppErrorPayload> {
    Err(AppErrorPayload::validation("当前平台暂不支持内置截屏"))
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
        if cf_png != 0 {
            if let Some(png_bytes) = read_clipboard_format_bytes(cf_png) {
                if png_bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                    && png_bytes.len() <= 8 * 1024 * 1024
                {
                    return Ok(png_bytes);
                }
            }
        }
        if let Some(dib5) = read_clipboard_format_bytes(CF_DIBV5) {
            if let Ok(png) = dib_to_png_bytes(&dib5) {
                return Ok(png);
            }
        }
        if let Some(dib) = read_clipboard_format_bytes(CF_DIB) {
            return dib_to_png_bytes(&dib);
        }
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
            "剪贴板中未找到图片，请先复制图片或使用内置截屏",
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

/// 隐藏主窗口片刻 -> 原生 GDI 瞬间抓取桌面画面 -> 立刻恢复主窗口，由应用内交互式裁剪器自由框选封面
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

    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    let captured = tokio::task::spawn_blocking(move || capture_monitor_screen_png(anchor_hwnd))
        .await
        .map_err(|e| AppErrorPayload::internal(e.to_string()))?;

    // 无论截屏成功与否，均无条件立即恢复并置前主窗口，绝不滞留后台
    if let Some(win) = &main_win {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }

    captured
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
    let bytes = read_clipboard_image_bytes()?;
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
                dib[off] = 0x10;
                dib[off + 1] = 0x80;
                dib[off + 2] = 0xEE;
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
        dib[16..20].copy_from_slice(&3u32.to_le_bytes());
        dib[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        dib[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        dib[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        for i in 0..(width as usize * height as usize) {
            let off = 52 + i * 4;
            dib[off..off + 4].copy_from_slice(&0x0033_66CCu32.to_le_bytes());
        }
        dib
    }

    #[test]
    fn converts_dibs_and_decodes_base64_data_urls_reliably() {
        let png24 = dib_to_png_bytes(&make_24bit_dib(16, 9, false)).unwrap();
        assert!(png24.starts_with(b"\x89PNG\r\n\x1a\n"));

        let png32 = dib_to_png_bytes(&make_32bit_bitfields_dib(20, 12)).unwrap();
        assert!(png32.starts_with(b"\x89PNG\r\n\x1a\n"));

        let data_url = format!("data:image/png;base64,{}", encode_base64(&png24));
        let decoded = decode_data_url_image(&data_url).unwrap();
        assert_eq!(decoded, png24);

        let big = dib_to_png_bytes(&make_24bit_dib(2000, 1000, true)).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&big));
        let reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().width, 1600);
        assert_eq!(reader.info().height, 800);

        assert_eq!(
            dib_to_png_bytes(&[0u8; 12]).unwrap_err().code,
            "VALIDATION_ERROR"
        );
        assert_eq!(
            decode_data_url_image("not-a-data-url").unwrap_err().code,
            "VALIDATION_ERROR"
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_gdi_capture_produces_valid_png_frame() {
        let frame = capture_monitor_screen_png(None).expect("GDI capture should succeed");
        assert!(frame.width >= 320 && frame.height >= 240);
        let decoded = decode_data_url_image(&frame.data_url).unwrap();
        assert!(decoded.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}
