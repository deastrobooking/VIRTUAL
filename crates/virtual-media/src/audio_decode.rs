//! File audio for the Session timeline: decode any container FFmpeg reads to
//! interleaved stereo `f32` at the mix rate, addressed by sample position.
//! Separate from the live audio-analysis input, which never plays anything.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use ffmpeg_next as ffmpeg;
use virtual_core::sequence::ShowSequence;
use virtual_core::sequence_audio::{
    AudioSources, MIX_CHANNELS, SequenceMixer, Voice, limit, pcm16, wav_header,
};

/// Forward jumps shorter than this are decoded through instead of seeking.
const SKIP_SECONDS: i64 = 1;
/// A seek lands this far early so codecs that need a run-in decode cleanly.
const PREROLL_SECONDS: f64 = 0.1;

/// Sequential stereo reader over one file's best audio stream.
pub struct AudioFileDecoder {
    input: ffmpeg::format::context::Input,
    stream_index: usize,
    decoder: ffmpeg::decoder::Audio,
    resampler: Option<ffmpeg::software::resampling::Context>,
    time_base: f64,
    /// Container time of the file's zero, shared with the video decoders so
    /// picture and sound from one file stay in sync.
    origin_seconds: f64,
    rate: u32,
    /// Source sample position of the first sample in `pending`.
    cursor: i64,
    pending: Vec<f32>,
    /// Set after a seek until a decoded frame says where the stream really is.
    anchor: bool,
    draining: bool,
    ended: bool,
}

