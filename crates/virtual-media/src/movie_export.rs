//! Movie files for offline sequence export: RGBA frames in, an encoded video
//! stream and 16-bit PCM audio out. Written beside the target and renamed on
//! success, so a failed or cancelled export never leaves a broken movie
//! under the name that was asked for.

use std::path::{Path, PathBuf};

use ffmpeg_next as ffmpeg;
use virtual_core::sequence::SequenceRate;

/// Encodings an export can use. Which exist depends on the FFmpeg build this
/// app runs against; ask [`MoviePreset::available`] before offering one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoviePreset {
    /// FFV1 in Matroska: mathematically lossless RGB. Large files; for
    /// masters and for checking a render exactly.
    Lossless,
    /// H.264 in QuickTime: small files that play almost anywhere.
    H264,
    /// ProRes 422 HQ in QuickTime: an editing and delivery intermediate.
    ProRes,
}

struct Encoding {
    codec: ffmpeg::Codec,
    pixel: ffmpeg::format::Pixel,
    options: &'static [(&'static str, &'static str)],
    /// Megabits a second for 1920×1080 at 30 fps, for encoders that need one.
    megabits: Option<f64>,
    /// Convert with BT.709 limited range and tag the stream that way.
    rec709: bool,
}

impl MoviePreset {
    pub const ALL: [Self; 3] = [Self::H264, Self::ProRes, Self::Lossless];

    pub fn label(self) -> &'static str {
        match self {
            Self::Lossless => "Lossless master (FFV1, MKV)",
            Self::H264 => "H.264 (MOV)",
            Self::ProRes => "ProRes 422 HQ (MOV)",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Lossless => "mkv",
            Self::H264 | Self::ProRes => "mov",
        }
    }

    fn muxer(self) -> &'static str {
        match self {
            Self::Lossless => "matroska",
            Self::H264 | Self::ProRes => "mov",
        }
    }

    fn encoding(self) -> Result<Encoding, String> {
        use ffmpeg::format::Pixel;
        ffmpeg::init().map_err(|error| error.to_string())?;
        let named = ffmpeg::encoder::find_by_name;
        match self {
            Self::Lossless => named("ffv1")
                .map(|codec| Encoding {
                    codec,
                    pixel: Pixel::BGRZ,
                    options: &[("level", "3"), ("g", "1")],
                    megabits: None,
                    rec709: false,
                })
                .ok_or("This FFmpeg build has no FFV1 encoder"),
            Self::H264 => named("libx264")
                .map(|codec| Encoding {
                    codec,
                    pixel: Pixel::YUV420P,
                    options: &[("preset", "medium"), ("crf", "18")],
                    megabits: None,
                    rec709: true,
                })
                .or_else(|| {
                    named("h264_videotoolbox").map(|codec| Encoding {
                        codec,
                        pixel: Pixel::YUV420P,
                        options: &[],
                        megabits: Some(16.0),
                        rec709: true,
                    })
                })
                .ok_or("This FFmpeg build has no H.264 encoder (libx264 or VideoToolbox)"),
            Self::ProRes => named("prores_ks")
                .map(|codec| Encoding {
                    codec,
                    pixel: Pixel::YUV422P10LE,
                    options: &[("profile", "3"), ("vendor", "apl0")],
                    megabits: None,
                    rec709: true,
                })
                .ok_or("This FFmpeg build has no ProRes encoder"),
        }
        .map_err(str::to_owned)
    }

    /// Whether this machine's FFmpeg can write the preset, and why not.
    pub fn available(self) -> Result<(), String> {
        self.encoding().map(|_| ())
    }
}

