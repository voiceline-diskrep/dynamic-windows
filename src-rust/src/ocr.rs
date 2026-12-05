//! Native Offline Screen OCR ("Copy text from screen")
//! Captures the desktop via GDI BitBlt, presents a zero-latency native Win32 region selector,
//! and extracts text offline via WinRT Windows::Media::Ocr::OcrEngine.

use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{HSTRING, PCWSTR};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, DeleteDC,
    DeleteObject, EndPaint, GetDC, GetDIBits, GetStockObject, InvalidateRect, Rectangle,
    ReleaseDC, SelectObject, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HOLLOW_BRUSH, PAINTSTRUCT, PS_SOLID, SRCCOPY,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, LoadCursorW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage, UnregisterClassW,
    GWLP_USERDATA, IDC_CROSS, MSG, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOW, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

static OCR_RUNNING: AtomicBool = AtomicBool::new(false);

pub struct ScreenSnapshot {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
}

struct OverlayState {
    width: i32,
    height: i32,
    bright_bgra: Vec<u8>,
    dimmed_bgra: Vec<u8>,
    dragging: bool,
    start_x: i32,
    start_y: i32,
    cur_x: i32,
    cur_y: i32,
    confirmed: Option<(i32, i32, i32, i32)>,
}

pub fn normalize_rect(x1: i32, y1: i32, x2: i32, y2: i32, max_w: i32, max_h: i32) -> (i32, i32, i32, i32) {
    let left = x1.min(x2).clamp(0, max_w.max(0));
    let right = x1.max(x2).clamp(0, max_w.max(0));
    let top = y1.min(y2).clamp(0, max_h.max(0));
    let bottom = y1.max(y2).clamp(0, max_h.max(0));
    (left, top, right, bottom)
}

pub fn crop_bgra_region(
    bgra: &[u8],
    full_w: i32,
    full_h: i32,
    rect: (i32, i32, i32, i32),
) -> Option<(Vec<u8>, u32, u32)> {
    if full_w <= 0 || full_h <= 0 {
        return None;
    }
    let (l, t, r, b) = normalize_rect(rect.0, rect.1, rect.2, rect.3, full_w, full_h);
    let cw = r - l;
    let ch = b - t;
    if cw < 6 || ch < 6 {
        return None;
    }
    let stride = (full_w as usize) * 4;
    if bgra.len() < stride * (full_h as usize) {
        return None;
    }
    let mut out = vec![0u8; (cw as usize) * (ch as usize) * 4];
    for row in 0..(ch as usize) {
        let src_start = ((t as usize) + row) * stride + (l as usize) * 4;
        let dst_start = row * (cw as usize) * 4;
        let row_bytes = (cw as usize) * 4;
        out[dst_start..dst_start + row_bytes].copy_from_slice(&bgra[src_start..src_start + row_bytes]);
    }
    Some((out, cw as u32, ch as u32))
}

fn capture_virtual_screen_bgra() -> Option<ScreenSnapshot> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return None;
        }
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }
        let bmp = CreateCompatibleBitmap(screen_dc, vw, vh);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }
        let old = SelectObject(mem_dc, bmp);
        let ok = BitBlt(mem_dc, 0, 0, vw, vh, screen_dc, vx, vy, SRCCOPY).is_ok();
        let mut bgra = vec![0u8; (vw as usize) * (vh as usize) * 4];
        let mut got = false;
        if ok {
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = vw;
            bmi.bmiHeader.biHeight = -vh; // top-down
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB.0;
            let rows = GetDIBits(
                mem_dc,
                bmp,
                0,
                vh as u32,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            got = rows > 0;
        }
        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        if !got {
            return None;
        }
        // Ensure opaque alpha for WinRT SoftwareBitmap
        for px in bgra.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Some(ScreenSnapshot {
            origin_x: vx,
            origin_y: vy,
            width: vw,
            height: vh,
            bgra,
        })
    }
}

