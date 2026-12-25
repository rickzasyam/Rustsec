//! This PC's clipboard: text and pictures.

use std::time::Duration;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;

#[derive(Debug, Clone, PartialEq)]
pub enum ClipboardContent {
    Text(String),
    /// A bitmap the way Windows keeps it (CF_DIB). Windows makes the other formats from it.
    ImageDib(Vec<u8>),
}

/// Changes whenever something is copied.
pub fn clipboard_sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Another program may have it open for a moment.
fn open() -> bool {
    (0..5).any(|i| {
        std::thread::sleep(Duration::from_millis(8 * i.min(1)));
        unsafe { OpenClipboard(None) }.is_ok()
    })
}

/// Text or else a picture, if it is no larger than `most` bytes.
pub fn get_clipboard_content(most: usize) -> Option<ClipboardContent> {
    let bytes = |format| unsafe {
        let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
        let size = GlobalSize(memory);
        if size > most {
            return None;
        }
        let data = GlobalLock(memory).cast::<u8>().cast_const();
        if data.is_null() {
            return None;
        }
        let copy = std::slice::from_raw_parts(data, size).to_vec();
        let _ = GlobalUnlock(memory);
        Some(copy)
    };
    if !open() {
        return None;
    }
    let text = bytes(CF_UNICODETEXT).map(|b| {
        let letters: Vec<_> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
        String::from_utf16_lossy(&letters)
    });
    let content = match text {
        Some(text) if !text.is_empty() => Some(ClipboardContent::Text(text)),
        _ => bytes(CF_DIB).map(ClipboardContent::ImageDib),
    };
    let _ = unsafe { CloseClipboard() };
    content
}

pub fn set_clipboard_content(content: &ClipboardContent) {
    let (format, bytes) = match content {
        ClipboardContent::Text(text) => (CF_UNICODETEXT, text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()),
        ClipboardContent::ImageDib(image) => (CF_DIB, image.clone()),
    };
    if !open() {
        return;
    }
    unsafe {
        let _ = EmptyClipboard();
        if let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) {
            GlobalLock(memory).cast::<u8>().copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            let _ = GlobalUnlock(memory);
            // From here on it belongs to Windows, unless Windows refused it.
            if SetClipboardData(format, HANDLE(memory.0)).is_err() {
                let _ = GlobalFree(memory);
            }
        }
        let _ = CloseClipboard();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{GetObjectW, BITMAP, HBITMAP};
    use windows::Win32::System::StationsAndDesktops::{CreateWindowStationW, SetProcessWindowStation};

    /// Runs again in a program with a window station of its own, because Windows keeps another
    /// clipboard there. What the user has copied is never touched.
    #[test]
    fn text_and_pictures_survive_the_clipboard_of_windows() {
        const INSIDE: &str = "RUSTSEC_OTHER_CLIPBOARD";
        if std::env::var_os(INSIDE).is_none() {
            let mut again = std::process::Command::new(std::env::current_exe().unwrap());
            again.args(["--exact", "clipboard::tests::text_and_pictures_survive_the_clipboard_of_windows"]);
            let done = again.env(INSIDE, "1").output().unwrap();
            let said = String::from_utf8_lossy(&done.stdout);
            assert!(said.contains("1 passed"), "{said}");
            return;
        }
        const ALL: u32 = 0x37F;
        unsafe {
            SetProcessWindowStation(CreateWindowStationW(None, 0, ALL, None).unwrap()).unwrap();
            // The last run may have left something there.
            OpenClipboard(None).unwrap();
            EmptyClipboard().unwrap();
            CloseClipboard().unwrap();
        }
        assert_eq!(get_clipboard_content(1 << 20), None);

        // 3 by 2 pixels of 32 bits.
        let mut image = [40u32, 3, 2, 1 | 32 << 16, 0, 24, 0, 0, 0, 0].map(u32::to_le_bytes).concat();
        image.extend(0..24);
        for content in [ClipboardContent::Text("Halo é 漢 🙂\r\nbaris kedua".into()), ClipboardContent::ImageDib(image)] {
            let before = clipboard_sequence_number();
            set_clipboard_content(&content);
            assert_ne!(clipboard_sequence_number(), before);
            assert_eq!(get_clipboard_content(1 << 20), Some(content));
            assert_eq!(get_clipboard_content(10), None, "too large");
        }
        // Many programs ask for this kind of picture instead.
        const CF_BITMAP: u32 = 2;
        let mut size = BITMAP::default();
        unsafe {
            OpenClipboard(None).unwrap();
            let bitmap = HBITMAP(GetClipboardData(CF_BITMAP).unwrap().0);
            GetObjectW(bitmap, std::mem::size_of::<BITMAP>() as i32, Some((&mut size as *mut BITMAP).cast()));
            CloseClipboard().unwrap();
        }
        assert_eq!((size.bmWidth, size.bmHeight), (3, 2));
    }
}
