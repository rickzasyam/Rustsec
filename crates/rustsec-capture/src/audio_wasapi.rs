//! What this PC's speakers play, and playing on them. Always 48 kHz stereo.

use anyhow::{ensure, Result};
use rustsec_protocol::audio::{AUDIO_CHANNELS, AUDIO_FRAME_SAMPLES_PER_CH, AUDIO_SAMPLE_RATE};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

const MS: u32 = AUDIO_SAMPLE_RATE / 1000;

/// The speakers the user chose in Windows.
struct Speakers {
    client: IAudioClient,
    list: IMMDeviceEnumerator,
    name: Vec<u16>,
    checked: Instant,
}

fn chosen(list: &IMMDeviceEnumerator) -> Result<(IMMDevice, Vec<u16>)> {
    unsafe {
        let device = list.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let name = device.GetId()?;
        let copy = name.as_wide().to_vec();
        windows::Win32::System::Com::CoTaskMemFree(Some(name.0.cast()));
        Ok((device, copy))
    }
}

impl Speakers {
    fn open(flags: u32, buffer: Duration) -> Result<Self> {
        let block = AUDIO_CHANNELS * 2;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: AUDIO_CHANNELS,
            nSamplesPerSec: AUDIO_SAMPLE_RATE,
            nAvgBytesPerSec: AUDIO_SAMPLE_RATE * u32::from(block),
            nBlockAlign: block,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // Windows converts from and to whatever the speakers really use.
        let flags = flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let list: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let (device, name) = chosen(&list)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer.as_nanos() as i64 / 100, 0, &format, None)?;
            Ok(Self { client, list, name, checked: Instant::now() })
        }
    }

    /// Fails once the user has chosen others: these would stay silent.
    fn check(&mut self) -> Result<()> {
        if self.checked.elapsed() > Duration::from_secs(1) {
            self.checked = Instant::now();
            ensure!(chosen(&self.list)?.1 == self.name, "other speakers were chosen");
        }
        Ok(())
    }
}

pub struct Listener {
    speakers: Speakers,
    capture: IAudioCaptureClient,
    rest: Vec<i16>,
}

impl Listener {
    pub fn new() -> Result<Self> {
        let speakers = Speakers::open(AUDCLNT_STREAMFLAGS_LOOPBACK, Duration::from_millis(100))?;
        unsafe {
            let capture = speakers.client.GetService()?;
            speakers.client.Start()?;
            Ok(Self { speakers, capture, rest: vec![] })
        }
    }

    /// What was played since the last call, in pieces of 10 ms. After an error, start anew.
    pub fn heard(&mut self) -> Result<Vec<Vec<i16>>> {
        self.speakers.check()?;
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let samples = frames as usize * usize::from(AUDIO_CHANNELS);
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.rest.resize(self.rest.len() + samples, 0);
                } else {
                    self.rest.extend_from_slice(std::slice::from_raw_parts(data.cast(), samples));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        let piece = AUDIO_FRAME_SAMPLES_PER_CH * usize::from(AUDIO_CHANNELS);
        let rest = self.rest.split_off(self.rest.len() / piece * piece);
        Ok(std::mem::replace(&mut self.rest, rest).chunks(piece).map(<[i16]>::to_vec).collect())
    }
}

pub struct Player {
    speakers: Speakers,
    render: IAudioRenderClient,
}

impl Player {
    pub fn new() -> Result<Self> {
        let speakers = Speakers::open(0, Duration::from_millis(100))?;
        unsafe {
            let render = speakers.client.GetService()?;
            speakers.client.Start()?;
            Ok(Self { speakers, render })
        }
    }

    /// Plays this after what is still waiting. After an error, start anew.
    pub fn play(&mut self, sound: &[i16]) -> Result<()> {
        self.speakers.check()?;
        unsafe {
            let queued = self.speakers.client.GetCurrentPadding()?;
            let Some(silence) = cushion(queued) else { return Ok(()) };
            let frames = silence + sound.len() as u32 / u32::from(AUDIO_CHANNELS);
            if queued + frames > self.speakers.client.GetBufferSize()? {
                return Ok(());
            }
            let silence = silence as usize * usize::from(AUDIO_CHANNELS);
            let into: *mut i16 = self.render.GetBuffer(frames)?.cast();
            into.write_bytes(0, silence);
            into.add(silence).copy_from_nonoverlapping(sound.as_ptr(), sound.len() / 2 * 2);
            self.render.ReleaseBuffer(frames, 0)?;
        }
        Ok(())
    }
}

/// Samples (left and right count as one) of silence to play before new sound, or `None` to leave
/// that sound out.
fn cushion(queued: u32) -> Option<u32> {
    match queued {
        // The speakers ran dry. Start a little late, so that the next pieces may be late too.
        0 => Some(20 * MS),
        // Too far behind the picture.
        _ if queued > 60 * MS => None,
        _ => Some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{rngs::StdRng, Rng, SeedableRng};

    /// Plays ten seconds of sound that arrives `late` samples late at most. Returns how often the
    /// speakers ran dry, and how much was waiting at the end.
    fn listen(late: u32, stall: std::ops::Range<u32>) -> (u32, u32) {
        let mut rng = StdRng::seed_from_u64(5);
        let (mut now, mut queued, mut dry) = (0, 0u32, 0);
        for piece in 0..1000 {
            let due = piece * 480 + rng.gen_range(0..=late);
            let arrives = if stall.contains(&piece) { stall.end * 480 } else { due }.max(now);
            dry += u32::from(piece > 0 && arrives - now >= queued);
            queued = queued.saturating_sub(arrives - now);
            now = arrives;
            if let Some(silence) = cushion(queued) {
                queued += silence + 480;
            }
        }
        (dry, queued)
    }

    #[test]
    fn uneven_arrival_leaves_no_gaps_and_a_stall_no_delay() {
        assert_eq!(listen(720, 0..0).0, 0, "15 ms late at most");
        let (dry, queued) = listen(200, 300..330);
        assert!(dry <= 1 && queued < 48 * 80, "{dry} gaps, {} ms behind", queued / 48);
    }

    #[test]
    fn the_speakers_can_be_heard_and_played() {
        // Machines without speakers have nothing to test.
        let (Ok(mut listener), Ok(mut player)) = (Listener::new(), Player::new()) else { return };
        for _ in 0..20 {
            player.play(&[0; 960]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
            assert!(listener.heard().unwrap().iter().all(|piece| piece.len() == 960));
        }
    }
}