fn make_dimmed_copy(bgra: &[u8]) -> Vec<u8> {
    let mut dimmed = vec![0u8; bgra.len()];
    for (src, dst) in bgra.chunks_exact(4).zip(dimmed.chunks_exact_mut(4)) {
        dst[0] = ((src[0] as u16 * 135) >> 8) as u8;
        dst[1] = ((src[1] as u16 * 135) >> 8) as u8;
        dst[2] = ((src[2] as u16 * 135) >> 8) as u8;
        dst[3] = 255;
    }
    dimmed
}

fn loword_i32(v: isize) -> i32 {
    (v as i16) as i32
}

fn hiword_i32(v: isize) -> i32 {
    ((v >> 16) as i16) as i32
}

unsafe extern "system" fn ocr_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayState;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                st.dragging = true;
                st.start_x = loword_i32(lparam.0);
                st.start_y = hiword_i32(lparam.0);
                st.cur_x = st.start_x;
                st.cur_y = st.start_y;
                SetCapture(hwnd);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                if st.dragging {
                    st.cur_x = loword_i32(lparam.0);
                    st.cur_y = hiword_i32(lparam.0);
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                if st.dragging {
                    st.dragging = false;
                    let _ = ReleaseCapture();
                    st.cur_x = loword_i32(lparam.0);
                    st.cur_y = hiword_i32(lparam.0);
                    st.confirmed = Some(normalize_rect(
                        st.start_x, st.start_y, st.cur_x, st.cur_y, st.width, st.height,
                    ));
                    PostQuitMessage(0);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            if !ptr.is_null() {
                (*ptr).confirmed = None;
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                if !ptr.is_null() {
                    (*ptr).confirmed = None;
                }
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !ptr.is_null() && !hdc.is_invalid() {
                let st = &*ptr;
                let mut bmi = BITMAPINFO::default();
                bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bmi.bmiHeader.biWidth = st.width;
                bmi.bmiHeader.biHeight = -st.height; // top-down
                bmi.bmiHeader.biPlanes = 1;
                bmi.bmiHeader.biBitCount = 32;
                bmi.bmiHeader.biCompression = BI_RGB.0;

                // 1. Draw dimmed desktop background
                let _ = StretchDIBits(
                    hdc,
                    0,
                    0,
                    st.width,
                    st.height,
                    0,
                    0,
                    st.width,
                    st.height,
                    Some(st.dimmed_bgra.as_ptr() as *const _),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );

                // 2. If dragging, draw bright sharp cutout & sky-blue selection frame
                if st.dragging {
                    let (l, t, r, b) = normalize_rect(
                        st.start_x, st.start_y, st.cur_x, st.cur_y, st.width, st.height,
                    );
                    let rw = r - l;
                    let rh = b - t;
                    if rw > 2 && rh > 2 {
                        let _ = StretchDIBits(
                            hdc,
                            l,
                            t,
                            rw,
                            rh,
                            l,
                            st.height - b,
                            rw,
                            rh,
                            Some(st.bright_bgra.as_ptr() as *const _),
                            &bmi,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        );
                        let pen = CreatePen(PS_SOLID, 2, COLORREF(0x00F8BD38)); // RGB(56, 189, 248)
                        let old_pen = SelectObject(hdc, pen);
                        let old_brush = SelectObject(hdc, GetStockObject(HOLLOW_BRUSH));
                        let _ = Rectangle(hdc, l, t, r, b);
                        let _ = SelectObject(hdc, old_brush);
                        let _ = SelectObject(hdc, old_pen);
                        let _ = DeleteObject(pen);
                    }
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_region_selector(snap: &ScreenSnapshot) -> Option<(i32, i32, i32, i32)> {
    let class_name: Vec<u16> = "DynamicWindowsOcrOverlay\0".encode_utf16().collect();
    let dimmed = make_dimmed_copy(&snap.bgra);
    let mut state = Box::new(OverlayState {
        width: snap.width,
        height: snap.height,
        bright_bgra: snap.bgra.clone(),
        dimmed_bgra: dimmed,
        dragging: false,
        start_x: 0,
        start_y: 0,
        cur_x: 0,
        cur_y: 0,
        confirmed: None,
    });

    unsafe {
        let hinst: HINSTANCE = HINSTANCE::default();
        let cursor = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(ocr_wnd_proc),
            hInstance: hinst,
            hCursor: cursor,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP | WS_VISIBLE,
            snap.origin_x,
            snap.origin_y,
            snap.width,
            snap.height,
            None,
            None,
            hinst,
            None,
        )
        .ok()?;

        let raw_ptr = &mut *state as *mut OverlayState as isize;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(hwnd, None, false);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = DestroyWindow(hwnd);
        let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), hinst);
    }

    state.confirmed
}

fn recognize_bgra_text(bgra: &[u8], w: u32, h: u32) -> Result<String, String> {
    let writer = DataWriter::new().map_err(|e| format!("DataWriter init failed: {}", e))?;
    writer
        .WriteBytes(bgra)
        .map_err(|e| format!("WriteBytes failed: {}", e))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| format!("DetachBuffer failed: {}", e))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        w as i32,
        h as i32,
    )
    .map_err(|e| format!("SoftwareBitmap failed: {}", e))?;

    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .or_else(|_| {
            let lang = Language::CreateLanguage(&HSTRING::from("en-US"))?;
            OcrEngine::TryCreateFromLanguage(&lang)
        })
        .map_err(|e| format!("Windows OCR engine unavailable: {}", e))?;

    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| format!("RecognizeAsync start failed: {}", e))?
        .get()
        .map_err(|e| format!("RecognizeAsync wait failed: {}", e))?;

    let lines = result
        .Lines()
        .map_err(|e| format!("OCR Lines failed: {}", e))?;
    let mut out_lines = Vec::new();
    for line in lines {
        if let Ok(t) = line.Text() {
            let s = t.to_string();
            if !s.trim().is_empty() {
                out_lines.push(s);
            }
        }
    }
    Ok(out_lines.join("\r\n"))
}

