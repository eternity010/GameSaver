use crate::commands::covers::encode_base64;
use crate::error::AppErrorPayload;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const MAX_COVER_WIDTH: u32 = 1600;
const MAX_CAPTURE_PREVIEW_WIDTH: u32 = 1920;
const MAX_DIB_DIMENSION: u32 = 8192;
pub(crate) const MAX_CAPTURE_PIXELS: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturedScreenFrame {
    pub data_url: String,
    pub width: u32,
    pub height: u32,
}

pub(crate) fn capture_buffer_len(width: u32, height: u32) -> Result<usize, AppErrorPayload> {
    if width == 0 || height == 0 || width > MAX_DIB_DIMENSION || height > MAX_DIB_DIMENSION {
        return Err(AppErrorPayload::validation("截图窗口尺寸无效或超出上限"));
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| AppErrorPayload::validation("截图尺寸溢出"))?;
    if pixels > MAX_CAPTURE_PIXELS {
        return Err(AppErrorPayload::validation("截图分辨率超过 64M 像素安全上限"));
    }
    pixels
        .checked_mul(4)
        .ok_or_else(|| AppErrorPayload::validation("截图缓冲区大小溢出"))
}

/// 严格遵循 Microsoft GDI 规范（吸取 v1 CC5 经验）：
/// 1. 申请 GDI 句柄前先校验尺寸并分配像素缓冲区；
/// 2. `BitBlt` 完成后先调用 `SelectObject(mem_dc, old_obj)` 将目标位图从内存 DC 解绑，再调用 `GetDIBits`；
/// 3. 任意失败分支保证全量释放 `bitmap`、`mem_dc`、`screen_dc`。
#[cfg(windows)]
pub(crate) fn capture_screen_rect_png(
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Result<CapturedScreenFrame, AppErrorPayload> {
    use std::mem::size_of;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
        DIB_RGB_COLORS, SRCCOPY,
    };

    if width <= 0 || height <= 0 {
        return Err(AppErrorPayload::validation("目标窗口尺寸无效，无法截屏"));
    }
    let w = width as u32;
    let h = height as u32;
    let buf_len = capture_buffer_len(w, h)?;
    let mut bgra = vec![0u8; buf_len];

    unsafe {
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

        let previous = SelectObject(mem_dc, hbitmap);
        let selected = !previous.is_null() && previous as isize != -1;
        let copied = selected
            && BitBlt(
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

        // CC5 强制顺序：先将位图从内存 DC 恢复解绑，再调用 GetDIBits 读取像素
        let restored = if selected {
            SelectObject(mem_dc, previous)
        } else {
            std::ptr::null_mut()
        };
        let restore_ok = !restored.is_null() && restored as isize != -1;

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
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
        let dib_ok = copied
            && restore_ok
            && GetDIBits(
                mem_dc,
                hbitmap,
                0,
                h,
                bgra.as_mut_ptr().cast(),
                &mut bmi,
                DIB_RGB_COLORS,
            ) == height;

        DeleteObject(hbitmap);
        DeleteDC(mem_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);

        if !dib_ok {
            return Err(AppErrorPayload::validation(
                "无法读取目标画面，可能受到独占全屏或受保护窗口限制（建议切换无边框窗口后重试）",
            ));
        }
    }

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

/// 精准截取指定窗口（例如正在运行的前台游戏窗口）的可见屏幕矩形：
/// 优先使用 DWM `DWMWA_EXTENDED_FRAME_BOUNDS` 剔除 Windows 10/11 不可见阴影边框，并提前拦截最小化窗口。
#[cfg(windows)]
pub(crate) fn capture_hwnd_png(hwnd_raw: isize) -> Result<CapturedScreenFrame, AppErrorPayload> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic};

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmGetWindowAttribute(
            hwnd: HWND,
            dw_attribute: u32,
            pv_attribute: *mut c_void,
            cb_attribute: u32,
        ) -> i32;
    }
    const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;

    let hwnd = hwnd_raw as HWND;
    if unsafe { IsIconic(hwnd) } != 0 {
        return Err(AppErrorPayload::validation(
            "目标窗口当前处于最小化状态，请先还原游戏窗口再按快捷键截屏",
        ));
    }

    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let dwm_hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if (dwm_hr != 0 || rect.right <= rect.left || rect.bottom <= rect.top)
        && unsafe { GetWindowRect(hwnd, &mut rect) } == 0
    {
        return Err(AppErrorPayload::validation("无法读取前景窗口范围"));
    }
    capture_screen_rect_png(
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    )
}

