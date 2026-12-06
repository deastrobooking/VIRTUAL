//! Source-edit interchange. Does not claim to bake VIRTUAL's GPU effects or buses.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use virtual_core::sequence::{ShowSequence, is_audio, track_label};

fn time(frame: u64, rate: f64) -> Value {
    json!({"OTIO_SCHEMA":"RationalTime.1", "value":frame, "rate":rate})
}
fn range(start: u64, duration: u64, rate: f64) -> Value {
    json!({"OTIO_SCHEMA":"TimeRange.1", "start_time":time(start,rate), "duration":time(duration,rate)})
}
fn file_url(path: &Path) -> String {
    let mut result = String::from("file://");
    for byte in path.to_string_lossy().replace('\\', "/").bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            result.push(char::from(byte));
        } else {
            result.push_str(&format!("%{byte:02X}"));
        }
    }
    result
}

/// Every video track, then every audio track when the sequence has audio
/// clips. Times are frame counts at the sequence's exact rate.
pub fn sequence_otio(sequence: &ShowSequence, sources: &[(u64, PathBuf)]) -> Result<Value, String> {
    sequence.validate().map_err(str::to_owned)?;
    let rate = sequence.rate();
    let fps = rate.fps();
    let mut tracks = Vec::new();
    let has_audio = sequence.clips.iter().any(|clip| is_audio(clip.track));
    for track in sequence
        .track_ids()
        .into_iter()
        .filter(|track| has_audio || !is_audio(*track))
    {
        let state = sequence.track(track).copied().unwrap_or_default();
        let mut clips: Vec<_> = sequence.clips.iter().filter(|c| c.track == track).collect();
        clips.sort_by_key(|c| c.start);
        let mut children = Vec::new();
        let mut cursor = 0;
        for clip in clips {
            if clip.start > cursor {
                children.push(json!({"OTIO_SCHEMA":"Gap.1", "name":"", "metadata":{}, "effects":[], "markers":[],
                    "source_range":range(0,clip.start-cursor,fps)}));
            }
            let source = sources
                .iter()
                .find(|(id, _)| *id == clip.id)
                .ok_or_else(|| format!("Missing source for {}", clip.name))?;
            if !source.1.is_absolute() {
                return Err("Export sources must be resolved absolute paths".into());
            }
            let reference = json!({"OTIO_SCHEMA":"ExternalReference.1", "target_url":file_url(&source.1), "metadata":{}, "available_range":null});
            // A retimed clip keeps its timeline length in source_range and
            // carries the rate as a time warp; the exact source span it
            // covers is in the metadata.
            let effects = if clip.speed == 100 {
                json!([])
            } else {
                json!([{"OTIO_SCHEMA":"LinearTimeWarp.1", "name":"Speed", "effect_name":"LinearTimeWarp",
                    "time_scalar":f64::from(clip.speed) / 100.0, "metadata":{}}])
            };
            children.push(json!({"OTIO_SCHEMA":"Clip.2", "name":clip.name,
                "metadata":{"virtual":{"clip_id":clip.id,"asset":clip.asset,"link":clip.link,
                    "speed_percent":clip.speed,"source_frames":clip.source_used()}},
                "effects":effects, "markers":[], "enabled":clip.enabled,
                "source_range":range(clip.source_in,clip.duration,fps),
                "active_media_reference_key":"DEFAULT_MEDIA", "media_references":{"DEFAULT_MEDIA":reference}}));
            cursor = clip.end();
        }
        if cursor < sequence.duration() {
            children.push(
                json!({"OTIO_SCHEMA":"Gap.1", "name":"", "metadata":{}, "effects":[], "markers":[],
                "source_range":range(0,sequence.duration()-cursor,fps)}),
            );
        }
        tracks.push(
            json!({"OTIO_SCHEMA":"Track.1", "name":track_label(track), "kind":if is_audio(track) { "Audio" } else { "Video" },
            "metadata":{"virtual":{"muted":state.muted,"locked":state.locked,"deck":state.deck}},
            "effects":[], "markers":[], "source_range":null, "children":children}),
        );
    }
    let markers: Vec<_> = sequence
        .markers
        .iter()
        .map(|m| {
            json!({"OTIO_SCHEMA":"Marker.2", "name":m.name,
        "color":virtual_core::sequence::MARKER_COLORS[usize::from(m.color)].to_uppercase(),
        "metadata":{}, "marked_range":range(m.frame,m.duration,fps)})
        })
        .collect();
    Ok(
        json!({"OTIO_SCHEMA":"Timeline.1", "name":sequence.name, "global_start_time":time(0,fps),
        "metadata":{"virtual":{"export":"source_edits_only", "effects_baked":false,
            "rate":{"numerator":rate.numerator,"denominator":rate.denominator},
            "drop_frame":rate.drop_frame()}},
        "tracks":{"OTIO_SCHEMA":"Stack.1", "name":"tracks", "source_range":null, "metadata":{}, "effects":[], "markers":markers,"children":tracks}}),
    )
}

