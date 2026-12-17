pub mod audio_wasapi;
pub mod clipboard;
pub mod codec;
pub mod display;
pub mod dxgi;
pub mod gpu_convert;
pub mod hw_decoder;
pub mod hw_encoder;
pub mod input;
pub mod keyboard_hook;
pub mod nvenc;
pub mod profile;
pub mod vigem;

/// Upgrades Windows system timer granularity from 15.6 ms -> 1.0 ms (`timeBeginPeriod(1)`),
/// eliminating hidden +12-15ms sleep overshoots in capture, audio, and pacing loops (Parsec/Moonlight standard).
#[cfg(windows)]
pub fn enable_high_res_timer() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| unsafe {
        if let Ok(lib) = libloading::Library::new("winmm.dll") {
            if let Ok(func) = lib.get::<unsafe extern "system" fn(u32) -> u32>(b"timeBeginPeriod\0") {
                let _ = func(1);
            }
            // Keep winmm.dll loaded for the lifetime of the process so 1ms period remains active.
            std::mem::forget(lib);
        }
    });
}

#[cfg(not(windows))]
pub fn enable_high_res_timer() {}