#[cfg(windows)]
pub(crate) fn capture_monitor_screen_png(
    anchor_hwnd: Option<isize>,
) -> Result<CapturedScreenFrame, AppErrorPayload> {
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
    };

    let (left, top, width, height) = unsafe {
        if let Some(raw_hwnd) = anchor_hwnd {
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
        }
    };
    capture_screen_rect_png(left, top, width, height)
}

#[cfg(not(windows))]
pub(crate) fn capture_monitor_screen_png(
    _anchor_hwnd: Option<isize>,
) -> Result<CapturedScreenFrame, AppErrorPayload> {
    Err(AppErrorPayload::validation("当前平台暂不支持内置截屏"))
}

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
    capture_buffer_len(width, height)?;
    if !matches!(bit_count, 24 | 32) {
        return Err(AppErrorPayload::validation(format!(
            "暂不支持 {bit_count} 位剪贴板位图"
        )));
    }
    if compression != 0 && !(compression == 3 && bit_count == 32) {
        return Err(AppErrorPayload::validation("不支持的剪贴板位图压缩格式"));
    }

    let extra_masks = if compression == 3 && header_size == 40 { 12 } else { 0 };
    let pixel_offset = header_size
        .saturating_add(extra_masks)
        .saturating_add(clr_used.saturating_mul(4));
    let bpp = (bit_count / 8) as usize;
    let row_stride = ((width as usize * bpp) + 3) & !3;
    if pixel_offset.saturating_add(row_stride.saturating_mul(height as usize)) > dib.len() {
        return Err(AppErrorPayload::validation("剪贴板位图像素数据截断"));
    }

    let (r_mask, g_mask, b_mask) = if compression == 3 && dib.len() >= 52 {
        let rm = u32::from_le_bytes(dib[40..44].try_into().unwrap());
        let gm = u32::from_le_bytes(dib[44..48].try_into().unwrap());
        let bm = u32::from_le_bytes(dib[48..52].try_into().unwrap());
        if rm != 0 && gm != 0 && bm != 0 {
            (rm, gm, bm)
        } else {
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF)
        }
    } else {
        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF)
    };
    let (r_shift, g_shift, b_shift) = (
        r_mask.trailing_zeros(),
        g_mask.trailing_zeros(),
        b_mask.trailing_zeros(),
    );

    let mut rgb = vec![0u8; (width as usize) * (height as usize) * 3];
    for y in 0..height as usize {
        let src_row_idx = if top_down { y } else { (height as usize) - 1 - y };
        let src_row = &dib[pixel_offset + src_row_idx * row_stride..];
        let dst_row = &mut rgb[y * (width as usize) * 3..];
        if bit_count == 24 {
            for x in 0..width as usize {
                let o = x * 3;
                dst_row[o] = src_row[o + 2];
                dst_row[o + 1] = src_row[o + 1];
                dst_row[o + 2] = src_row[o];
            }
        } else {
            for x in 0..width as usize {
                let px = u32::from_le_bytes(src_row[x * 4..x * 4 + 4].try_into().unwrap());
                let d = x * 3;
                dst_row[d] = ((px & r_mask) >> r_shift) as u8;
                dst_row[d + 1] = ((px & g_mask) >> g_shift) as u8;
                dst_row[d + 2] = ((px & b_mask) >> b_shift) as u8;
            }
        }
    }

    let (fw, fh, frgb) = if width > MAX_COVER_WIDTH {
        downscale_rgb(&rgb, width, height, MAX_COVER_WIDTH)
    } else {
        (width, height, rgb)
    };
    encode_rgb_png(fw, fh, &frgb)
}