impl AudioFileDecoder {
    /// Open a file's audio for output at `rate` samples a second.
    pub fn open(path: &Path, rate: u32) -> Result<Self, String> {
        ffmpeg::init().map_err(|error| error.to_string())?;
        let input = ffmpeg::format::input(path).map_err(|error| error.to_string())?;
        let stream = input
            .streams()
            .best(ffmpeg::media::Type::Audio)
            .ok_or("The file has no audio stream")?;
        let stream_index = stream.index();
        let base = stream.time_base();
        if base.numerator() <= 0 || base.denominator() <= 0 {
            return Err("The audio stream has an invalid time base".into());
        }
        let seconds = |stream: &ffmpeg::format::stream::Stream<'_>| {
            let base = stream.time_base();
            crate::probe::timestamp_origin(stream) as f64 * f64::from(base.numerator())
                / f64::from(base.denominator().max(1))
        };
        let origin_seconds = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .map_or_else(|| seconds(&stream), |video| seconds(&video));
        let decoder = ffmpeg::codec::Context::from_parameters(stream.parameters())
            .and_then(|context| context.decoder().audio())
            .map_err(|error| error.to_string())?;
        Ok(Self {
            time_base: f64::from(base.numerator()) / f64::from(base.denominator()),
            input,
            stream_index,
            decoder,
            resampler: None,
            origin_seconds,
            rate: rate.max(1),
            cursor: 0,
            pending: Vec::new(),
            anchor: false,
            draining: false,
            ended: false,
        })
    }

    /// Fill `out` (interleaved stereo) from source sample `position`.
    /// Positions before the start or past the end read as silence.
    pub fn read(&mut self, position: i64, out: &mut [f32]) -> Result<(), String> {
        out.fill(0.0);
        let frames = (out.len() / MIX_CHANNELS) as i64;
        let buffered = (self.pending.len() / MIX_CHANNELS) as i64;
        let reachable = position >= self.cursor
            && position - (self.cursor + buffered) <= SKIP_SECONDS * i64::from(self.rate);
        if !reachable {
            self.seek(position.max(0))?;
        }
        let mut written = 0;
        // Silence before the file's first sample.
        if position < 0 {
            written = (-position).min(frames);
        }
        while written < frames {
            let wanted = position + written;
            // Drop audio that precedes what was asked for.
            if self.cursor < wanted {
                let drop = ((wanted - self.cursor) as usize).min(self.pending.len() / MIX_CHANNELS);
                self.pending.drain(..drop * MIX_CHANNELS);
                self.cursor += drop as i64;
            }
            // A seek that landed late leaves a hole: it stays silent.
            if self.cursor > wanted {
                written += (self.cursor - wanted).min(frames - written);
                continue;
            }
            if self.pending.is_empty() {
                if self.ended {
                    break;
                }
                self.decode_more()?;
                continue;
            }
            let take = ((frames - written) as usize).min(self.pending.len() / MIX_CHANNELS);
            let start = written as usize * MIX_CHANNELS;
            out[start..start + take * MIX_CHANNELS]
                .copy_from_slice(&self.pending[..take * MIX_CHANNELS]);
            self.pending.drain(..take * MIX_CHANNELS);
            self.cursor += take as i64;
            written += take as i64;
        }
        Ok(())
    }

    fn seek(&mut self, position: i64) -> Result<(), String> {
        let seconds = (position as f64 / f64::from(self.rate) - PREROLL_SECONDS).max(0.0)
            + self.origin_seconds;
        let target = (seconds * f64::from(ffmpeg::ffi::AV_TIME_BASE)) as i64;
        self.input
            .seek(target, ..target + 1)
            .map_err(|error| error.to_string())?;
        self.decoder.flush();
        // A fresh resampler drops whatever the old one had buffered.
        self.resampler = None;
        self.pending.clear();
        self.cursor = position;
        self.anchor = true;
        self.draining = false;
        self.ended = false;
        Ok(())
    }

    /// Decode at least one more frame into `pending`, or mark the end.
    fn decode_more(&mut self) -> Result<(), String> {
        let mut decoded = ffmpeg::frame::Audio::empty();
        loop {
            match self.decoder.receive_frame(&mut decoded) {
                Ok(()) => return self.push(&decoded),
                Err(ffmpeg::Error::Eof) => {
                    self.flush_resampler()?;
                    self.ended = true;
                    return Ok(());
                }
                Err(ffmpeg::Error::Other {
                    errno: ffmpeg::error::EAGAIN,
                }) => {}
                Err(error) => return Err(error.to_string()),
            }
            if self.draining {
                self.flush_resampler()?;
                self.ended = true;
                return Ok(());
            }
            let mut packet = ffmpeg::Packet::empty();
            loop {
                match packet.read(&mut self.input) {
                    Ok(()) if packet.stream() == self.stream_index => break,
                    Ok(()) => {}
                    Err(ffmpeg::Error::Eof) => {
                        self.decoder.send_eof().map_err(|error| error.to_string())?;
                        self.draining = true;
                        break;
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
            if !self.draining {
                // A packet the decoder rejects is skipped, not fatal.
                let _ = self.decoder.send_packet(&packet);
            }
        }
    }

    /// Run the resampler over `input` (or flush it with `None`) and append
    /// what it produces to `pending`. Uses `swr_convert` on raw buffers: the
    /// frame-based call rejects streams whose channel layout is unspecified.
    fn convert(
        &mut self,
        input: Option<&ffmpeg::frame::Audio>,
        capacity: usize,
    ) -> Result<(), String> {
        let Some(resampler) = self.resampler.as_mut() else {
            return Ok(());
        };
        let start = self.pending.len();
        self.pending.resize(start + capacity * MIX_CHANNELS, 0.0);
        let mut planes = [self.pending[start..].as_mut_ptr().cast::<u8>()];
        // SAFETY: the output plane holds `capacity` packed stereo f32 frames,
        // which is the format the context was created for. The input planes
        // belong to a live decoded frame holding `samples()` frames in the
        // format the context was created from.
        let produced = unsafe {
            let (data, count) = match input {
                Some(frame) => (
                    (*frame.as_ptr()).extended_data as *const *const u8,
                    frame.samples() as i32,
                ),
                None => (std::ptr::null(), 0),
            };
            ffmpeg::ffi::swr_convert(
                resampler.as_mut_ptr(),
                planes.as_mut_ptr(),
                capacity as i32,
                data,
                count,
            )
        };
        if produced < 0 {
            self.pending.truncate(start);
            return Err(ffmpeg::Error::from(produced).to_string());
        }
        self.pending
            .truncate(start + produced as usize * MIX_CHANNELS);
        Ok(())
    }

    fn push(&mut self, decoded: &ffmpeg::frame::Audio) -> Result<(), String> {
        if decoded.samples() == 0 {
            return Ok(());
        }
        if std::mem::take(&mut self.anchor) {
            // After a seek the first frame's timestamp says where we are.
            if let Some(pts) = decoded.timestamp().or(decoded.pts()) {
                let seconds = pts as f64 * self.time_base - self.origin_seconds;
                self.cursor = (seconds * f64::from(self.rate)).round() as i64;
            }
        }
        let source_rate = decoded.rate().max(1);
        if self.resampler.is_none() {
            // Streams such as plain WAV carry a channel count but no layout.
            let layout = decoded.channel_layout();
            let layout = if layout.0.order == ffmpeg::ffi::AVChannelOrder::AV_CHANNEL_ORDER_NATIVE {
                layout
            } else {
                ffmpeg::ChannelLayout::default(i32::from(decoded.channels().max(1)))
            };
            self.resampler = Some(
                ffmpeg::software::resampling::Context::get(
                    decoded.format(),
                    layout,
                    source_rate,
                    ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
                    ffmpeg::ChannelLayout::STEREO,
                    self.rate,
                )
                .map_err(|error| error.to_string())?,
            );
        }
        // Room for everything this frame can produce, so nothing is held back
        // beyond the resampler's own filter delay.
        let capacity =
            decoded.samples() * self.rate as usize / source_rate as usize + self.buffered() + 64;
        self.convert(Some(decoded), capacity)
    }

    fn buffered(&self) -> usize {
        self.resampler
            .as_ref()
            .and_then(|resampler| resampler.delay())
            .map_or(0, |delay| delay.output.max(0) as usize)
    }

    fn flush_resampler(&mut self) -> Result<(), String> {
        let buffered = self.buffered();
        if buffered == 0 {
            return Ok(());
        }
        self.convert(None, buffered + 64)
    }
}

/// Describe a file that has audio but no picture, in the shape the media
/// pool uses for everything: no extent, no frame rate, `has_audio` set.
fn probe_audio_only(path: &Path) -> Result<crate::MovieMetadata, String> {
    ffmpeg::init().map_err(|error| error.to_string())?;
    let input = ffmpeg::format::input(path).map_err(|error| error.to_string())?;
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Audio)
        .ok_or("The file has no video or audio stream")?;
    let base = stream.time_base();
    let duration = if stream.duration() > 0 && base.numerator() > 0 && base.denominator() > 0 {
        virtual_core::MediaTime::from_time_base(
            stream.duration(),
            base.numerator(),
            base.denominator(),
        )
        .ok()
    } else if input.duration() > 0 {
        virtual_core::MediaTime::new(input.duration(), i64::from(ffmpeg::ffi::AV_TIME_BASE)).ok()
    } else {
        None
    };
    Ok(crate::MovieMetadata {
        path: path.to_path_buf(),
        display_name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        container: input.format().name().to_owned(),
        stream_index: stream.index(),
        codec: format!("{:?}", stream.parameters().id()).to_lowercase(),
        codec_tag: [0; 4],
        visible_extent: [0, 0],
        frame_rate: None,
        duration,
        frame_count: None,
        has_audio: true,
        alpha: crate::AlphaMode::Absent,
        decode_path: crate::DecodePath::FfmpegVideo,
        health: crate::MediaHealth::Usable,
        health_reason: "Audio only: usable on audio tracks.".to_owned(),
        keyframes: crate::KeyframeIndex::default(),
    })
}

/// Probe a file for the media pool: a movie or still, or failing that a file
/// with only audio.
pub fn probe_media(path: &Path) -> Result<crate::MovieMetadata, String> {
    match crate::probe_movie(path) {
        Ok(movie) => Ok(movie),
        Err(crate::ProbeError::NoVideoStream) => probe_audio_only(path),
        Err(error) => Err(error.to_string()),
    }
}

/// Whether pool media has sound but no picture.
pub fn is_audio_only(movie: &crate::MovieMetadata) -> bool {
    movie.has_audio && movie.visible_extent == [0, 0]
}

/// Opens each voice's file on demand and keeps a bounded set of decoders.
/// One decoder per clip, so two cuts of one file never fight over a cursor.
pub struct FileAudioSources {
    rate: u32,
    paths: HashMap<u64, PathBuf>,
    open: HashMap<u64, AudioFileDecoder>,
    /// Clips whose file could not be opened or read; they stay silent.
    failed: HashSet<u64>,
    pub last_error: Option<String>,
}

impl FileAudioSources {
    /// `paths` maps pool asset ids to files.
    pub fn new(rate: u32, paths: impl IntoIterator<Item = (u64, PathBuf)>) -> Self {
        Self {
            rate,
            paths: paths.into_iter().collect(),
            open: HashMap::new(),
            failed: HashSet::new(),
            last_error: None,
        }
    }

    /// Close decoders for clips that are not in `keep` (clip ids).
    pub fn retain(&mut self, keep: &[u64]) {
        self.open.retain(|clip, _| keep.contains(clip));
    }

    pub fn open_count(&self) -> usize {
        self.open.len()
    }
}

impl AudioSources for FileAudioSources {
    fn read(&mut self, voice: &Voice, position: i64, out: &mut [f32]) {
        out.fill(0.0);
        if self.failed.contains(&voice.clip) {
            return;
        }
        if !self.open.contains_key(&voice.clip) {
            let opened = self
                .paths
                .get(&voice.asset)
                .filter(|path| !path.as_os_str().is_empty())
                .ok_or_else(|| "media is offline".to_owned())
                .and_then(|path| AudioFileDecoder::open(path, self.rate));
            match opened {
                Ok(decoder) => {
                    self.open.insert(voice.clip, decoder);
                }
                Err(error) => {
                    self.failed.insert(voice.clip);
                    self.last_error = Some(error);
                    return;
                }
            }
        }
        let decoder = self.open.get_mut(&voice.clip).expect("opened above");
        if let Err(error) = decoder.read(position, out) {
            out.fill(0.0);
            self.open.remove(&voice.clip);
            self.failed.insert(voice.clip);
            self.last_error = Some(error);
        }
    }
}

/// Peak level (0–255) of each `1 / per_second` slice of a file's audio, for
/// drawing waveforms. Stops at `max_seconds`.
pub fn audio_peaks(path: &Path, per_second: u32, max_seconds: u32) -> Result<Vec<u8>, String> {
    // A low rate is plenty for peaks and keeps this fast.
    const RATE: u32 = 8000;
    let mut decoder = AudioFileDecoder::open(path, RATE)?;
    let bucket = (RATE / per_second.max(1)).max(1) as usize;
    let mut peaks = Vec::new();
    let mut block = vec![0.0_f32; bucket * MIX_CHANNELS * 64];
    let mut position = 0_i64;
    let limit = i64::from(max_seconds) * i64::from(RATE);
    while position < limit {
        decoder.read(position, &mut block)?;
        for slice in block.chunks_exact(bucket * MIX_CHANNELS) {
            let peak = slice
                .iter()
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
            peaks.push((peak.min(1.0) * 255.0).round() as u8);
        }
        position += (block.len() / MIX_CHANNELS) as i64;
        if decoder.ended && decoder.pending.is_empty() {
            break;
        }
    }
    // Trailing silence past the end of the file is not part of it.
    while peaks.last() == Some(&0) {
        peaks.pop();
    }
    Ok(peaks)
}

/// Render a sequence's audio to a 16-bit stereo WAV: the mix the timeline
/// plays, cut for cut, with gains and fades applied. Written beside the
/// target and renamed, so a failed export never truncates an existing file.
/// Returns the number of sample frames written and whether the mix clipped.
pub fn export_sequence_wav(
    path: &Path,
    sequence: &ShowSequence,
    sources: &[(u64, PathBuf)],
    sample_rate: u32,
) -> Result<(u64, bool), String> {
    use std::io::Write;
    sequence.validate().map_err(str::to_owned)?;
    let mut mixer = SequenceMixer::new(sequence, sample_rate, 0);
    let total = virtual_core::sequence_audio::frame_to_sample(
        sequence.rate(),
        sequence.duration(),
        sample_rate,
    );
    let frames = u32::try_from(total)
        .ok()
        .filter(|frames| u64::from(*frames) * 4 + 44 <= u64::from(u32::MAX))
        .ok_or("The sequence is too long for a WAV file")?;
    if frames == 0 {
        return Err("The sequence is empty".into());
    }
    let mut files = FileAudioSources::new(sample_rate, sources.iter().cloned());
    let temporary = path.with_extension(format!("wav-{}.tmp", std::process::id()));
    let result = (|| {
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|error| error.to_string())?;
        let mut writer = std::io::BufWriter::new(file);
        writer
            .write_all(&wav_header(sample_rate, MIX_CHANNELS as u16, frames))
            .map_err(|error| error.to_string())?;
        let mut block = vec![0.0_f32; 4096 * MIX_CHANNELS];
        let mut bytes = Vec::with_capacity(block.len() * 2);
        let mut clipped = false;
        let mut remaining = frames as usize;
        while remaining > 0 {
            let count = remaining.min(4096);
            let block = &mut block[..count * MIX_CHANNELS];
            let keep: Vec<u64> = mixer
                .upcoming(count as i64)
                .map(|voice| voice.clip)
                .collect();
            files.retain(&keep);
            mixer.render(block, &mut files);
            clipped |= limit(block).clipped;
            bytes.clear();
            bytes.extend(block.iter().flat_map(|sample| pcm16(*sample).to_le_bytes()));
            writer
                .write_all(&bytes)
                .map_err(|error| error.to_string())?;
            remaining -= count;
        }
        // An unreadable source would otherwise be exported as silence.
        if let Some(error) = files.last_error.take() {
            return Err(format!("A source could not be read: {error}"));
        }
        let file = writer.into_inner().map_err(|error| error.to_string())?;
        file.sync_all().map_err(|error| error.to_string())?;
        std::fs::rename(&temporary, path).map_err(|error| error.to_string())?;
        Ok((u64::from(frames), clipped))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use virtual_core::sequence::{AUDIO_TRACK_BASE, SequenceClip};

    /// A file whose left channel is a sawtooth that climbs from 0 to 1 once a
    /// second, so a decoded sample tells the time it came from.
    fn ramp(dir: &Path, name: &str, rate: u32, seconds: u32, codec: &[&str]) -> PathBuf {
        let path = dir.join(name);
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!(
                "aevalsrc=exprs=mod(t\\,1)|0.25:sample_rate={rate}:duration={seconds}"
            ))
            .args(codec)
            .arg(&path)
            .status()
            .expect("FFmpeg CLI is a build prerequisite");
        assert!(status.success());
        path
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("virtual-audio-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Seconds within the ramp's cycle that a source sample should read.
    fn expected(position: i64, rate: u32) -> f32 {
        (position.rem_euclid(i64::from(rate))) as f32 / rate as f32
    }

    #[test]
    fn lossless_audio_reads_the_exact_sample_forward_after_seeks_and_past_the_end() {
        let dir = scratch("exact");
        let file = ramp(&dir, "ramp.wav", 48_000, 4, &["-c:a", "pcm_f32le"]);
        let mut decoder = AudioFileDecoder::open(&file, 48_000).unwrap();
        let mut block = vec![0.0; 512 * 2];
        // Forward, a backward seek, a far seek, a short skip and a re-read.
        for position in [0, 512, 100_000, 24_000, 150_000, 150_600, 150_600, 3] {
            decoder.read(position, &mut block).unwrap();
            for (index, frame) in block.chunks_exact(2).enumerate() {
                let want = expected(position + index as i64, 48_000);
                assert!(
                    (frame[0] - want).abs() < 1e-4,
                    "sample {} read {} not {want}",
                    position + index as i64,
                    frame[0]
                );
                assert!((frame[1] - 0.25).abs() < 1e-4);
            }
        }
        // Before the start and past the end are silence, not an error.
        decoder.read(-256, &mut block).unwrap();
        assert!(block[..512].iter().all(|sample| *sample == 0.0));
        assert!(
            (block[512] - 0.0).abs() < 1e-4 && (block[1022] - expected(255, 48_000)).abs() < 1e-4
        );
        decoder.read(4 * 48_000 - 256, &mut block).unwrap();
        assert!((block[0] - expected(-256, 48_000)).abs() < 1e-4);
        assert!(block[512..].iter().all(|sample| *sample == 0.0));
        // A file without audio, and a missing file, are errors.
        assert!(AudioFileDecoder::open(&dir.join("missing.wav"), 48_000).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resampled_and_compressed_audio_stays_within_a_millisecond() {
        let dir = scratch("lossy");
        // 44.1 kHz source into a 48 kHz mix, and AAC in an MP4.
        let wav = ramp(&dir, "ramp44.wav", 44_100, 3, &["-c:a", "pcm_s16le"]);
        let aac = ramp(
            &dir,
            "ramp.mp4",
            48_000,
            3,
            &["-c:a", "aac", "-b:a", "256k"],
        );
        for file in [&wav, &aac] {
            let mut decoder = AudioFileDecoder::open(file, 48_000).unwrap();
            let mut block = vec![0.0; 256 * 2];
            // Positions away from the ramp's once-a-second drop, where a
            // lossy codec rings.
            for position in [12_000, 100_000, 30_000, 31_000] {
                decoder.read(position, &mut block).unwrap();
                // Mid-ramp samples: the value is the time within the second.
                // One millisecond is 0.001 of the ramp.
                for (index, frame) in block.chunks_exact(2).enumerate().step_by(32) {
                    let want = expected(position + index as i64, 48_000);
                    assert!(
                        (frame[0] - want).abs() < 0.004,
                        "{}: sample {} read {} not {want}",
                        file.display(),
                        position + index as i64,
                        frame[0]
                    );
                }
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    fn audio(id: u64, asset: u64, start: u64, duration: u64, source_in: u64) -> SequenceClip {
        SequenceClip {
            id,
            track: AUDIO_TRACK_BASE,
            asset,
            legacy_slot: None,
            name: "take".into(),
            start,
            duration,
            source_in,
            link: 0,
            legacy_linked_audio: false,
            enabled: true,
            speed: 100,
            gain_cb: 0,
            fade_in: 0,
            fade_out: 0,
        }
    }

    #[test]
    fn exported_wav_is_the_edit_cut_for_cut() {
        let dir = scratch("export");
        let file = ramp(&dir, "ramp.wav", 48_000, 4, &["-c:a", "pcm_f32le"]);
        // Half a second from 1.5 s, cut straight to half a second from 0.25 s,
        // then a gap, then the same file at half gain on a second track.
        let mut sequence = ShowSequence {
            clips: vec![
                audio(1, 1, 0, 15, 45),
                audio(2, 1, 15, 15, 7),
                SequenceClip {
                    track: AUDIO_TRACK_BASE + 1,
                    gain_cb: -60,
                    ..audio(3, 1, 45, 15, 0)
                },
            ],
            ..Default::default()
        };
        let sources = [(1, file.clone())];
        let out = dir.join("mix.wav");
        let (frames, clipped) = export_sequence_wav(&out, &sequence, &sources, 48_000).unwrap();
        assert_eq!((frames, clipped), (96_000, false));
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(bytes.len(), 44 + 96_000 * 4);
        let left = |frame: usize| {
            f32::from(i16::from_le_bytes([
                bytes[44 + frame * 4],
                bytes[45 + frame * 4],
            ])) / f32::from(i16::MAX)
        };
        let near = |frame: usize, want: f32| {
            assert!(
                (left(frame) - want).abs() < 2.0 / 32_767.0,
                "frame {frame} is {} not {want}",
                left(frame)
            );
        };
        // First clip: source from 1.5 s, so the ramp reads 0.5 at its start.
        near(0, 0.5);
        near(23_999, expected(72_000 + 23_999, 48_000));
        // The cut: the very next sample is source frame 7 (11,200 samples).
        near(24_000, expected(11_200, 48_000));
        near(47_999, expected(11_200 + 23_999, 48_000));
        // The gap is silent to the sample on both sides.
        near(48_000, 0.0);
        near(71_999, 0.0);
        // Third clip at −6 dB: half the ramp.
        near(72_000 + 12_000, 0.25 * 10.0_f32.powf(-0.3));
        // Clipping is reported, and the file is limited rather than wrapped.
        sequence.clips[0].gain_cb = 240;
        let (_, clipped) = export_sequence_wav(&out, &sequence, &sources, 48_000).unwrap();
        assert!(clipped);
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(i16::from_le_bytes([bytes[44], bytes[45]]), i16::MAX);
        // A source that cannot be read fails the export and leaves the old file.
        let before = std::fs::read(&out).unwrap();
        let missing = [(1, dir.join("gone.wav"))];
        assert!(export_sequence_wav(&out, &sequence, &missing, 48_000).is_err());
        assert_eq!(std::fs::read(&out).unwrap(), before);
        assert!(
            std::fs::read_dir(&dir).unwrap().count() == 2,
            "no temp file left"
        );
        // An audio-only file probes as pool media with sound and no picture.
        let probed = probe_media(&file).unwrap();
        assert!(is_audio_only(&probed) && probed.has_audio);
        assert!((probed.duration.unwrap().as_seconds() - 4.0).abs() < 0.01);
        assert!(probe_media(&dir.join("gone.wav")).is_err());
        // Waveform peaks: ten a second, rising with the ramp and dropping
        // back as each second starts.
        let peaks = audio_peaks(&file, 10, 3600).unwrap();
        assert_eq!(peaks.len(), 40);
        // The quiet slices sit at the right channel's constant 0.25.
        assert!(
            peaks[0] < 90 && peaks[9] > 220 && peaks[11] < 90 && peaks[19] > 220,
            "{peaks:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn file_sources_keep_one_decoder_per_clip_and_silence_what_they_cannot_read() {
        let dir = scratch("sources");
        let file = ramp(&dir, "ramp.wav", 48_000, 2, &["-c:a", "pcm_f32le"]);
        let mut sources = FileAudioSources::new(
            48_000,
            [(1, file), (2, dir.join("gone.wav")), (3, PathBuf::new())],
        );
        let voice = |clip, asset| Voice {
            clip,
            asset,
            start: 0,
            end: 48_000,
            source: 0,
            gain: 1.0,
            fade_in: 0,
            fade_out: 0,
        };
        let mut block = vec![1.0; 64];
        sources.read(&voice(10, 1), 24_000, &mut block);
        assert!((block[0] - 0.5).abs() < 1e-4);
        sources.read(&voice(11, 1), 12_000, &mut block);
        assert!((block[0] - 0.25).abs() < 1e-4);
        assert_eq!(sources.open_count(), 2);
        // Missing and offline media are silent and reported once.
        for asset in [2, 3, 9] {
            block.fill(1.0);
            sources.read(&voice(20 + asset, asset), 0, &mut block);
            assert!(block.iter().all(|sample| *sample == 0.0));
            assert!(sources.last_error.take().is_some());
        }
        sources.read(&voice(22, 2), 0, &mut block);
        assert!(
            sources.last_error.is_none(),
            "a failed clip is not retried every block"
        );
        sources.retain(&[11]);
        assert_eq!(sources.open_count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
