use rustsec_protocol::packet::InputGamepadEvent;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;

/// Active Virtual Xbox 360 Controller backed directly by the Windows ViGEmBus driver (`vigem-rust`).
/// Translates EasySMX M15 / Android gamepad packets into native XInput + forwards game rumble feedback!
pub struct ActiveVirtualGamepad {
    #[cfg(windows)]
    pad: Option<vigem_rust::TargetHandle<vigem_rust::Xbox360, vigem_rust::Ready>>,
    #[cfg(windows)]
    _client: Option<vigem_rust::Client>,
    rumble_state: Arc<AtomicU16>,
    pub active: bool,
    pub status_message: String,
}

impl ActiveVirtualGamepad {
    /// Connects to ViGEmBus and plugs in a virtual Xbox 360 gamepad if driver is installed.
    pub fn connect_or_fallback() -> Self {
        let rumble_state = Arc::new(AtomicU16::new(0));

        #[cfg(windows)]
        {
            match vigem_rust::Client::connect() {
                Ok(client) => match client.new_x360_target().plug() {
                    Ok(plugged) => match plugged.wait_for_ready() {
                        Ok(pad) => {
                            if let Ok(notifications) = pad.register_notification() {
                                let rumble_clone = Arc::clone(&rumble_state);
                                std::thread::spawn(move || {
                                    while let Ok(n) = notifications.recv() {
                                        let packed =
                                            ((n.large_motor as u16) << 8) | (n.small_motor as u16);
                                        rumble_clone.store(packed, Ordering::Relaxed);
                                    }
                                });
                            }
                            return Self {
                                pad: Some(pad),
                                _client: Some(client),
                                rumble_state,
                                active: true,
                                status_message:
                                    "Virtual Xbox 360 Controller PLUGGED IN via ViGEmBus (EasySMX M15 Ready!)"
                                        .into(),
                            };
                        }
                        Err(e) => {
                            return Self {
                                pad: None,
                                _client: None,
                                rumble_state,
                                active: false,
                                status_message: format!("ViGEmBus ready wait failed: {e}"),
                            };
                        }
                    },
                    Err(e) => {
                        return Self {
                            pad: None,
                            _client: None,
                            rumble_state,
                            active: false,
                            status_message: format!("ViGEmBus plug failed: {e}"),
                        };
                    }
                },
                Err(e) => {
                    return Self {
                        pad: None,
                        _client: None,
                        rumble_state,
                        active: false,
                        status_message: format!("ViGEmBus connect unavailable: {e}"),
                    };
                }
            }
        }

        #[cfg(not(windows))]
        Self {
            rumble_state,
            active: false,
            status_message: "ViGEmBus is Windows-only".into(),
        }
    }

    /// Pushes an incoming EasySMX M15 / XInput state packet straight to Windows games.
    pub fn update(&self, ev: &InputGamepadEvent) {
        #[cfg(windows)]
        if let Some(pad) = &self.pad {
            let mut report = vigem_rust::X360Report::default();
            report.buttons = vigem_rust::X360Button::from_bits_truncate(ev.buttons);
            report.left_trigger = ev.left_trigger;
            report.right_trigger = ev.right_trigger;
            report.thumb_lx = ev.thumb_lx;
            report.thumb_ly = ev.thumb_ly;
            report.thumb_rx = ev.thumb_rx;
            report.thumb_ry = ev.thumb_ry;
            let _ = pad.update(&report);
        }
    }

    /// Returns latest Windows game haptic rumble `(large_motor, small_motor)` to forward to EasySMX M15.
    pub fn current_rumble(&self) -> (u8, u8) {
        let packed = self.rumble_state.load(Ordering::Relaxed);
        ((packed >> 8) as u8, (packed & 0xFF) as u8)
    }
}
