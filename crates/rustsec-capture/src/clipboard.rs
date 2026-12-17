//! Native Win32 Bi-Directional Clipboard Synchronization (Parsec-style — Text + Images!).
//! Polls `GetClipboardSequenceNumber()` (zero CPU overhead) and exchanges UTF-16 <-> UTF-8 text
//! AND `CF_DIB` bitmap images (WhatsApp Copy Image, Snipping Tool, Chrome Copy Image) cleanly
//! between Client and Host without any external clipboard crate dependencies.

#[derive(Debug, Clone)]
pub enum ClipboardContent {
    Text(String),
    ImageDib(Vec<u8>),
}

#[cfg(windows)]
pub fn clipboard_sequence_number() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
pub fn clipboard_sequence_number() -> u32 {
    0
}

#[cfg(windows)]
pub fn get_clipboard_content(max_utf8_bytes: usize, max_dib_bytes: usize) -> Option<ClipboardContent> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        let has_text = IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok();
        let has_dib = max_dib_bytes >= 40 && IsClipboardFormatAvailable(CF_DIB).is_ok();
        if !has_text && !has_dib {
            return None;
        }
        if OpenClipboard(None).is_err() {
            return None;
        }
        let mut result = None;

        if has_text {
            if let Ok(handle) = GetClipboardData(CF_UNICODETEXT) {
                let hglobal = HGLOBAL(handle.0);
                let ptr = GlobalLock(hglobal) as *const u16;
                if !ptr.is_null() {
                    let mut len = 0usize;
                    let max_u16 = (max_utf8_bytes / 2).max(1024);
                    while len < max_u16 && *ptr.add(len) != 0 {
                        len += 1;
                    }
                    let slice = std::slice::from_raw_parts(ptr, len);
                    let mut s = String::from_utf16_lossy(slice);
                    if s.len() > max_utf8_bytes {
                        let mut end = max_utf8_bytes;
                        while end > 0 && !s.is_char_boundary(end) {
                            end -= 1;
                        }
                        s.truncate(end);
                    }
                    if !s.is_empty() {
                        result = Some(ClipboardContent::Text(s));
                    }
                    let _ = GlobalUnlock(hglobal);
                }
            }
        }

        if result.is_none() && has_dib {
            if let Ok(handle) = GetClipboardData(CF_DIB) {
                let hglobal = HGLOBAL(handle.0);
                let sz = GlobalSize(hglobal);
                if sz >= 40 && sz <= max_dib_bytes {
                    let ptr = GlobalLock(hglobal) as *const u8;
                    if !ptr.is_null() {
                        let bytes = std::slice::from_raw_parts(ptr, sz).to_vec();
                        result = Some(ClipboardContent::ImageDib(bytes));
                        let _ = GlobalUnlock(hglobal);
                    }
                }
            }
        }

        let _ = CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
pub fn get_clipboard_content(_max_utf8_bytes: usize, _max_dib_bytes: usize) -> Option<ClipboardContent> {
    None
}

pub fn get_clipboard_text(max_utf8_bytes: usize) -> Option<String> {
    match get_clipboard_content(max_utf8_bytes, 0) {
        Some(ClipboardContent::Text(s)) => Some(s),
        _ => None,
    }
}

#[cfg(windows)]
fn set_clipboard_raw(format: u32, bytes: &[u8]) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    if bytes.is_empty() {
        return false;
    }

    unsafe {
        // Retry briefly if another app momentarily holds the clipboard lock
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        if !opened {
            return false;
        }

        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else {
            let _ = CloseClipboard();
            return false;
        };

        let dst = GlobalLock(hmem) as *mut u8;
        if dst.is_null() {
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let _ = GlobalUnlock(hmem);

        let ok = SetClipboardData(format, HANDLE(hmem.0)).is_ok();
        if !ok {
            let _ = GlobalFree(hmem);
        }
        let _ = CloseClipboard();
        ok
    }
}

#[cfg(windows)]
pub fn set_clipboard_text(text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe {
        std::slice::from_raw_parts(
            wide.as_ptr() as *const u8,
            wide.len() * std::mem::size_of::<u16>(),
        )
    };
    set_clipboard_raw(CF_UNICODETEXT, bytes)
}

#[cfg(not(windows))]
pub fn set_clipboard_text(_text: &str) -> bool {
    false
}

/// Writes a Windows `CF_DIB` image to the clipboard (Windows automatically synthesizes
/// `CF_BITMAP` & `CF_DIBV5` so WhatsApp, Antigravity, Chrome, Paint & Discord all accept `Ctrl+V`!).
#[cfg(windows)]
pub fn set_clipboard_dib(dib_bytes: &[u8]) -> bool {
    const CF_DIB: u32 = 8;
    if dib_bytes.len() < 40 {
        return false;
    }
    set_clipboard_raw(CF_DIB, dib_bytes)
}

#[cfg(not(windows))]
pub fn set_clipboard_dib(_dib_bytes: &[u8]) -> bool {
    false
}
