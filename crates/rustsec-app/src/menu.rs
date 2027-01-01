//! The menu of a connection. Windows itself opens it, so that mouse, keyboard and screen readers
//! work as in every menu, but its lines are painted here, in the colours of the main window.

use crate::gui::{gdi, CARD, DARK, EDGE, GREY, ORANGE, WHITE};
use anyhow::Result;
use egui::Color32;
use std::mem::size_of;
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Accessibility::{MSAAMENUINFO, MSAA_MENU_SIG};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_SELECTED};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

pub enum Entry<T> {
    Line,
    One(Row, T),
    /// Opens a menu of its own.
    More(Row, Vec<Entry<T>>),
}

pub struct Row {
    /// From the icons that come with Windows.
    pub icon: &'static str,
    pub text: String,
    /// The hotkey.
    pub keys: &'static str,
    /// For what can be switched on and off.
    pub on: Option<bool>,
    pub colour: Color32,
}

/// What Windows hands back when it wants to have a line painted.
#[repr(C)]
struct Item {
    /// Screen readers look for this at the very beginning.
    spoken: MSAAMENUINFO,
    text: HSTRING,
    /// Nothing for the thin line between others.
    row: Option<Row>,
    /// There is a menu behind it.
    more: bool,
    dpi: i32,
}

impl Item {
    fn new(row: Option<Row>, more: bool, dpi: i32) -> Box<Self> {
        let text = row.as_ref().map_or(HSTRING::new(), |r| HSTRING::from(format!("{} {}\t{}", r.text, state(r.on), r.keys)));
        // The text itself does not move when it is put into the box.
        let spoken = MSAAMENUINFO { dwMSAASignature: MSAA_MENU_SIG as u32, cchWText: text.len() as u32, pszWText: PWSTR(text.as_ptr().cast_mut()) };
        Box::new(Self { spoken, text, row, more, dpi })
    }

    fn scale(&self, length: i32) -> i32 {
        length * self.dpi / 96
    }

    fn height(&self) -> i32 {
        self.scale(if self.row.is_some() { 30 } else { 11 })
    }

    /// Paints the line there. Returns how wide it has to be.
    unsafe fn paint(&self, dc: HDC, place: RECT, hot: bool) -> i32 {
        let fill = |area: RECT, colour| {
            let brush = CreateSolidBrush(gdi(colour));
            FillRect(dc, &area, brush);
            let _ = DeleteObject(brush);
        };
        let (start, end) = (self.scale(14), self.scale(14));
        fill(place, if hot { CARD } else { DARK });
        let Some(row) = &self.row else {
            let top = (place.top + place.bottom) / 2;
            fill(RECT { left: place.left + start, top, right: place.right - end, bottom: top + 1 }, EDGE);
            return 0;
        };
        SetBkMode(dc, TRANSPARENT);
        let write = |(font, size, weight): (PCWSTR, i32, FONT_WEIGHT), text: &str, colour, left: i32, side| {
            // DrawTextW looks at the first letter even if there is none.
            if text.is_empty() {
                return 0;
            }
            let font = CreateFontW(-self.scale(size), 0, 0, 0, weight.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0.into(), 0, 0, CLEARTYPE_QUALITY.0.into(), 0, font);
            let before = SelectObject(dc, font);
            let (mut text, mut took) = (HSTRING::from(text).as_wide().to_vec(), SIZE::default());
            let _ = GetTextExtentPoint32W(dc, &text, &mut took);
            SetTextColor(dc, gdi(colour));
            DrawTextW(dc, &mut text, &mut RECT { left: place.left + left, right: place.right - end, ..place }, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | side);
            SelectObject(dc, before);
            let _ = DeleteObject(font);
            took.cx
        };
        let (letters, icons) = (w!("Segoe UI"), w!("Segoe MDL2 Assets"));
        write((icons, 16, FW_NORMAL), row.icon, row.colour, start, DT_LEFT);
        let mut used = self.scale(42);
        used += write((letters, 14, FW_NORMAL), &row.text, row.colour, used, DT_LEFT) + self.scale(6);
        used += write((letters, 12, FW_SEMIBOLD), state(row.on), if row.on == Some(true) { ORANGE } else { GREY }, used, DT_LEFT);
        let last = if self.more { ((w!("Segoe UI Symbol"), 11, FW_NORMAL), "\u{25B6}", WHITE) } else { ((letters, 13, FW_NORMAL), row.keys, GREY) };
        used + self.scale(28) + write(last.0, last.1, last.2, 0, DT_RIGHT) + end
    }
}

fn state(on: Option<bool>) -> &'static str {
    on.map_or("", |on| if on { "ON" } else { "OFF" })
}

/// Opens the menu with its upper left corner there. Returns what the user chose.
pub fn open<T>(window: HWND, corner: (i32, i32), entries: Vec<Entry<T>>) -> Result<Option<T>> {
    let (mut items, mut choices) = (vec![], vec![]);
    unsafe {
        let menu = build(entries, GetDpiForWindow(window) as i32, &mut items, &mut choices)?;
        let ground = CreateSolidBrush(gdi(DARK));
        let look = MENUINFO { cbSize: size_of::<MENUINFO>() as u32, fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS, hbrBack: ground, ..Default::default() };
        let _ = SetMenuInfo(menu, &look);
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_NOANIMATION, corner.0, corner.1, 0, window, None).0;
        let _ = (DestroyMenu(menu), DeleteObject(ground));
        // They are counted from 1; 0 stands for none.
        Ok((picked > 0).then(|| choices.swap_remove(picked as usize - 1)))
    }
}