/// An open movie being written.
pub struct MovieWriter {
    output: ffmpeg::format::context::Output,
    encoder: ffmpeg::encoder::video::Encoder,
    scaler: ffmpeg::software::scaling::Context,
    source: ffmpeg::frame::Video,
    converted: ffmpeg::frame::Video,
    video_stream: usize,
    video_base: ffmpeg::Rational,
    encoder_base: ffmpeg::Rational,
    audio: Option<(usize, ffmpeg::Rational, u32)>,
    extent: [u32; 2],
    frames: u64,
    samples: u64,
    temporary: PathBuf,
    target: PathBuf,
    finished: bool,
}

impl MovieWriter {
    /// Start a movie of `extent` pixels at the sequence's exact rate, with a
    /// stereo PCM track at `audio_rate` when given.
    pub fn create(
        path: &Path,
        preset: MoviePreset,
        extent: [u32; 2],
        rate: SequenceRate,
        audio_rate: Option<u32>,
    ) -> Result<Self, String> {
        use ffmpeg::format::Pixel;
        let encoding = preset.encoding()?;
        let [width, height] = extent;
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return Err(format!("{width}×{height} is not a size a movie can have"));
        }
        if encoding.pixel != Pixel::BGRZ && (width % 2 != 0 || height % 2 != 0) {
            return Err(format!(
                "{} needs an even width and height; {width}×{height} is not",
                preset.label()
            ));
        }
        let temporary = path.with_extension(format!(
            "{}-{}.partial",
            preset.extension(),
            std::process::id()
        ));
        let mut output = ffmpeg::format::output_as(&temporary, preset.muxer())
            .map_err(|error| format!("create {}: {error}", temporary.display()))?;
        // No random ids, dates or library version strings: the same frames
        // always produce the same file.
        // SAFETY: `output` owns a live AVFormatContext that is not yet written.
        unsafe {
            (*output.as_mut_ptr()).flags |= ffmpeg::ffi::AVFMT_FLAG_BITEXACT;
        }
        let result = Self::open(
            output_parts(&mut output),
            preset,
            encoding,
            extent,
            rate,
            audio_rate,
        );
        match result {
            Ok((encoder, scaler, video_stream, encoder_base, audio)) => {
                if let Err(error) = output.write_header() {
                    drop(output);
                    let _ = std::fs::remove_file(&temporary);
                    return Err(format!("write movie header: {error}"));
                }
                let video_base = output
                    .stream(video_stream)
                    .expect("video stream")
                    .time_base();
                let audio = audio.map(|(index, rate)| {
                    (
                        index,
                        output.stream(index).expect("audio stream").time_base(),
                        rate,
                    )
                });
                Ok(Self {
                    source: ffmpeg::frame::Video::new(Pixel::RGBA, width, height),
                    converted: ffmpeg::frame::Video::empty(),
                    output,
                    encoder,
                    scaler,
                    video_stream,
                    video_base,
                    encoder_base,
                    audio,
                    extent,
                    frames: 0,
                    samples: 0,
                    temporary,
                    target: path.to_path_buf(),
                    finished: false,
                })
            }
            Err(error) => {
                drop(output);
                let _ = std::fs::remove_file(&temporary);
                Err(error)
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn open(
        output: &mut ffmpeg::format::context::Output,
        _preset: MoviePreset,
        encoding: Encoding,
        [width, height]: [u32; 2],
        rate: SequenceRate,
        audio_rate: Option<u32>,
    ) -> Result<
        (
            ffmpeg::encoder::video::Encoder,
            ffmpeg::software::scaling::Context,
            usize,
            ffmpeg::Rational,
            Option<(usize, u32)>,
        ),
        String,
    > {
        use ffmpeg::format::Pixel;
        let global_header = output
            .format()
            .flags()
            .contains(ffmpeg::format::flag::Flags::GLOBAL_HEADER);
        // One tick is one frame at the sequence's exact rate.
        let base = ffmpeg::Rational::new(rate.denominator as i32, rate.numerator as i32);
        let mut video = ffmpeg::codec::context::Context::new_with_codec(encoding.codec)
            .encoder()
            .video()
            .map_err(|error| error.to_string())?;
        video.set_width(width);
        video.set_height(height);
        video.set_format(encoding.pixel);
        video.set_time_base(base);
        video.set_frame_rate(Some(ffmpeg::Rational::new(
            rate.numerator as i32,
            rate.denominator as i32,
        )));
        if let Some(megabits) = encoding.megabits {
            let scale =
                f64::from(width) * f64::from(height) / (1920.0 * 1080.0) * rate.fps() / 30.0;
            video.set_bit_rate((megabits * 1_000_000.0 * scale.max(0.05)) as usize);
        }
        let mut flags = ffmpeg::codec::flag::Flags::BITEXACT;
        if global_header {
            flags |= ffmpeg::codec::flag::Flags::GLOBAL_HEADER;
        }
        video.set_flags(flags);
        if encoding.rec709 {
            // SAFETY: `video` owns a live, not yet opened AVCodecContext.
            unsafe {
                let context = &mut *video.as_mut_ptr();
                context.colorspace = ffmpeg::ffi::AVColorSpace::AVCOL_SPC_BT709;
                context.color_primaries = ffmpeg::ffi::AVColorPrimaries::AVCOL_PRI_BT709;
                context.color_trc = ffmpeg::ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
                context.color_range = ffmpeg::ffi::AVColorRange::AVCOL_RANGE_MPEG;
            }
        }
        let mut options = ffmpeg::Dictionary::new();
        for (key, value) in encoding.options {
            options.set(key, value);
        }
        let encoder = video
            .open_with(options)
            .map_err(|error| format!("open the {} encoder: {error}", encoding.codec.name()))?;
        let video_stream = {
            let mut stream = output
                .add_stream(encoding.codec)
                .map_err(|error| error.to_string())?;
            stream.set_parameters(&encoder);
            stream.set_time_base(base);
            stream.set_avg_frame_rate((rate.numerator as i32, rate.denominator as i32));
            stream.index()
        };
        let mut scaler = ffmpeg::software::scaling::Context::get(
            Pixel::RGBA,
            width,
            height,
            encoding.pixel,
            width,
            height,
            ffmpeg::software::scaling::Flags::BILINEAR,
        )
        .map_err(|error| error.to_string())?;
        if encoding.rec709 {
            // SAFETY: the scaler is live; the coefficient table is a static
            // owned by libswscale. Full-range RGB in, limited-range BT.709 out.
            unsafe {
                let table = ffmpeg::ffi::sws_getCoefficients(1);
                let applied = ffmpeg::ffi::sws_setColorspaceDetails(
                    scaler.as_mut_ptr(),
                    table,
                    1,
                    table,
                    0,
                    0,
                    1 << 16,
                    1 << 16,
                );
                if applied < 0 {
                    return Err("This FFmpeg build cannot convert to BT.709 for this format".into());
                }
            }
        }
        let audio = match audio_rate {
            Some(rate) => {
                let mut parameters = ffmpeg::codec::Parameters::new();
                // SAFETY: `parameters` uniquely owns the allocated AVCodecParameters.
                unsafe {
                    let parameters = &mut *parameters.as_mut_ptr();
                    parameters.codec_type = ffmpeg::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
                    parameters.codec_id = ffmpeg::ffi::AVCodecID::AV_CODEC_ID_PCM_S16LE;
                    parameters.format = ffmpeg::ffi::AVSampleFormat::AV_SAMPLE_FMT_S16 as i32;
                    parameters.sample_rate = rate as i32;
                    parameters.bits_per_coded_sample = 16;
                    parameters.block_align = 4;
                    parameters.bit_rate = i64::from(rate) * 32;
                    ffmpeg::ffi::av_channel_layout_default(&mut parameters.ch_layout, 2);
                }
                let mut stream = output
                    .add_stream(ffmpeg::codec::Id::PCM_S16LE)
                    .map_err(|error| error.to_string())?;
                stream.set_parameters(parameters);
                stream.set_time_base((1, rate as i32));
                Some((stream.index(), rate))
            }
            None => None,
        };
        Ok((encoder, scaler, video_stream, base, audio))
    }

    pub fn extent(&self) -> [u32; 2] {
        self.extent
    }

    /// Frames written so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Append one frame of tightly packed, top-to-bottom RGBA.
    pub fn write_video(&mut self, rgba: &[u8]) -> Result<(), String> {
        let [width, height] = self.extent;
        let row = width as usize * 4;
        if rgba.len() != row * height as usize {
            return Err("frame size does not match the movie".into());
        }
        let stride = self.source.stride(0);
        let data = self.source.data_mut(0);
        for (line, pixels) in rgba.chunks_exact(row).enumerate() {
            data[line * stride..line * stride + row].copy_from_slice(pixels);
        }
        self.scaler
            .run(&self.source, &mut self.converted)
            .map_err(|error| format!("convert frame: {error}"))?;
        self.converted.set_pts(Some(self.frames as i64));
        self.encoder
            .send_frame(&self.converted)
            .map_err(|error| format!("encode frame {}: {error}", self.frames))?;
        self.frames += 1;
        self.drain()
    }

    fn drain(&mut self) -> Result<(), String> {
        let mut packet = ffmpeg::Packet::empty();
        while self.encoder.receive_packet(&mut packet).is_ok() {
            packet.set_stream(self.video_stream);
            if packet.duration() <= 0 {
                packet.set_duration(1);
            }
            packet.rescale_ts(self.encoder_base, self.video_base);
            packet
                .write_interleaved(&mut self.output)
                .map_err(|error| format!("write video: {error}"))?;
        }
        Ok(())
    }

    /// Append interleaved stereo samples. Ignored when the movie has no audio.
    pub fn write_audio(&mut self, stereo: &[f32]) -> Result<(), String> {
        let Some((stream, base, rate)) = self.audio else {
            return Ok(());
        };
        for chunk in stereo.chunks(4096 * 2) {
            let bytes: Vec<u8> = chunk
                .iter()
                .flat_map(|sample| virtual_core::sequence_audio::pcm16(*sample).to_le_bytes())
                .collect();
            let frames = (chunk.len() / 2) as i64;
            let mut packet = ffmpeg::Packet::copy(&bytes);
            packet.set_stream(stream);
            packet.set_pts(Some(self.samples as i64));
            packet.set_dts(Some(self.samples as i64));
            packet.set_duration(frames);
            packet.set_flags(ffmpeg::codec::packet::Flags::KEY);
            packet.rescale_ts((1, rate as i32), base);
            packet
                .write_interleaved(&mut self.output)
                .map_err(|error| format!("write audio: {error}"))?;
            self.samples += frames as u64;
        }
        Ok(())
    }

    /// Flush the encoder, finalize the file and move it into place.
    pub fn finish(mut self) -> Result<(), String> {
        self.encoder
            .send_eof()
            .map_err(|error| format!("finish encoding: {error}"))?;
        self.drain()?;
        self.output
            .write_trailer()
            .map_err(|error| format!("finalize movie: {error}"))?;
        std::fs::rename(&self.temporary, &self.target).map_err(|error| error.to_string())?;
        self.finished = true;
        Ok(())
    }
}

/// Identity helper that keeps the borrow of `output` explicit at the call site.
fn output_parts(
    output: &mut ffmpeg::format::context::Output,
) -> &mut ffmpeg::format::context::Output {
    output
}

impl Drop for MovieWriter {
    fn drop(&mut self) {
        // Cancelled or failed: nothing is left behind.
        if !self.finished {
            let _ = std::fs::remove_file(&self.temporary);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SourceFrameReader, probe_movie};
    use virtual_core::sequence::ShowSequence;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("virtual-movie-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A frame whose colour encodes its index, so a decoded frame tells
    /// which one it is.
    fn frame(index: u64, [width, height]: [u32; 2]) -> Vec<u8> {
        let pixel = [(index * 20) as u8, 200 - (index * 15) as u8, 64, 255];
        pixel.repeat((width * height) as usize)
    }

    fn write(
        path: &Path,
        preset: MoviePreset,
        rate: SequenceRate,
        frames: u64,
    ) -> Result<(), String> {
        let mut writer = MovieWriter::create(path, preset, [64, 48], rate, Some(48_000))?;
        for index in 0..frames {
            writer.write_video(&frame(index, [64, 48]))?;
            // One frame of audio per picture: a ramp that says its sample index.
            let from = virtual_core::sequence_audio::frame_to_sample(rate, index, 48_000);
            let to = virtual_core::sequence_audio::frame_to_sample(rate, index + 1, 48_000);
            let block: Vec<f32> = (from..to)
                .flat_map(|sample| {
                    let value = (sample % 16_000) as f32 / 32_000.0;
                    [value, -value]
                })
                .collect();
            writer.write_audio(&block)?;
        }
        assert_eq!(writer.frames(), frames);
        writer.finish()
    }

    #[test]
    fn lossless_movie_round_trips_every_frame_and_sample_exactly() {
        let dir = scratch("lossless");
        let path = dir.join("out.mkv");
        let rate = ShowSequence {
            fps_denominator: 1001,
            ..Default::default()
        }
        .rate();
        write(&path, MoviePreset::Lossless, rate, 10).unwrap();
        // Only the finished movie exists.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let movie = probe_movie(&path).unwrap();
        assert_eq!(movie.visible_extent, [64, 48]);
        assert!(movie.has_audio);
        // Ten frames of 29.97.
        let seconds = movie.duration.unwrap().as_seconds();
        assert!((seconds - rate.seconds(10)).abs() < 0.002, "{seconds}");
        let mut reader = SourceFrameReader::default();
        for index in [0_u64, 1, 9, 4, 5] {
            let time = rate.time(index).unwrap();
            let decoded = reader.frame_at(&path, time, time).unwrap();
            assert_eq!(decoded.pixels.extent, [64, 48]);
            assert_eq!(&decoded.pixels.data[..4], &frame(index, [1, 1])[..]);
            let last = decoded.pixels.data.len() - 4;
            assert_eq!(&decoded.pixels.data[last..], &frame(index, [1, 1])[..]);
        }
        // Audio: exactly ten frames of samples, each the value written.
        let total = virtual_core::sequence_audio::frame_to_sample(rate, 10, 48_000);
        let mut audio = crate::AudioFileDecoder::open(&path, 48_000).unwrap();
        let mut block = vec![0.0; (total as usize + 64) * 2];
        audio.read(0, &mut block).unwrap();
        for sample in [0_i64, 1, 1601, 1602, 8000, total - 1] {
            let want = (sample % 16_000) as f32 / 32_000.0;
            let got = block[sample as usize * 2];
            assert!(
                (got - want).abs() < 2.0 / 32_767.0,
                "sample {sample}: {got} not {want}"
            );
            assert!((block[sample as usize * 2 + 1] + want).abs() < 2.0 / 32_767.0);
        }
        assert!(
            block[total as usize * 2..]
                .iter()
                .all(|sample| *sample == 0.0)
        );
        // Writing the same frames again gives the same bytes.
        let again = dir.join("again.mkv");
        write(&again, MoviePreset::Lossless, rate, 10).unwrap();
        let (first, second) = (
            std::fs::read(&path).unwrap(),
            std::fs::read(&again).unwrap(),
        );
        assert_eq!(first.len(), second.len());
        let differing = first.iter().zip(&second).filter(|(a, b)| a != b).count();
        assert_eq!(differing, 0, "identical exports must be identical files");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn delivery_presets_keep_frame_count_rate_and_colour_within_tolerance() {
        let dir = scratch("delivery");
        let rate = ShowSequence::default().rate();
        for preset in [MoviePreset::H264, MoviePreset::ProRes] {
            if let Err(reason) = preset.available() {
                eprintln!("skipping {}: {reason}", preset.label());
                continue;
            }
            let path = dir.join(format!("{preset:?}.{}", preset.extension()));
            write(&path, preset, rate, 12).unwrap();
            let movie = probe_movie(&path).unwrap();
            assert_eq!(movie.visible_extent, [64, 48]);
            assert!((movie.duration.unwrap().as_seconds() - 0.4).abs() < 0.002);
            assert!(movie.has_audio);
            // Checked with the FFmpeg CLI as an independent decoder, on the
            // stored Y'CbCr itself: BT.709, limited range, as the stream is
            // tagged. (How a player turns that back into RGB is its business.)
            for index in [0_u64, 11, 5, 6] {
                let decoded = std::process::Command::new("ffmpeg")
                    .args(["-v", "error", "-i"])
                    .arg(&path)
                    .args(["-vf", &format!("select=eq(n\\,{index})")])
                    .args([
                        "-frames:v",
                        "1",
                        "-f",
                        "rawvideo",
                        "-pix_fmt",
                        "yuv444p",
                        "-",
                    ])
                    .output()
                    .expect("FFmpeg CLI is a build prerequisite");
                let plane = 64 * 48;
                assert_eq!(decoded.stdout.len(), plane * 3, "frame {index} missing");
                let rgb = frame(index, [1, 1]);
                let [r, g, b] = [f64::from(rgb[0]), f64::from(rgb[1]), f64::from(rgb[2])];
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                let want = [
                    16.0 + 219.0 * luma / 255.0,
                    128.0 + 224.0 * (b - luma) / 1.8556 / 255.0,
                    128.0 + 224.0 * (r - luma) / 1.5748 / 255.0,
                ];
                let centre = 24 * 64 + 32;
                for (channel, want) in want.into_iter().enumerate() {
                    let got = f64::from(decoded.stdout[channel * plane + centre]);
                    assert!(
                        (got - want).abs() <= 3.0,
                        "{}: frame {index} plane {channel} is {got}, expected {want:.1}",
                        preset.label()
                    );
                }
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failures_and_cancellation_leave_no_file_behind() {
        let dir = scratch("failures");
        let rate = ShowSequence::default().rate();
        // A folder that does not exist: the disk refuses, nothing is created.
        let nowhere = dir.join("missing").join("out.mkv");
        assert!(
            MovieWriter::create(&nowhere, MoviePreset::Lossless, [64, 48], rate, None).is_err()
        );
        // Sizes the codec cannot take are refused before any file exists.
        let odd = dir.join("odd.mov");
        if MoviePreset::H264.available().is_ok() {
            let error = MovieWriter::create(&odd, MoviePreset::H264, [65, 48], rate, None)
                .err()
                .unwrap();
            assert!(error.contains("even"), "{error}");
        }
        assert!(MovieWriter::create(&odd, MoviePreset::Lossless, [0, 48], rate, None).is_err());
        // A wrong-sized frame is an error, not a corrupt movie.
        let path = dir.join("out.mkv");
        let mut writer =
            MovieWriter::create(&path, MoviePreset::Lossless, [64, 48], rate, None).unwrap();
        assert!(writer.write_video(&[0; 16]).is_err());
        writer.write_video(&frame(0, [64, 48])).unwrap();
        // Audio written to a silent movie is ignored.
        writer.write_audio(&[0.5; 64]).unwrap();
        // Cancelled: dropped without finishing.
        drop(writer);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        // An existing movie survives a cancelled re-export under its name.
        write(&path, MoviePreset::Lossless, rate, 2).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut writer =
            MovieWriter::create(&path, MoviePreset::Lossless, [64, 48], rate, None).unwrap();
        writer.write_video(&frame(0, [64, 48])).unwrap();
        drop(writer);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(dir);
    }
}
