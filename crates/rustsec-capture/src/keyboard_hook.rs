use rustsec_protocol::packet::InputKeyEvent;
use std::sync::Arc;

pub type KeyCallback = Arc<dyn Fn(InputKeyEvent) + Send + Sync>;

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_SNAPSHOT,
        VK_TAB,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, MSG, WH_KEYBOARD_LL,
        WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
    static IMMERSIVE_ENABLED: AtomicBool = AtomicBool::new(false);
    static TOGGLE_IMMERSIVE_FLAG: AtomicBool = AtomicBool::new(false);
    static TOGGLE_FULLSCREEN_FLAG: AtomicBool = AtomicBool::new(false);
    static TOGGLE_MENU_FLAG: AtomicBool = AtomicBool::new(false);
    static KEY_CB: Mutex<Option<KeyCallback>> = Mutex::new(None);

    unsafe extern "system" fn ll_keyboard_proc(
        n_code: i32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        if n_code >= 0 && IMMERSIVE_ENABLED.load(Ordering::Relaxed) {
            let kb = &*(l_param.0 as *const KBDLLHOOKSTRUCT);
            let msg = w_param.0 as u32;
            let pressed = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            let vk = kb.vkCode as u16;
            let scan = kb.scanCode as u16;
            let extended = (kb.flags.0 & LLKHF_EXTENDED.0) != 0;

            let ctrl_down = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let shift_down = (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            let alt_down = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;

            // Reserve Parsec-style local shortcuts (Ctrl+Shift+I / W / M) for Rustsec client UI
            if ctrl_down && shift_down {
                if vk == b'I' as u16 {
                    if pressed {
                        TOGGLE_IMMERSIVE_FLAG.store(true, Ordering::Relaxed);
                        IMMERSIVE_ENABLED.store(false, Ordering::Relaxed);
                    }
                    return LRESULT(1);
                }
                if vk == b'W' as u16 {
                    if pressed {
                        TOGGLE_FULLSCREEN_FLAG.store(true, Ordering::Relaxed);
                    }
                    return LRESULT(1);
                }
                if vk == b'M' as u16 {
                    if pressed {
                        TOGGLE_MENU_FLAG.store(true, Ordering::Relaxed);
                    }
                    return LRESULT(1);
                }
            }

            // Capture OS-intercepted keys (Win key, Alt+Tab, Alt+Esc, Ctrl+Esc, Alt+F4, PrintScreen)
            // so they ONLY fire inside the remote PC when Immersive Mode is ON!
            let is_win_key = vk == VK_LWIN.0 || vk == VK_RWIN.0;
            let is_alt_combo = alt_down && (vk == VK_TAB.0 || vk == VK_ESCAPE.0 || vk == 0x73);
            let is_ctrl_esc = ctrl_down && vk == VK_ESCAPE.0;
            let is_prtsc = vk == VK_SNAPSHOT.0;

            if (pressed || is_up) && (is_win_key || is_alt_combo || is_ctrl_esc || is_prtsc) {
                if let Ok(guard) = KEY_CB.lock() {
                    if let Some(cb) = guard.as_ref() {
                        cb(InputKeyEvent {
                            vk_code: vk,
                            scan_code: scan,
                            pressed,
                            extended,
                        });
                    }
                }
                return LRESULT(1);
            }
        }
        CallNextHookEx(HHOOK::default(), n_code, w_param, l_param)
    }

    pub fn ensure_started() {
        if HOOK_INSTALLED.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("rustsec-immersive-hook".into())
            .spawn(|| unsafe {
                if let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0)
                {
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    let _ = UnhookWindowsHookEx(hook);
                }
            });
    }

    pub fn set_active(active: bool, cb: Option<KeyCallback>) {
        if active {
            ensure_started();
        }
        if let Ok(mut guard) = KEY_CB.lock() {
            *guard = if active { cb } else { None };
        }
        IMMERSIVE_ENABLED.store(active, Ordering::Relaxed);
    }

    pub fn take_toggle_immersive() -> bool {
        TOGGLE_IMMERSIVE_FLAG.swap(false, Ordering::Relaxed)
    }

    pub fn take_toggle_fullscreen() -> bool {
        TOGGLE_FULLSCREEN_FLAG.swap(false, Ordering::Relaxed)
    }

    pub fn take_toggle_menu() -> bool {
        TOGGLE_MENU_FLAG.swap(false, Ordering::Relaxed)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn ensure_started() {}
    pub fn set_active(_active: bool, _cb: Option<KeyCallback>) {}
    pub fn take_toggle_immersive() -> bool { false }
    pub fn take_toggle_fullscreen() -> bool { false }
    pub fn take_toggle_menu() -> bool { false }
}

pub use imp::{
    ensure_started, set_active, take_toggle_fullscreen, take_toggle_immersive, take_toggle_menu,
};