pub enum OcrOutcome {
    Cancelled,
    Empty,
    Copied(String),
    Error(String),
}

pub fn capture_and_extract_text() -> OcrOutcome {
    if OCR_RUNNING.swap(true, Ordering::SeqCst) {
        return OcrOutcome::Cancelled;
    }
    let result = (|| {
        let Some(snap) = capture_virtual_screen_bgra() else {
            return OcrOutcome::Error("Screen capture failed".to_string());
        };
        let Some(rect) = run_region_selector(&snap) else {
            return OcrOutcome::Cancelled;
        };
        let Some((cropped, cw, ch)) = crop_bgra_region(&snap.bgra, snap.width, snap.height, rect)
        else {
            return OcrOutcome::Cancelled;
        };
        match recognize_bgra_text(&cropped, cw, ch) {
            Ok(text) => {
                let trimmed = text.trim().to_string();
                if trimmed.is_empty() {
                    OcrOutcome::Empty
                } else {
                    OcrOutcome::Copied(trimmed)
                }
            }
            Err(e) => OcrOutcome::Error(e),
        }
    })();
    OCR_RUNNING.store(false, Ordering::SeqCst);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_crops_bgra_region_accurately() {
        // 10x10 BGRA image where pixel (x, y) has B = x, G = y
        let mut img = vec![0u8; 10 * 10 * 4];
        for y in 0..10 {
            for x in 0..10 {
                let i = (y * 10 + x) * 4;
                img[i] = x as u8;
                img[i + 1] = y as u8;
                img[i + 2] = 128;
                img[i + 3] = 255;
            }
        }
        // Reversed coordinates (8, 8) -> (1, 2) should normalize to (1, 2, 8, 8) = 7x6
        let (cropped, cw, ch) = crop_bgra_region(&img, 10, 10, (8, 8, 1, 2)).expect("valid crop");
        assert_eq!((cw, ch), (7, 6));
        // Top-left pixel of crop should be original (1, 2)
        assert_eq!(cropped[0], 1);
        assert_eq!(cropped[1], 2);

        // Too small (< 6x6) returns None
        assert!(crop_bgra_region(&img, 10, 10, (2, 2, 5, 5)).is_none());
    }
}