/// Windows keeps the addresses of the `items`: each has its own box, and all have to outlive the menu.
fn build<T>(entries: Vec<Entry<T>>, dpi: i32, items: &mut Vec<Box<Item>>, choices: &mut Vec<T>) -> Result<HMENU> {
    let menu = unsafe { CreatePopupMenu()? };
    for entry in entries {
        let (flags, id, item) = match entry {
            Entry::Line => (MF_SEPARATOR, 0, Item::new(None, false, dpi)),
            Entry::One(row, choice) => {
                choices.push(choice);
                (MF_STRING, choices.len(), Item::new(Some(row), false, dpi))
            }
            Entry::More(row, inside) => (MF_POPUP, build(inside, dpi, items, choices)?.0 as usize, Item::new(Some(row), true, dpi)),
        };
        unsafe { AppendMenuW(menu, MF_OWNERDRAW | flags, id, PCWSTR((&*item as *const Item).cast()))? };
        items.push(item);
    }
    Ok(menu)
}

/// Windows asks how big a line gets.
pub fn measure(l: LPARAM) {
    let size = unsafe { &mut *(l.0 as *mut MEASUREITEMSTRUCT) };
    let item = unsafe { &*(size.itemData as *const Item) };
    unsafe {
        // Painting on nothing tells how much room it takes.
        let dc = CreateCompatibleDC(None);
        (size.itemWidth, size.itemHeight) = (item.paint(dc, RECT::default(), false) as u32, item.height() as u32);
        let _ = DeleteDC(dc);
    }
}

/// Windows wants to have a line painted.
pub fn paint(l: LPARAM) {
    let order = unsafe { &*(l.0 as *const DRAWITEMSTRUCT) };
    let (item, place) = (unsafe { &*(order.itemData as *const Item) }, order.rcItem);
    unsafe {
        item.paint(order.hDC, place, order.itemState.0 & ODS_SELECTED.0 != 0);
        // Or Windows paints its own arrow on top of this one.
        ExcludeClipRect(order.hDC, place.left, place.top, place.right, place.bottom);
    }
}

/// An open menu has nothing to do. Cuts off the light edge that Windows painted around it.
pub fn trim(menu: HWND) {
    let mut at = RECT::default();
    unsafe {
        if GetWindowRgnBox(menu, &mut at).0 == 0 && GetWindowRect(menu, &mut at).is_ok() {
            SetWindowRgn(menu, CreateRoundRectRgn(1, 1, at.right - at.left, at.bottom - at.top, 9, 9), true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The line as Windows would show it: its width and the colour of every pixel.
    fn painted(row: Row, more: bool, hot: bool) -> (i32, Vec<Color32>) {
        let item = Item::new(Some(row), more, 144);
        let mut size = MEASUREITEMSTRUCT { itemData: &*item as *const Item as usize, ..Default::default() };
        measure(LPARAM(&mut size as *mut _ as isize));
        let (w, h) = (size.itemWidth as i32, size.itemHeight as i32);
        assert_eq!(h, 45);
        unsafe {
            let (dc, mut bits) = (CreateCompatibleDC(None), std::ptr::null_mut());
            let header = BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
            let bitmap = CreateDIBSection(dc, &BITMAPINFO { bmiHeader: header, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            SelectObject(dc, bitmap);
            item.paint(dc, RECT { left: 0, top: 0, right: w, bottom: h }, hot);
            let _ = GdiFlush();
            let pixels = std::slice::from_raw_parts(bits.cast::<[u8; 4]>(), (w * h) as usize).iter().map(|p| Color32::from_rgb(p[2], p[1], p[0])).collect();
            let _ = (DeleteDC(dc), DeleteObject(bitmap));
            (w, pixels)
        }
    }

    fn row(on: Option<bool>) -> Row {
        Row { icon: "\u{E767}", text: "Sound".into(), keys: "Ctrl+Shift+S", on, colour: WHITE }
    }

    #[test]
    fn a_line_shows_its_icon_its_text_whether_it_is_on_and_its_hotkey() {
        let (width, on) = painted(row(Some(true)), false, false);
        let count = |pixels: &[Color32], colour| pixels.iter().filter(|p| **p == colour).count();
        assert!(count(&on, ORANGE) > 20 && count(&on, WHITE) > 50 && count(&on, GREY) > 20, "{} {} {}", count(&on, ORANGE), count(&on, WHITE), count(&on, GREY));
        let (_, off) = painted(row(Some(false)), false, false);
        assert!(count(&off, ORANGE) == 0 && count(&off, DARK) > count(&off, CARD));
        // The mouse is over it.
        let (_, hot) = painted(row(None), false, true);
        assert!(count(&hot, CARD) > count(&hot, DARK));

        // From left to right, what is not ground: nothing runs into the edge or into something else.
        let used = |x: i32| (0..45).any(|y| on[(y * width + x) as usize] != DARK);
        let starts: Vec<i32> = (1..width).filter(|x| used(*x) && (1..=12).all(|back| *x < back || !used(*x - back))).collect();
        assert!(starts.len() == 3 && starts[0] >= 15 && !used(width - 15), "{starts:?} of {width}");
    }
}
