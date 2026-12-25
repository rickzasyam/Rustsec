//! Sound from the PC's speakers to the viewer's.

use rustsec_capture::audio_wasapi::{Listener, Player};
use rustsec_protocol::audio::{decode_stereo_adpcm, encode_stereo_adpcm, is_silent_pcm};
use std::sync::mpsc::Receiver;
use std::thread::sleep;
use std::time::Duration;

/// Sends what the speakers play, until `wanted` says `None`: the viewer is gone.
pub fn listen(wanted: impl Fn() -> Option<bool>, send: impl Fn(Vec<u8>)) {
    let (mut listener, mut quiet) = (None, 0);
    while let Some(on) = wanted() {
        if on && listener.is_none() {
            listener = Listener::new().ok();
        }
        let Some(heard) = listener.as_mut().filter(|_| on).and_then(|l| l.heard().ok()) else {
            // Nobody wants it, there are no speakers, or the user has just chosen others.
            listener = None;
            sleep(Duration::from_millis(300));
            continue;
        };
        for piece in heard {
            quiet = if is_silent_pcm(&piece) { quiet + 1 } else { 0 };
            // A quarter of a second of silence lets the sound end; after that it only costs line.
            if quiet <= 25 {
                send(encode_stereo_adpcm(&piece));
            }
        }
        sleep(Duration::from_millis(3));
    }
}

/// Plays what arrives, until nothing can arrive any more.
pub fn play(arrivals: Receiver<Vec<u8>>) {
    let mut player: Option<Player> = None;
    for piece in &arrivals {
        let Some(sound) = decode_stereo_adpcm(&piece) else { continue };
        player = player.or_else(|| Player::new().ok());
        if player.as_mut().is_none_or(|p| p.play(&sound).is_err()) {
            // No speakers, or the user has just chosen others.
            player = None;
            sleep(Duration::from_millis(300));
            while arrivals.try_recv().is_ok() {}
        }
    }
}
