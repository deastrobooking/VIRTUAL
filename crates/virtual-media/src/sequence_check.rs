//! Media-aware checks for source-edit interchange, shared by GUI and CLI.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use virtual_core::sequence::{SequenceClip, SequenceRate, ShowSequence, is_audio, track_label};

use crate::{MovieMetadata, probe_movie};

/// Identify supported single-image files without treating a video encoded with
/// an image codec (such as Motion JPEG) as an indefinitely held still.
pub fn is_single_image(movie: &MovieMetadata) -> bool {
    let extension = movie
        .path
        .extension()
        .and_then(|part| part.to_str())
        .unwrap_or("");
    let is_extension = ["png", "jpg", "jpeg"]
        .iter()
        .any(|ext| ext.eq_ignore_ascii_case(extension));
    let is_demuxer = movie
        .container
        .split(',')
        .any(|name| matches!(name, "image2" | "png_pipe" | "jpeg_pipe"));
    is_extension && is_demuxer
}

/// Validate facts established by a probe. Audio stream presence does not
/// establish its decodable duration or prove that all packets are valid.
pub fn validate_clip_source(
    clip: &SequenceClip,
    rate: SequenceRate,
    movie: &MovieMetadata,
) -> Result<(), String> {
    let prefix = format!("{} · {}", track_label(clip.track), clip.name);
    if is_audio(clip.track) && !movie.has_audio {
        return Err(format!(
            "{prefix}: an audio clip uses a file that has no audio stream"
        ));
    }
    if is_single_image(movie) {
        return if clip.source_in == 0 {
            Ok(())
        } else {
            Err(format!(
                "{prefix}: still images must start at source frame zero"
            ))
        };
    }
    let duration = movie.duration.ok_or_else(|| {
        format!("{prefix}: source duration is unknown; export cannot verify this range")
    })?;
    // A retimed clip covers more or fewer source frames than its length.
    let end = rate
        .time(clip.source_end())
        .map_err(|error| error.to_string())?;
    if end > duration {
        return Err(format!(
            "{prefix}: source range exceeds the probed video duration; trim or relink it"
        ));
    }
    Ok(())
}

/// Probe each distinct path once and check every clip before an OTIO write.
pub fn validate_sequence_sources(
    sequence: &ShowSequence,
    sources: &[(u64, PathBuf)],
) -> Result<(), String> {
    sequence.validate().map_err(str::to_owned)?;
    let mut movies: HashMap<&Path, MovieMetadata> = HashMap::new();
    for clip in &sequence.clips {
        let path = sources
            .iter()
            .find(|(id, _)| *id == clip.id)
            .map(|(_, path)| path.as_path())
            .ok_or_else(|| {
                format!(
                    "{} · {}: media source is missing",
                    track_label(clip.track),
                    clip.name
                )
            })?;
        if !movies.contains_key(path) {
            let movie = probe_movie(path).map_err(|error| {
                format!(
                    "{} · {}: media probe failed: {error}",
                    track_label(clip.track),
                    clip.name
                )
            })?;
            movies.insert(path, movie);
        }
        validate_clip_source(clip, sequence.rate(), &movies[path])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_real_still_and_rejects_changed_or_silent_video() {
        let dir = std::env::temp_dir().join(format!("virtual-export-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let still = dir.join("still.png");
        let video = dir.join("video.mp4");
        for (path, options) in [
            (&still, vec!["-frames:v", "1", "-update", "1"]),
            (&video, vec!["-t", "1", "-an", "-c:v", "mpeg4"]),
        ] {
            let status = std::process::Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=red:size=64x64:rate=25",
                ])
                .args(options)
                .arg(path)
                .status()
                .expect("FFmpeg CLI");
            assert!(status.success());
        }
        let mut clip = SequenceClip {
            id: 1,
            track: 0,
            asset: 1,
            legacy_slot: None,
            name: "test".into(),
            start: 0,
            duration: 50,
            source_in: 0,
            link: 0,
            legacy_linked_audio: false,
            speed: 100,
            gain_cb: 0,
            fade_in: 0,
            fade_out: 0,
            enabled: true,
        };
        let mut sequence = ShowSequence {
            clips: vec![clip.clone()],
            ..Default::default()
        };
        assert!(validate_sequence_sources(&sequence, &[(1, still)]).is_ok());
        assert!(
            validate_sequence_sources(&sequence, &[(1, video.clone())])
                .unwrap_err()
                .contains("exceeds")
        );
        clip.duration = 1;
        clip.track = virtual_core::sequence::AUDIO_TRACK_BASE;
        sequence.clips[0] = clip;
        assert!(
            validate_sequence_sources(&sequence, &[(1, video.clone())])
                .unwrap_err()
                .contains("no audio stream")
        );
        std::fs::remove_file(&video).unwrap();
        assert!(
            validate_sequence_sources(&sequence, &[(1, video)])
                .unwrap_err()
                .contains("probe failed")
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