fn downscale_rgb(src: &[u8], w: u32, h: u32, max_w: u32) -> (u32, u32, Vec<u8>) {
    let dst_w = max_w.min(w).max(1);
    let dst_h = (((h as u64) * (dst_w as u64)) / (w as u64)).max(1) as u32;
    let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 3];
    for dy in 0..dst_h as usize {
        let sy0 = (dy * h as usize) / dst_h as usize;
        let sy1 = (((dy + 1) * h as usize) / dst_h as usize).max(sy0 + 1).min(h as usize);
        for dx in 0..dst_w as usize {
            let sx0 = (dx * w as usize) / dst_w as usize;
            let sx1 = (((dx + 1) * w as usize) / dst_w as usize).max(sx0 + 1).min(w as usize);
            let (mut rs, mut gs, mut bs, mut cnt) = (0u32, 0u32, 0u32, 0u32);
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let i = (sy * w as usize + sx) * 3;
                    rs += src[i] as u32;
                    gs += src[i + 1] as u32;
                    bs += src[i + 2] as u32;
                    cnt += 1;
                }
            }
            let di = (dy * dst_w as usize + dx) * 3;
            dst[di] = (rs / cnt) as u8;
            dst[di + 1] = (gs / cnt) as u8;
            dst[di + 2] = (bs / cnt) as u8;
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
    let Some((header, b64)) = data_url.trim().split_once(',') else {
        return Err(AppErrorPayload::validation("无效的图片 Data URL"));
    };
    if !header.starts_with("data:image/") || !header.ends_with(";base64") {
        return Err(AppErrorPayload::validation("仅支持 Base64 编码的图片数据"));
    }
    let clean: Vec<u8> = b64.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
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
            } else if let Some(v) = match b {
                b'A'..=b'Z' => Some(b - b'A'),
                b'a'..=b'z' => Some(b - b'a' + 26),
                b'0'..=b'9' => Some(b - b'0' + 52),
                b'+' => Some(62),
                b'/' => Some(63),
                _ => None,
            } {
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
pub(crate) fn read_clipboard_image_bytes() -> Result<Vec<u8>, AppErrorPayload> {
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

    let res: Result<Vec<u8>, AppErrorPayload> = (|| {
        if cf_png != 0 {
            if let Some(png) = read_clipboard_format_bytes(cf_png) {
                if png.starts_with(b"\x89PNG\r\n\x1a\n") && png.len() <= 8 * 1024 * 1024 {
                    return Ok(png);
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
                if count > 0 {
                    let len = DragQueryFileW(hdrop, 0, std::ptr::null_mut(), 0) as usize;
                    if len > 0 && len < 4096 {
                        let mut buf = vec![0u16; len + 1];
                        DragQueryFileW(hdrop, 0, buf.as_mut_ptr(), (len + 1) as u32);
                        let path = std::path::PathBuf::from(OsString::from_wide(&buf[..len]));
                        if path.is_file() {
                            return std::fs::read(&path).map_err(|e| {
                                AppErrorPayload::validation(format!("读取剪贴板图片文件失败：{e}"))
                            });
                        }
                    }
                }
            }
        }
        Err(AppErrorPayload::validation(
            "剪贴板中未找到图片，请先复制图片或在游戏中按 Ctrl + Alt + S 截屏",
        ))
    })();

    unsafe {
        CloseClipboard();
    }
    res
}

#[cfg(not(windows))]
pub(crate) fn read_clipboard_image_bytes() -> Result<Vec<u8>, AppErrorPayload> {
    Err(AppErrorPayload::validation("当前平台暂不支持系统剪贴板截图读取"))
}
