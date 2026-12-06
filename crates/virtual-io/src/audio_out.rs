//! Audio output for Session timeline playback. Separate from the analysis
//! input in `audio.rs`: this is the only place VIRTUAL plays sound.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

/// Called on the device thread to fill interleaved stereo `f32`. It must not
/// block for long: no file access, no waiting.
pub type AudioFill = Box<dyn FnMut(&mut [f32]) + Send>;

/// An open output stream on the system's default device. Dropping it stops
/// the stream. Not `Send`: keep it on the thread that opened it.
pub struct AudioOutput {
    _stream: cpal::Stream,
    pub device: String,
    pub sample_rate: u32,
    pub channels: u16,
    failed: Arc<AtomicBool>,
}

impl AudioOutput {
    /// Whether the device reported an error (unplugged, reconfigured). The
    /// stream produces nothing reliable after that; drop it and reopen.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

/// Spread a stereo block over a device's channels: mono gets the average,
/// stereo and wider get left and right on the first two with the rest silent.
pub fn spread<T>(stereo: &[f32], channels: usize, out: &mut [T])
where
    T: SizedSample + FromSample<f32>,
{
    for (frame, pair) in out.chunks_mut(channels.max(1)).zip(stereo.chunks_exact(2)) {
        match frame {
            [only] => *only = T::from_sample((pair[0] + pair[1]) * 0.5),
            [left, right, rest @ ..] => {
                *left = T::from_sample(pair[0]);
                *right = T::from_sample(pair[1]);
                rest.fill(T::from_sample(0.0));
            }
            [] => {}
        }
    }
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut fill: AudioFill,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels.max(1));
    let mut stereo = vec![0.0_f32; 8192];
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                let frames = data.len() / channels;
                if stereo.len() < frames * 2 {
                    stereo.resize(frames * 2, 0.0);
                }
                let block = &mut stereo[..frames * 2];
                fill(block);
                spread(block, channels, data);
            },
            move |error| {
                failed.store(true, Ordering::Relaxed);
                log::error!("audio output: {error}");
            },
            None,
        )
        .map_err(|error| error.to_string())
}

/// Open the default output device at its own sample rate and start it.
pub fn open_default_output(fill: impl FnOnce(u32) -> AudioFill) -> Result<AudioOutput, String> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("No audio output device is available")?;
    let supported = device
        .default_output_config()
        .map_err(|error| error.to_string())?;
    let config: cpal::StreamConfig = supported.clone().into();
    let failed = Arc::new(AtomicBool::new(false));
    let fill = fill(config.sample_rate.0);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, &config, fill, Arc::clone(&failed)),
        SampleFormat::I16 => build::<i16>(&device, &config, fill, Arc::clone(&failed)),
        SampleFormat::U16 => build::<u16>(&device, &config, fill, Arc::clone(&failed)),
        SampleFormat::I32 => build::<i32>(&device, &config, fill, Arc::clone(&failed)),
        other => Err(format!("Unsupported output sample format {other:?}")),
    }?;
    stream.play().map_err(|error| error.to_string())?;
    Ok(AudioOutput {
        _stream: stream,
        device: device.name().unwrap_or_else(|_| "Default output".into()),
        sample_rate: config.sample_rate.0,
        channels: config.channels,
        failed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a real output device, so it is run by hand: it plays a quarter
    /// second of silence and checks the device actually pulls audio.
    #[test]
    #[ignore = "opens the machine's default audio output"]
    fn default_output_device_pulls_audio() {
        use std::sync::atomic::AtomicU64;
        let pulled = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&pulled);
        let output = open_default_output(|_| {
            Box::new(move |out: &mut [f32]| {
                out.fill(0.0);
                counter.fetch_add(out.len() as u64 / 2, Ordering::Relaxed);
            })
        })
        .expect("default output device");
        std::thread::sleep(std::time::Duration::from_millis(250));
        let frames = pulled.load(Ordering::Relaxed);
        println!(
            "{} · {} Hz · {} ch pulled {frames} frames in 250 ms",
            output.device, output.sample_rate, output.channels
        );
        assert!(!output.failed());
        // Roughly a quarter second of audio, give or take device buffering.
        assert!(frames > u64::from(output.sample_rate) / 10);
        assert!(frames < u64::from(output.sample_rate));
    }

    #[test]
    fn stereo_spreads_to_mono_stereo_and_wider_devices() {
        let stereo = [0.5, -0.25, 1.0, 1.0];
        let mut mono = [9.0_f32; 2];
        spread(&stereo, 1, &mut mono);
        assert_eq!(mono, [0.125, 1.0]);
        let mut two = [9.0_f32; 4];
        spread(&stereo, 2, &mut two);
        assert_eq!(two, stereo);
        // Surround devices get silence on every channel past the first two.
        let mut six = [9.0_f32; 12];
        spread(&stereo, 6, &mut six);
        assert_eq!(&six[..6], &[0.5, -0.25, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(&six[6..8], &[1.0, 1.0]);
        // Integer devices are scaled, not truncated.
        let mut ints = [0_i16; 4];
        spread(&stereo, 2, &mut ints);
        assert_eq!(ints[0], 16_384);
        assert_eq!(ints[2], i16::MAX);
    }
}