pub fn export_sequence_otio(
    path: &Path,
    sequence: &ShowSequence,
    sources: &[(u64, PathBuf)],
) -> Result<(), String> {
    use std::io::Write;
    let resolved: Result<Vec<_>, String> = sources
        .iter()
        .map(|(id, source)| {
            source
                .canonicalize()
                .and_then(|path| {
                    if path.is_file() {
                        Ok((*id, path))
                    } else {
                        Err(std::io::Error::other("Timeline source is not a file"))
                    }
                })
                .map_err(|error| error.to_string())
        })
        .collect();
    let value = sequence_otio(sequence, &resolved?)?;
    // Unique sibling + rename: a failed write does not truncate an existing export.
    let temporary = path.with_extension(format!("otio-{}.tmp", crate::new_project_id()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(&mut file, &value).map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(&temporary, path).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use virtual_core::sequence::SequenceClip;
    #[test]
    fn export_keeps_gaps_trims_markers_and_escaped_source_urls() {
        let mut sequence = ShowSequence::default();
        sequence.clips.push(SequenceClip {
            id: 1,
            track: 0,
            asset: 1,
            legacy_slot: None,
            name: "Shot".into(),
            start: 30,
            duration: 60,
            source_in: 12,
            link: 0,
            legacy_linked_audio: false,
            speed: 100,
            gain_cb: 0,
            fade_in: 0,
            fade_out: 0,
            enabled: false,
        });
        let doc = sequence_otio(&sequence, &[(1, PathBuf::from("/tmp/shot #1.mov"))]).unwrap();
        let children = &doc["tracks"]["children"][0]["children"];
        assert_eq!(children[0]["OTIO_SCHEMA"], "Gap.1");
        assert_eq!(children[0]["source_range"]["duration"]["value"], 30);
        assert_eq!(children[1]["source_range"]["start_time"]["value"], 12);
        assert_eq!(
            children[1]["media_references"]["DEFAULT_MEDIA"]["target_url"],
            "file:///tmp/shot%20%231.mov"
        );
        // Disabled clips keep their place and are flagged, not dropped.
        assert_eq!(children[1]["enabled"], false);
        assert_eq!(
            doc["tracks"]["children"][0]["metadata"]["virtual"]["muted"],
            false
        );
        assert_eq!(doc["tracks"]["children"].as_array().unwrap().len(), 4);
        assert!(sequence_otio(&sequence, &[]).is_err());
    }

    #[test]
    fn audio_clips_export_on_their_own_tracks_at_the_exact_rate() {
        use virtual_core::sequence::AUDIO_TRACK_BASE;
        let mut sequence = ShowSequence {
            fps_denominator: 1001,
            ..Default::default()
        };
        let video = SequenceClip {
            id: 3,
            track: 1,
            asset: 2,
            legacy_slot: None,
            name: "Take".into(),
            start: 30,
            duration: 60,
            source_in: 15,
            link: 4,
            legacy_linked_audio: false,
            speed: 100,
            gain_cb: 0,
            fade_in: 0,
            fade_out: 0,
            enabled: true,
        };
        // An L-cut: the audio runs ten frames longer than its picture.
        let audio = SequenceClip {
            id: 5,
            track: AUDIO_TRACK_BASE + 1,
            duration: 70,
            ..video.clone()
        };
        sequence.clips = vec![video, audio];
        sequence.add_track(false).unwrap();
        let sources = [
            (3, PathBuf::from("/tmp/take.mov")),
            (5, PathBuf::from("/tmp/take.mov")),
        ];
        let doc = sequence_otio(&sequence, &sources).unwrap();
        let tracks = doc["tracks"]["children"].as_array().unwrap();
        // Five video tracks and four audio tracks.
        assert_eq!(tracks.len(), 9);
        assert_eq!(
            (&tracks[4]["name"], &tracks[4]["kind"]),
            (&json!("V5"), &json!("Video"))
        );
        assert_eq!(tracks[4]["metadata"]["virtual"]["deck"], Value::Null);
        assert_eq!(tracks[1]["metadata"]["virtual"]["deck"], 1);
        assert_eq!(
            (&tracks[6]["name"], &tracks[6]["kind"]),
            (&json!("A2"), &json!("Audio"))
        );
        let (picture, sound) = (&tracks[1]["children"][1], &tracks[6]["children"][1]);
        assert_eq!(picture["source_range"]["duration"]["value"], 60);
        assert_eq!(sound["source_range"]["duration"]["value"], 70);
        assert_eq!(
            sound["source_range"]["start_time"],
            picture["source_range"]["start_time"]
        );
        assert_eq!(sound["media_references"], picture["media_references"]);
        assert_eq!(sound["metadata"]["virtual"]["link"], 4);
        // 29.97 is written as the exact ratio and as OTIO's floating rate.
        let rate = &doc["metadata"]["virtual"]["rate"];
        assert_eq!(
            (&rate["numerator"], &rate["denominator"]),
            (&json!(30_000), &json!(1001))
        );
        assert_eq!(doc["metadata"]["virtual"]["drop_frame"], true);
        let written = picture["source_range"]["duration"]["rate"]
            .as_f64()
            .unwrap();
        assert!((written - 30_000.0 / 1001.0).abs() < 1e-9);
        // Normal speed has no effect; a reversed half-speed clip has a time warp.
        assert_eq!(picture["effects"], json!([]));
        sequence.clips[0].speed = -50;
        sequence
            .markers
            .push(virtual_core::sequence::SequenceMarker {
                frame: 10,
                name: "Chorus".into(),
                duration: 20,
                color: 4,
            });
        let warped = sequence_otio(&sequence, &sources).unwrap();
        let clip = &warped["tracks"]["children"][1]["children"][1];
        assert_eq!(clip["effects"][0]["OTIO_SCHEMA"], "LinearTimeWarp.1");
        assert_eq!(clip["effects"][0]["time_scalar"], -0.5);
        assert_eq!(clip["source_range"]["duration"]["value"], 60);
        assert_eq!(clip["metadata"]["virtual"]["source_frames"], 30);
        let marker = &warped["tracks"]["markers"][0];
        assert_eq!(marker["color"], "RED");
        assert_eq!(marker["marked_range"]["duration"]["value"], 20);
        // The picture track pads to the sequence end, which the audio sets.
        assert_eq!(
            tracks[1]["children"][2]["source_range"]["duration"]["value"],
            10
        );
    }
}
