#[cfg(windows)]
use anyhow::Result;
#[cfg(windows)]
use rustsec_protocol::audio::{AUDIO_CHANNELS, AUDIO_FRAME_SAMPLES_PER_CH, AUDIO_SAMPLE_RATE};

#[cfg(windows)]
fn stereo_48k_pcm16_format() -> windows::Win32::Media::Audio::WAVEFORMATEX {
    use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVE_FORMAT_PCM};
    let channels = AUDIO_CHANNELS;
    let bits_per_sample = 16u16;
    let block_align = channels * (bits_per_sample / 8);
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: channels,
        nSamplesPerSec: AUDIO_SAMPLE_RATE,
        nAvgBytesPerSec: AUDIO_SAMPLE_RATE * (block_align as u32),
        nBlockAlign: block_align,
        wBitsPerSample: bits_per_sample,
        cbSize: 0,
    }
}

/// Captures Windows desktop/game system audio directly via WASAPI Loopback
/// (automatically resampled to 48 kHz 16-bit Stereo PCM by Windows Audio Engine).
#[cfg(windows)]
pub struct WasapiLoopbackCapturer {
    client: windows::Win32::Media::Audio::IAudioClient,
    capture: windows::Win32::Media::Audio::IAudioCaptureClient,
    accum: Vec<i16>,
}

#[cfg(windows)]
impl WasapiLoopbackCapturer {
    pub fn new() -> Result<Self> {
        use windows::Win32::Media::Audio::{
            eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
            MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        };
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
        };

        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

            let fmt = stereo_48k_pcm16_format();
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // 100 ms shared capture buffer so Windows 15.6ms timer jitter never overflows loopback audio
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &fmt, None)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;

            Ok(Self {
                client,
                capture,
                accum: Vec::with_capacity(AUDIO_FRAME_SAMPLES_PER_CH * 4),
            })
        }
    }

    /// Drains all available captured audio and yields complete 10ms stereo PCM16 frames (480 stereo samples each).
    pub fn poll_10ms_frames(&mut self) -> Vec<Vec<i16>> {
        use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT;

        let mut out = Vec::new();
        let target_samples = AUDIO_FRAME_SAMPLES_PER_CH * (AUDIO_CHANNELS as usize);

        unsafe {
            while let Ok(pkt_frames) = self.capture.GetNextPacketSize() {
                if pkt_frames == 0 {
                    break;
                }
                let mut data_ptr = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                if self
                    .capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }

                let sample_count = (num_frames as usize) * (AUDIO_CHANNELS as usize);
                if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
                    self.accum.resize(self.accum.len() + sample_count, 0);
                } else {
                    let slice = std::slice::from_raw_parts(data_ptr as *const i16, sample_count);
                    self.accum.extend_from_slice(slice);
                }

                let _ = self.capture.ReleaseBuffer(num_frames);

                while self.accum.len() >= target_samples {
                    let frame: Vec<i16> = self.accum.drain(..target_samples).collect();
                    out.push(frame);
                }
            }
        }

        out
    }
}

#[cfg(windows)]
impl Drop for WasapiLoopbackCapturer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Low-latency Windows WASAPI Audio Player (48 kHz 16-bit Stereo PCM) with anti-drift cap.
#[cfg(windows)]
pub struct WasapiAudioPlayer {
    client: windows::Win32::Media::Audio::IAudioClient,
    render: windows::Win32::Media::Audio::IAudioRenderClient,
    buffer_frames: u32,
}

#[cfg(windows)]
impl WasapiAudioPlayer {
    pub fn new() -> Result<Self> {
        use windows::Win32::Media::Audio::{
            eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
            MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        };
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
        };

        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

            let fmt = stereo_48k_pcm16_format();
            let flags =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // Tight 40 ms playback ring buffer for minimal audio-video latency
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 400_000, 0, &fmt, None)?;
            let buffer_frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;

            Ok(Self {
                client,
                render,
                buffer_frames,
            })
        }
    }

    /// Plays one decoded 10ms stereo PCM16 frame immediately. Drops frame if playback buffer is overloaded (>35ms)
    /// so game audio never falls behind live video!
    pub fn push_pcm16(&self, pcm: &[i16]) {
        let frames = (pcm.len() / (AUDIO_CHANNELS as usize)) as u32;
        if frames == 0 {
            return;
        }
        unsafe {
            let Ok(padding) = self.client.GetCurrentPadding() else {
                return;
            };
            // Drop excess if queued audio already exceeds ~35 ms (1680 frames at 48 kHz)
            if padding > 1680 || padding + frames > self.buffer_frames {
                return;
            }
            if let Ok(dst_ptr) = self.render.GetBuffer(frames) {
                if !dst_ptr.is_null() {
                    std::ptr::copy_nonoverlapping(
                        pcm.as_ptr() as *const u8,
                        dst_ptr,
                        pcm.len() * 2,
                    );
                }
                let _ = self.render.ReleaseBuffer(frames, 0);
            }
        }
    }
}

#[cfg(windows)]
impl Drop for WasapiAudioPlayer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
