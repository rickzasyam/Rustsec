//! Native Win32 Host Display Resolution Switcher (`ChangeDisplaySettingsExW`, Parsec-style!).
//! - Temporarily switches the Host Windows display to match the Client's native resolution
//!   (e.g., 2560x1440 -> 1920x1080) using `CDS_FULLSCREEN` (never corrupts Windows Registry!).
//! - Automatically restores the exact original Host resolution & refresh rate on disconnect or Drop.
//! - Provides `primary_screen_resolution()` for clients to report their native monitor size.

#[cfg(windows)]
pub fn primary_screen_resolution() -> (u32, u32) {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(640) as u32;
        let h = GetSystemMetrics(SM_CYSCREEN).max(480) as u32;
        (w, h)
    }
}

#[cfg(not(windows))]
pub fn primary_screen_resolution() -> (u32, u32) {
    (1920, 1080)
}

/// Safety-net call on app startup: restores default registry display mode in case a prior session crashed.
#[cfg(windows)]
pub fn restore_default_display_mode() {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{ChangeDisplaySettingsExW, CDS_TYPE};
    unsafe {
        let _ = ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None);
    }
}

#[cfg(not(windows))]
pub fn restore_default_display_mode() {}

#[derive(Debug)]
pub struct HostDisplayManager {
    switched: bool,
    current_req: (u32, u32),
}

impl Default for HostDisplayManager {
    fn default() -> Self {
        Self::new()
    }
}

impl HostDisplayManager {
    pub fn new() -> Self {
        Self {
            switched: false,
            current_req: (0, 0),
        }
    }

    /// Switches the primary Windows display natively to `(req_w, req_h)` if supported by the monitor/GPU.
    /// Passing `(0, 0)` restores the Host's original native resolution (e.g. `2560x1440`).
    /// Returns `(mode_changed, matched_natively)`:
    /// - `matched_natively == true`: Windows display itself is now at `(req_w, req_h)` (1:1 pixel-perfect!).
    /// - `matched_natively == false`: exotic aspect ratio (e.g. 2400x1080 20:9 on a 16:9 monitor) —
    ///   caller should apply clean GPU VRAM scaling instead.
    #[cfg(windows)]
    pub fn apply_resolution(&mut self, req_w: u32, req_h: u32) -> (bool, bool) {
        use windows::core::PCWSTR;
        use windows::Win32::Graphics::Gdi::{
            ChangeDisplaySettingsExW, EnumDisplaySettingsExW, CDS_FULLSCREEN, DEVMODEW,
            DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
            ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE,
        };

        if req_w == 0 || req_h == 0 {
            let changed = self.restore();
            self.current_req = (0, 0);
            return (changed, true);
        }

        if self.current_req == (req_w, req_h) && self.switched {
            return (false, true);
        }

        unsafe {
            let mut cur = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            if !EnumDisplaySettingsExW(
                PCWSTR::null(),
                ENUM_CURRENT_SETTINGS,
                &mut cur,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
            .as_bool()
            {
                return (false, false);
            }

            if cur.dmPelsWidth == req_w && cur.dmPelsHeight == req_h {
                self.current_req = (req_w, req_h);
                return (false, true);
            }

            // Find the best matching native mode with highest refresh rate (32-bit color)
            let mut best: Option<DEVMODEW> = None;
            let mut idx = 0u32;
            loop {
                let mut dm = DEVMODEW {
                    dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                    ..Default::default()
                };
                if !EnumDisplaySettingsExW(
                    PCWSTR::null(),
                    ENUM_DISPLAY_SETTINGS_MODE(idx),
                    &mut dm,
                    ENUM_DISPLAY_SETTINGS_FLAGS(0),
                )
                .as_bool()
                {
                    break;
                }
                idx += 1;
                if dm.dmPelsWidth == req_w && dm.dmPelsHeight == req_h && dm.dmBitsPerPel == 32 {
                    let take = match &best {
                        None => true,
                        Some(b) => dm.dmDisplayFrequency > b.dmDisplayFrequency,
                    };
                    if take {
                        best = Some(dm);
                    }
                }
            }

            let Some(mut mode) = best else {
                // Exotic aspect ratio not exposed natively by this monitor (e.g. 2400x1080 20:9) -> GPU scale
                let restored = self.restore();
                self.current_req = (req_w, req_h);
                return (restored, false);
            };

            mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
            let res = ChangeDisplaySettingsExW(
                PCWSTR::null(),
                Some(&mode),
                None,
                CDS_FULLSCREEN,
                None,
            );
            if res == DISP_CHANGE_SUCCESSFUL {
                self.switched = true;
                self.current_req = (req_w, req_h);
                (true, true)
            } else {
                (false, false)
            }
        }
    }

    #[cfg(not(windows))]
    pub fn apply_resolution(&mut self, _req_w: u32, _req_h: u32) -> (bool, bool) {
        (false, false)
    }

    /// Restores the Host display's exact original Windows resolution & refresh rate.
    #[cfg(windows)]
    pub fn restore(&mut self) -> bool {
        use windows::core::PCWSTR;
        use windows::Win32::Graphics::Gdi::{ChangeDisplaySettingsExW, CDS_TYPE};

        if !self.switched {
            return false;
        }
        unsafe {
            let _ = ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None);
        }
        self.switched = false;
        self.current_req = (0, 0);
        true
    }

    #[cfg(not(windows))]
    pub fn restore(&mut self) -> bool {
        false
    }
}

impl Drop for HostDisplayManager {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}
