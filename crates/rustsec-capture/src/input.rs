use crate::vigem::ActiveVirtualGamepad;
use rustsec_protocol::packet::{InputGamepadEvent, InputKeyEvent, InputMouseEvent};

/// Tracks previous button state so SendInput only emits exact edge transitions (down/up),
/// and drives a live Virtual Xbox 360 controller via ViGEmBus when available.
pub struct WindowsInputInjector {
    prev_mouse_buttons: u8,
    pub last_gamepad: InputGamepadEvent,
    pub vigem_available: bool,
    pub virtual_gamepad: ActiveVirtualGamepad,
}

impl Default for WindowsInputInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsInputInjector {
    pub fn new() -> Self {
        let virtual_gamepad = ActiveVirtualGamepad::connect_or_fallback();
        let vigem_available = virtual_gamepad.active || check_vigem_installed();
        Self {
            prev_mouse_buttons: 0,
            last_gamepad: InputGamepadEvent::default(),
            vigem_available,
            virtual_gamepad,
        }
    }

    #[cfg(windows)]
    pub fn inject_mouse(&mut self, ev: &InputMouseEvent) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
            MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
            MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT,
            MOUSE_EVENT_FLAGS,
        };

        let mut inputs = Vec::with_capacity(2);

        // 1. Move cursor first (exact 1:1 with Primary Monitor 0 captured by DxgiCapturer::new(0))
        if ev.absolute || ev.x != 0 || ev.y != 0 {
            let mut move_flags = MOUSEEVENTF_MOVE;
            if ev.absolute {
                move_flags |= MOUSEEVENTF_ABSOLUTE;
            }
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: ev.x,
                        dy: ev.y,
                        mouseData: 0,
                        dwFlags: move_flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }

        // 2. Emit button transitions & wheel in a separate INPUT struct (much more reliable on Win11 Explorer/Terminal!)
        let mut btn_flags = MOUSE_EVENT_FLAGS(0);
        let diff = self.prev_mouse_buttons ^ ev.buttons;
        if (diff & 0x01) != 0 {
            btn_flags |= if (ev.buttons & 0x01) != 0 {
                MOUSEEVENTF_LEFTDOWN
            } else {
                MOUSEEVENTF_LEFTUP
            };
        }
        if (diff & 0x02) != 0 {
            btn_flags |= if (ev.buttons & 0x02) != 0 {
                MOUSEEVENTF_RIGHTDOWN
            } else {
                MOUSEEVENTF_RIGHTUP
            };
        }
        if (diff & 0x04) != 0 {
            btn_flags |= if (ev.buttons & 0x04) != 0 {
                MOUSEEVENTF_MIDDLEDOWN
            } else {
                MOUSEEVENTF_MIDDLEUP
            };
        }

        let mut mouse_data = 0u32;
        if ev.wheel_delta != 0 {
            btn_flags |= MOUSEEVENTF_WHEEL;
            mouse_data = (ev.wheel_delta as i32) as u32;
        }

        self.prev_mouse_buttons = ev.buttons;

        if btn_flags.0 != 0 {
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: mouse_data,
                        dwFlags: btn_flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }

        if !inputs.is_empty() {
            unsafe {
                let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            }
        }
    }

    #[cfg(not(windows))]
    pub fn inject_mouse(&mut self, _ev: &InputMouseEvent) {}

    #[cfg(windows)]
    pub fn inject_key(&mut self, ev: &InputKeyEvent) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
            KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, VIRTUAL_KEY,
        };

        let mut flags = windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(0);
        if ev.scan_code != 0 {
            flags |= KEYEVENTF_SCANCODE;
        }
        if !ev.pressed {
            flags |= KEYEVENTF_KEYUP;
        }
        if ev.extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }

        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: if ev.scan_code != 0 {
                        VIRTUAL_KEY(0)
                    } else {
                        VIRTUAL_KEY(ev.vk_code)
                    },
                    wScan: ev.scan_code,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };

        unsafe {
            let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    #[cfg(not(windows))]
    pub fn inject_key(&mut self, _ev: &InputKeyEvent) {}

    /// Updates virtual controller state (drives live ViGEmBus Xbox 360 controller for EasySMX M15!).
    pub fn inject_gamepad(&mut self, ev: &InputGamepadEvent) {
        self.last_gamepad = *ev;
        self.virtual_gamepad.update(ev);
    }

    pub fn current_rumble(&self) -> (u8, u8) {
        self.virtual_gamepad.current_rumble()
    }
}

#[cfg(windows)]
pub fn check_vigem_installed() -> bool {
    // Check if ViGEmClient.dll or ViGEmBus service driver is installed
    std::path::Path::new(r"C:\Windows\System32\drivers\ViGEmBus.sys").exists()
        || unsafe { libloading::Library::new("ViGEmClient.dll").is_ok() }
}

#[cfg(not(windows))]
pub fn check_vigem_installed() -> bool {
    false
}

/// Restores all Windows system cursors to the user's configured cursor scheme.
#[cfg(windows)]
pub fn restore_system_cursors() {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_SETCURSORS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_SETCURSORS,
            0,
            None,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
}

#[cfg(not(windows))]
pub fn restore_system_cursors() {}

/// RAII guard that hides the Host PC's Windows system cursor ONLY while a remote client is actively connected
/// so dragging windows/tabs NEVER shows a duplicate host cursor behind the client's instant 0ms cursor!
/// Automatically restores all standard Windows cursors on Drop (disconnect, timeout, or stop).
pub struct HostCursorHider {
    active: bool,
}

impl HostCursorHider {
    #[cfg(windows)]
    pub fn hide() -> Self {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateCursor, SetSystemCursor, SYSTEM_CURSOR_ID,
        };
        // All-1 AND mask + All-0 XOR mask = 100% transparent 32x32 cursor
        let and_mask = [0xFFu8; 128];
        let xor_mask = [0x00u8; 128];
        const CURSOR_IDS: &[u32] = &[
            32512, // OCR_NORMAL
            32513, // OCR_IBEAM
            32514, // OCR_WAIT
            32515, // OCR_CROSS
            32516, // OCR_UP
            32642, // OCR_SIZENWSE
            32643, // OCR_SIZENESW
            32644, // OCR_SIZEWE
            32645, // OCR_SIZENS
            32646, // OCR_SIZEALL
            32648, // OCR_NO
            32649, // OCR_HAND
            32650, // OCR_APPSTARTING
        ];

        let mut any_ok = false;
        unsafe {
            for &id in CURSOR_IDS {
                if let Ok(hcur) = CreateCursor(
                    None,
                    0,
                    0,
                    32,
                    32,
                    and_mask.as_ptr() as *const _,
                    xor_mask.as_ptr() as *const _,
                ) {
                    if SetSystemCursor(hcur, SYSTEM_CURSOR_ID(id)).is_ok() {
                        any_ok = true;
                    }
                }
            }
        }
        Self { active: any_ok }
    }

    #[cfg(not(windows))]
    pub fn hide() -> Self {
        Self { active: false }
    }
}

impl Drop for HostCursorHider {
    fn drop(&mut self) {
        if self.active {
            restore_system_cursors();
        }
    }
}
