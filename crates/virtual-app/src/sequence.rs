//! Sequence playback uses the existing generation-safe deck launch/seek path.
use crate::State;
use std::path::{Path, PathBuf};
use std::time::Instant;
use virtual_media::{DeckId, DeckState, EndMode};
use virtual_session::{CommandOperation, CommandOrigin};

/// The deck action for one timeline frame. Kept separate from GPU and decoder
/// ownership so discontinuities can be checked without a window or output.
#[derive(Debug, PartialEq, Eq)]
enum TrackAction {
    Gap,
    Unavailable,
    DecoderFailed,
    Play { launch: bool, seek: bool },
}

#[derive(Clone, Copy)]
enum MediaState {
    Unavailable,
    Ready { on_deck: bool },
    Failed,
}

struct TrackContext<'a> {
    clip: Option<&'a virtual_core::sequence::SequenceClip>,
    media: MediaState,
    loaded: Option<u64>,
    active: Option<u64>,
    current_position: f64,
    target_position: f64,
    fps: f64,
    seek_requested: bool,
    transport_changed: bool,
}

fn track_action(context: TrackContext<'_>) -> TrackAction {
    let TrackContext {
        clip,
        media,
        loaded,
        active,
        current_position,
        target_position,
        fps,
        seek_requested,
        transport_changed,
    } = context;
    let Some(clip) = clip else {
        return TrackAction::Gap;
    };
    match media {
        MediaState::Unavailable => TrackAction::Unavailable,
        MediaState::Failed => TrackAction::DecoderFailed,
        MediaState::Ready { on_deck } => {
            let launch = loaded != Some(clip.asset) || !on_deck;
            let cut = active != Some(clip.id);
            let jumped = cut && (current_position - target_position).abs() > 1.5 / fps;
            TrackAction::Play {
                launch,
                seek: launch || seek_requested || transport_changed || jumped,
            }
        }
    }
}

/// Deck position, In and Out in source seconds for a clip at a timeline
/// frame. A still is one picture: it is held from zero whatever the clip's
/// source In says, so a razored or head-trimmed still keeps playing.
fn source_span(
    clip: &virtual_core::sequence::SequenceClip,
    frame: u64,
    fps: f64,
    still: bool,
) -> (f64, f64, f64) {
    if still {
        return (0.0, 0.0, clip.duration as f64 / fps);
    }
    (
        clip.source_at(frame.saturating_sub(clip.start)) as f64 / fps,
        clip.source_in as f64 / fps,
        clip.source_end() as f64 / fps,
    )
}

/// How a deck should run a clip: `Some(rate)` plays it forward at that rate;
/// `None` holds the deck paused and steps it with seeks. Decks only run
/// forward and within a limited range, so reverse (a reversed clip, or
/// reverse shuttle over a forward one) and extreme rates are stepped.
fn deck_rate(shuttle: f64, speed: i32, still: bool) -> Option<f32> {
    let rate = if still {
        shuttle.abs()
    } else {
        shuttle * f64::from(speed) / 100.0
    };
    (0.25..=4.0).contains(&rate).then_some(rate as f32)
}

/// Advance the planning clock independently of decoder and output ownership.
fn advance_clock(editor: &mut crate::ui::session::SessionEditor, fps: f64, end: u64, now: Instant) {
    let elapsed = editor.last_tick.replace(now).map_or(0.0, |last| {
        now.saturating_duration_since(last).as_secs_f64()
    });
    if !editor.playing {
        return;
    }
    let target = if let Some(frame) = editor.audio_frame.take() {
        // The audio device is the master clock: go where it is.
        editor.fractional = 0.0;
        frame as i64
    } else {
        let frames = elapsed * fps * editor.shuttle + editor.fractional;
        let whole = frames.trunc();
        editor.fractional = frames - whole;
        editor.frame as i64 + whole as i64
    };
    editor.frame = target.max(0) as u64;
    if editor.shuttle > 0.0 && editor.frame >= end {
        editor.frame = end;
        editor.playing = false;
    } else if editor.shuttle < 0.0 && target <= 0 {
        editor.playing = false;
    }
    if !editor.playing {
        editor.shuttle = 1.0;
        editor.fractional = 0.0;
        // Reverse scrubs are throttled; always present the final boundary.
        editor.seek_requested = true;
    }
}

/// Restore live bypass on release and report when ownership is newly acquired.
fn sync_ownership(
    editor: &mut crate::ui::session::SessionEditor,
    bypassed: &mut [bool; 4],
    transports: &mut [virtual_media::DeckTransport; 4],
) -> bool {
    if !editor.armed {
        if let Some(saved) = editor.saved_bypass.take() {
            *bypassed = saved;
            for transport in transports {
                transport.playing = false;
            }
        }
        editor.active = [None; 4];
        editor.loaded = [None; 4];
        editor.was_playing = false;
        editor.running = [false; 4];
        editor.last_scrub = None;
        return false;
    }
    if editor.saved_bypass.is_none() {
        editor.saved_bypass = Some(*bypassed);
        editor.loaded = [None; 4];
        editor.seek_requested = true;
        editor.last_scrub = None;
        return true;
    }
    false
}

impl State {
    pub(crate) fn process_sequence(&mut self, now: Instant) {
        let editor = &mut self.ui.session_editor;
        // The exact rate: 29.97 advances 0.1% slower than its timecode base.
        let fps = self.ui.sequence.rate().fps();
        advance_clock(editor, fps, self.ui.sequence.duration(), now);
        if sync_ownership(editor, &mut self.ui.bypassed, &mut self.transports) {
            self.launches = Default::default();
        }
        if !editor.armed {
            return;
        }
        let frame = editor.frame;
        // Decks only run forward: reverse shuttle holds them paused and scrubs
        // with throttled seeks instead.
        let shuttle = editor.shuttle;
        let rolling = editor.playing;
        // Stepped decks are re-seeked on this throttled tick.
        let tick = rolling
            && editor.last_scrub.is_none_or(|last| {
                now.saturating_duration_since(last) >= std::time::Duration::from_millis(80)
            });
        if tick {
            editor.last_scrub = Some(now);
        }
        let seek_requested = std::mem::take(&mut editor.seek_requested);
        editor.was_playing = rolling;
        let desired: [Option<virtual_core::sequence::SequenceClip>; 4] =
            std::array::from_fn(|i| self.ui.sequence.playable_on_deck(i as u8, frame).cloned());
        for (i, clip) in desired.into_iter().enumerate() {
            let deck = DeckId::ALL[i];
            // Any track can play any pool asset; the track only picks the deck.
            let asset = self
                .ui
                .media_pool
                .get(clip.as_ref().map_or(0, |clip| clip.asset));
            let still = asset.is_some_and(|asset| asset.still());
            let (position, source_in, source_end) = clip
                .as_ref()
                .map_or((0.0, 0.0, 0.0), |clip| source_span(clip, frame, fps, still));
            let movie = asset.and_then(|asset| asset.movie.clone()).filter(|movie| {
                still
                    || movie
                        .duration
                        .is_none_or(|d| source_end <= d.as_seconds() + 1.0 / fps)
            });
            let media = match (&clip, &movie, &self.mixer.deck(deck).state) {
                (Some(clip), Some(movie), DeckState::Error { path, .. })
                    if self.ui.session_editor.loaded[i] == Some(clip.asset)
                        && *path == movie.path =>
                {
                    MediaState::Failed
                }
                (_, Some(movie), DeckState::Ready(loaded)) => MediaState::Ready {
                    on_deck: loaded.path == movie.path,
                },
                (_, Some(_), _) => MediaState::Ready { on_deck: false },
                _ => MediaState::Unavailable,
            };
            let rate = clip
                .as_ref()
                .and_then(|clip| deck_rate(shuttle, clip.speed, still));
            let playing = rolling && rate.is_some();
            let stepped = rolling && rate.is_none();
            let seek = seek_requested || (stepped && tick);
            let transport_changed = playing != self.ui.session_editor.running[i];
            self.ui.session_editor.running[i] = playing;
            let speed = rate.unwrap_or(1.0);
            let action = track_action(TrackContext {
                clip: clip.as_ref(),
                media,
                loaded: self.ui.session_editor.loaded[i],
                active: self.ui.session_editor.active[i],
                current_position: self.transports[i].position,
                target_position: position,
                fps,
                seek_requested: seek,
                transport_changed,
            });
            if !matches!(action, TrackAction::Play { .. }) {
                self.ui.bypassed[i] = true;
                self.transports[i].playing = false;
                self.ui.session_editor.active[i] = None;
                match action {
                    TrackAction::Unavailable => {
                        self.ui.session_editor.status = format!(
                            "{}: \"{}\" has offline, unreadable or too-short media",
                            virtual_core::sequence::track_label(clip.as_ref().unwrap().track),
                            clip.as_ref().unwrap().name
                        )
                    }
                    TrackAction::DecoderFailed => {
                        if let DeckState::Error { message, .. } = &self.mixer.deck(deck).state {
                            self.ui.session_editor.status = format!(
                                "Deck {}: decoder failed: {message}. Release and re-arm to retry.",
                                deck.label()
                            );
                        }
                    }
                    TrackAction::Gap => {}
                    TrackAction::Play { .. } => unreachable!(),
                }
                continue;
            }
            let TrackAction::Play {
                launch: relaunch,
                seek: update_position,
            } = action
            else {
                unreachable!()
            };
            let clip = clip.expect("play action has a clip");
            let movie = movie.expect("play action has media");
            self.ui.session_editor.active[i] = Some(clip.id);
            if relaunch {
                self.record_show_operation(
                    CommandOrigin::Score,
                    now,
                    CommandOperation::SetParameter {
                        path: format!("deck.{i}.sequence.media"),
                        value: virtual_graph::ParameterValue::Text(
                            movie.path.to_string_lossy().into_owned(),
                        ),
                    },
                );
                self.launch_pool_movie(deck, movie, position, source_in, source_end);
                self.ui.session_editor.loaded[i] = Some(clip.asset);
            }
            self.ui.bypassed[i] = false;
            self.transports[i].speed = speed;
            self.transports[i].frozen = false;
            self.transports[i].in_point = source_in;
            self.transports[i].duration = Some(source_end);
            self.transports[i].end_mode = EndMode::OneShot;
            self.transports[i].playing = playing;
            if update_position {
                self.transports[i].position = position;
                self.record_show_operation(
                    CommandOrigin::Score,
                    now,
                    CommandOperation::SeekDeck {
                        deck: i as u8,
                        position_seconds: position,
                    },
                );
                // A fresh launch already started the decoder at this position.
                if !relaunch {
                    self.seek_deck(deck);
                }
            }
        }
    }

    /// Submit unprobed pool media to the worker and install finished results.
    pub(crate) fn poll_media_pool(&mut self) {
        self.poll_waveforms();
        for (id, path, token) in self.ui.media_pool.take_unrequested() {
            match self
                .pool_worker
                .submit(id, path.clone(), self.project_epoch, token)
            {
                Ok(()) => {}
                Err(std::sync::mpsc::TrySendError::Full(_)) => self.ui.media_pool.defer(id, token),
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                    self.ui.media_pool.complete(
                        id,
                        &path,
                        token,
                        Err("Media worker stopped. Select Retry to try again.".into()),
                    );
                }
            }
        }
        loop {
            let probe = match self.pool_worker.try_recv() {
                Ok(probe) => probe,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.ui.media_pool.worker_failed();
                    self.ui.session_editor.status =
                        "Media worker stopped; retry affected media.".into();
                    self.pool_worker = crate::pool::PoolWorker::new();
                    self.window.request_redraw();
                    break;
                }
            };
            if probe.epoch != self.project_epoch
                || !self
                    .ui
                    .media_pool
                    .complete(probe.id, &probe.path, probe.token, probe.metadata)
            {
                continue;
            }
            if let (Some(thumbnail), Some(asset)) =
                (probe.thumbnail, self.ui.media_pool.get_mut(probe.id))
            {
                asset.install_poster(thumbnail, |thumbnail| {
                    let [width, height] = thumbnail.extent;
                    self.egui_state.egui_ctx().load_texture(
                        format!("pool-poster-{}", probe.id),
                        egui::ColorImage::from_rgba_unmultiplied(
                            [width as usize, height as usize],
                            &thumbnail.rgba,
                        ),
                        egui::TextureOptions::LINEAR,
                    )
                });
            }
            self.window.request_redraw();
        }
    }

    /// Ask for waveforms of newly probed audio and install finished ones.
    pub(crate) fn poll_waveforms(&mut self) {
        for (id, path) in self.ui.media_pool.take_unwaved() {
            if !self.wave_worker.submit(id, path, self.project_epoch) {
                self.ui.media_pool.defer_peaks(id);
            }
        }
        while let Some((id, path, epoch, peaks)) = self.wave_worker.try_recv() {
            // An unreadable audio stream simply has no waveform.
            if epoch == self.project_epoch
                && let Ok(peaks) = peaks
                && self.ui.media_pool.set_peaks(id, &path, peaks)
            {
                self.window.request_redraw();
            }
        }
    }

    /// Mix the open sequence's audio to a WAV file on a worker thread.
    pub(crate) fn export_sequence_audio(&mut self) {
        if self.audio_export.is_some() {
            self.ui.session_editor.status = "An audio export is already running".into();
            return;
        }
        let sequence = self.ui.sequence.clone();
        if virtual_core::sequence_audio::voices(&sequence, 48_000).is_empty() {
            self.ui.session_editor.status =
                "The sequence has no audible audio clips to export".into();
            return;
        }
        let sources: Vec<(u64, PathBuf)> = self
            .ui
            .media_pool
            .assets()
            .iter()
            .map(|asset| (asset.id, asset.path.clone()))
            .collect();
        let Some(path) = rfd::FileDialog::new()
            .set_file_name("show.wav")
            .add_filter("WAV audio", &["wav"])
            .save_file()
        else {
            return;
        };
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let result = virtual_media::export_sequence_wav(&path, &sequence, &sources, 48_000)
                .map(|(frames, clipped)| {
                    format!(
                        "Audio exported: {} · {:.1} s{}",
                        path.display(),
                        frames as f64 / 48_000.0,
                        if clipped {
                            " · the mix clipped; lower a gain and export again"
                        } else {
                            ""
                        }
                    )
                });
            let _ = tx.send(result);
        });
        self.audio_export = Some(rx);
        self.ui.session_editor.status = "Exporting audio mix…".into();
    }

    pub(crate) fn poll_audio_export(&mut self) {
        if let Some(receiver) = &self.audio_export {
            match receiver.try_recv() {
                Ok(result) => {
                    self.ui.session_editor.status =
                        result.unwrap_or_else(|error| format!("Audio export failed: {error}"));
                    self.audio_export = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.ui.session_editor.status = "Audio export worker stopped".into();
                    self.audio_export = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    /// Add a dropped or chosen file (or a folder's files) to the media pool.
    pub(crate) fn import_pool_path(&mut self, path: PathBuf) {
        let path = path.canonicalize().unwrap_or(path);
        let mut files = if path.is_dir() {
            match folder_media(&path) {
                Ok(files) => files,
                Err(error) => {
                    self.ui.session_editor.status =
                        format!("Cannot read folder {}: {error}", path.display());
                    self.window.request_redraw();
                    return;
                }
            }
        } else {
            vec![path]
        };
        files.sort();
        let mut last = None;
        let total = files.len();
        let mut added = 0;
        for file in files {
            if let Some(id) = self.ui.media_pool.add(file) {
                last = Some(id);
                added += 1;
            }
        }
        if let Some(id) = last {
            self.ui.media_pool.selected = Some(id);
        }
        if added < total {
            self.ui.session_editor.status = format!(
                "Added {added} of {total} file(s); the media pool is full or a path is not a local file"
            );
        }
        self.window.request_redraw();
    }

    pub(crate) fn import_pool_dialog(&mut self) {
        let Some(files) = media_dialog().pick_files() else {
            return;
        };
        for file in files {
            self.import_pool_path(file);
        }
    }

    pub(crate) fn relink_pool_dialog(&mut self, id: u64) {
        let Some(asset) = self.ui.media_pool.get(id) else {
            return;
        };
        let mut dialog = media_dialog();
        if let Some(parent) = asset.path.parent().filter(|parent| parent.exists()) {
            dialog = dialog.set_directory(parent);
        }
        let Some(path) = dialog.pick_file() else {
            return;
        };
        let path = path.canonicalize().unwrap_or(path);
        if self
            .ui
            .media_pool
            .assets()
            .iter()
            .any(|other| other.id != id && other.path == path)
        {
            self.ui.session_editor.status =
                "That file is already in the project as another asset".into();
            return;
        }
        // Decks holding the old file reload on the next armed frame.
        self.ui.session_editor.loaded = [None; 4];
        self.ui.media_pool.relink(id, path);
        self.ui.session_editor.seek_requested = true;
    }

    pub(crate) fn export_sequence(&mut self) {
        if let Err(error) = self.ui.sequence.validate() {
            self.ui.session_editor.status = error.into();
            return;
        }
        if self.sequence_export.is_some() {
            self.ui.session_editor.status = "A timeline export is already running".into();
            return;
        }
        let sources = match export_sources(&self.ui.sequence, &self.ui.media_pool) {
            Ok(sources) => sources,
            Err(error) => {
                self.ui.session_editor.status = error;
                return;
            }
        };
        let Some(path) = rfd::FileDialog::new()
            .set_file_name("show.otio")
            .add_filter("OpenTimelineIO", &["otio"])
            .save_file()
        else {
            return;
        };
        let sequence = self.ui.sequence.clone();
        // Bounded timeline export never writes on the render thread.
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let result = virtual_media::validate_sequence_sources(&sequence, &sources)
                .and_then(|()| virtual_io::export_sequence_otio(&path, &sequence, &sources))
                .map(|()| path);
            let _ = tx.send(result.map_err(|e| e.to_string()));
        });
        self.sequence_export = Some(rx);
        self.ui.session_editor.status = "Exporting source-edit timeline…".into();
    }

    pub(crate) fn poll_sequence_export(&mut self) {
        if let Some(receiver) = &self.sequence_export {
            match receiver.try_recv() {
                Ok(result) => {
                    self.ui.session_editor.status = match result {
                        Ok(path) => format!("Timeline exported: {}", path.display()),
                        Err(error) => format!("Timeline export failed: {error}"),
                    };
                    self.sequence_export = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.ui.session_editor.status = "Timeline export worker stopped".into();
                    self.sequence_export = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }
}

/// Resolve pool references before asking for an output path. The worker probes
/// the files again and checks source ranges before writing.
fn export_sources(
    sequence: &virtual_core::sequence::ShowSequence,
    pool: &crate::pool::MediaPool,
) -> Result<Vec<(u64, PathBuf)>, String> {
    sequence.validate().map_err(str::to_owned)?;
    sequence
        .clips
        .iter()
        .map(|clip| {
            let prefix = format!(
                "{} · {}",
                virtual_core::sequence::track_label(clip.track),
                clip.name
            );
            let asset = pool
                .get(clip.asset)
                .ok_or_else(|| format!("{prefix}: media is missing from the pool"))?;
            if asset.offline() {
                return Err(format!(
                    "{prefix}: media is offline; relink it before export"
                ));
            }
            Ok((clip.id, asset.path.clone()))
        })
        .collect()
}

const MEDIA_EXTENSIONS: [&str; 17] = [
    "mov", "mp4", "m4v", "mkv", "avi", "webm", "mxf", "png", "jpg", "jpeg", "wav", "aif", "aiff",
    "mp3", "m4a", "aac", "flac",
];

fn is_media(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            MEDIA_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

fn folder_media(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    std::fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.path()))
        .filter_map(|entry| match entry {
            Ok(path) if path.is_file() && is_media(&path) => Some(Ok(path)),
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect()
}

fn media_dialog() -> rfd::FileDialog {
    rfd::FileDialog::new().add_filter("Video, still and audio media", &MEDIA_EXTENSIONS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(
        path: &str,
        duration: Option<i64>,
        has_audio: bool,
    ) -> virtual_media::MovieMetadata {
        virtual_media::MovieMetadata {
            path: path.into(),
            display_name: "test".into(),
            container: "mov".into(),
            stream_index: 0,
            codec: "h264".into(),
            codec_tag: *b"avc1",
            visible_extent: [64, 64],
            frame_rate: None,
            duration: duration.map(|seconds| virtual_core::MediaTime::new(seconds, 1).unwrap()),
            frame_count: None,
            has_audio,
            alpha: virtual_media::AlphaMode::Absent,
            decode_path: virtual_media::DecodePath::FfmpegVideo,
            health: virtual_media::MediaHealth::Usable,
            health_reason: String::new(),
            keyframes: virtual_media::KeyframeIndex::default(),
        }
    }

    #[test]
    fn export_preflight_checks_media_facts_and_accepts_single_images() {
        let mut pool = crate::pool::MediaPool::default();
        let mut sequence = virtual_core::sequence::ShowSequence {
            clips: vec![clip(1, 1, 0, 30)],
            ..Default::default()
        };
        assert!(
            export_sources(&sequence, &pool)
                .unwrap_err()
                .contains("missing")
        );
        let path = PathBuf::from("/show/take.mov");
        let id = pool.add(path.clone()).unwrap();
        assert_eq!(
            export_sources(&sequence, &pool).unwrap(),
            vec![(1, path.clone())]
        );
        let mut movie = metadata("/show/take.mov", Some(2), false);
        assert!(
            virtual_media::validate_clip_source(&sequence.clips[0], sequence.rate(), &movie)
                .is_ok()
        );
        sequence.clips[0].track = virtual_core::sequence::AUDIO_TRACK_BASE;
        assert!(
            virtual_media::validate_clip_source(&sequence.clips[0], sequence.rate(), &movie)
                .unwrap_err()
                .contains("no audio stream")
        );
        movie.has_audio = true;
        movie.duration = None;
        assert!(
            virtual_media::validate_clip_source(&sequence.clips[0], sequence.rate(), &movie)
                .unwrap_err()
                .contains("unknown")
        );
        movie.duration = Some(virtual_core::MediaTime::new(1, 1).unwrap());
        assert!(
            virtual_media::validate_clip_source(&sequence.clips[0], sequence.rate(), &movie)
                .unwrap_err()
                .contains("exceeds")
        );
        sequence.clips[0].track = 0;
        sequence.clips[0].source_in = 0;
        movie.path = "/show/still.png".into();
        movie.container = "png_pipe".into();
        movie.duration = None;
        assert!(
            virtual_media::validate_clip_source(&sequence.clips[0], sequence.rate(), &movie)
                .is_ok()
        );
        sequence.clips[0].source_in = 1;
        assert!(
            virtual_media::validate_clip_source(&sequence.clips[0], sequence.rate(), &movie)
                .unwrap_err()
                .contains("frame zero")
        );
        movie.container = "mov".into();
        assert!(
            virtual_media::validate_clip_source(&sequence.clips[0], sequence.rate(), &movie)
                .unwrap_err()
                .contains("unknown")
        );
        pool.relink(id, PathBuf::new());
        assert!(
            export_sources(&sequence, &pool)
                .unwrap_err()
                .contains("offline")
        );
    }

    fn clip(
        id: u64,
        asset: u64,
        start: u64,
        source_in: u64,
    ) -> virtual_core::sequence::SequenceClip {
        virtual_core::sequence::SequenceClip {
            id,
            asset,
            start,
            source_in,
            track: 0,
            duration: 30,
            legacy_slot: None,
            name: "take".into(),
            link: 0,
            legacy_linked_audio: false,
            speed: 100,
            gain_cb: 0,
            fade_in: 0,
            fade_out: 0,
            enabled: true,
        }
    }

    #[test]
    fn timeline_decisions_cover_cuts_gaps_relink_failure_and_rearm() {
        use virtual_core::sequence::ShowSequence;
        let sequence = ShowSequence {
            clips: vec![clip(1, 1, 0, 30), clip(2, 1, 30, 60), clip(3, 2, 90, 15)],
            ..Default::default()
        };
        let decide = |frame, media, loaded, active, position, seek| {
            let clip = sequence.playable_at(0, frame);
            let target = clip.map_or(0.0, |c| (c.source_in + frame - c.start) as f64 / 30.0);
            track_action(TrackContext {
                clip,
                media,
                loaded,
                active,
                current_position: position,
                target_position: target,
                fps: 30.0,
                seek_requested: seek,
                transport_changed: false,
            })
        };
        let ready = MediaState::Ready { on_deck: true };
        assert_eq!(
            decide(0, ready, None, None, 0.0, false),
            TrackAction::Play {
                launch: true,
                seek: true
            }
        );
        assert_eq!(
            decide(30, ready, Some(1), Some(1), 2.0, false),
            TrackAction::Play {
                launch: false,
                seek: false
            }
        );
        assert_eq!(
            decide(30, ready, Some(1), Some(1), 1.0, false),
            TrackAction::Play {
                launch: false,
                seek: true
            }
        );
        assert_eq!(
            decide(60, ready, Some(1), Some(2), 3.0, false),
            TrackAction::Gap
        );
        assert_eq!(
            decide(90, ready, Some(1), None, 3.0, false),
            TrackAction::Play {
                launch: true,
                seek: true
            }
        );
        assert_eq!(
            decide(90, MediaState::Unavailable, Some(2), Some(3), 0.5, false),
            TrackAction::Unavailable
        );
        assert_eq!(
            decide(90, MediaState::Failed, Some(2), Some(3), 0.5, false),
            TrackAction::DecoderFailed
        );
        assert_eq!(
            decide(
                90,
                MediaState::Ready { on_deck: false },
                Some(2),
                Some(3),
                0.5,
                false
            ),
            TrackAction::Play {
                launch: true,
                seek: true
            }
        );
        assert_eq!(
            decide(91, ready, Some(2), Some(3), 0.5, true),
            TrackAction::Play {
                launch: false,
                seek: true
            }
        );
        assert_eq!(
            decide(91, ready, None, None, 0.5, false),
            TrackAction::Play {
                launch: true,
                seek: true
            }
        );
    }

    #[test]
    fn mute_disable_and_transport_changes_are_reflected_in_deck_actions() {
        let mut sequence = virtual_core::sequence::ShowSequence {
            clips: vec![clip(1, 1, 0, 0)],
            ..Default::default()
        };
        fn decide(
            clip: Option<&virtual_core::sequence::SequenceClip>,
            transport_changed: bool,
        ) -> TrackAction {
            track_action(TrackContext {
                clip,
                media: MediaState::Ready { on_deck: true },
                loaded: Some(1),
                active: Some(1),
                current_position: 0.0,
                target_position: 0.0,
                fps: 30.0,
                seek_requested: false,
                transport_changed,
            })
        }
        assert_eq!(
            decide(sequence.playable_at(0, 0), true),
            TrackAction::Play {
                launch: false,
                seek: true
            }
        );
        sequence.tracks[0].muted = true;
        assert_eq!(decide(sequence.playable_at(0, 0), false), TrackAction::Gap);
        sequence.tracks[0].muted = false;
        sequence.clips[0].enabled = false;
        assert_eq!(decide(sequence.playable_at(0, 0), false), TrackAction::Gap);
    }

    #[test]
    fn planning_clock_accumulates_fractional_frames_and_stops_at_both_ends() {
        use crate::ui::session::SessionEditor;
        use std::time::Duration;
        let now = Instant::now();
        let mut editor = SessionEditor::default();
        editor.playing = true;
        advance_clock(&mut editor, 25.0, 100, now);
        advance_clock(&mut editor, 25.0, 100, now + Duration::from_millis(20));
        assert_eq!(editor.frame, 0);
        advance_clock(&mut editor, 25.0, 100, now + Duration::from_millis(40));
        assert_eq!(editor.frame, 1);
        editor.shuttle = -2.0;
        advance_clock(&mut editor, 25.0, 100, now + Duration::from_millis(80));
        assert_eq!(editor.frame, 0);
        assert!(!editor.playing);
        assert_eq!(editor.shuttle, 1.0);
        assert_eq!(editor.fractional, 0.0);
        assert!(
            editor.seek_requested,
            "reverse must seek to its final boundary"
        );
        editor.frame = 99;
        editor.playing = true;
        editor.last_tick = None;
        advance_clock(&mut editor, 25.0, 100, now + Duration::from_secs(1));
        advance_clock(&mut editor, 25.0, 100, now + Duration::from_millis(1040));
        assert_eq!(editor.frame, 100);
        assert!(!editor.playing);
    }

    #[test]
    fn audio_master_clock_overrides_the_wall_clock_and_still_stops_at_the_end() {
        use crate::ui::session::SessionEditor;
        use std::time::Duration;
        let now = Instant::now();
        let mut editor = SessionEditor::default();
        editor.playing = true;
        advance_clock(&mut editor, 30.0, 100, now);
        // A second of wall time passes, but the device has played 12 frames.
        editor.audio_frame = Some(12);
        advance_clock(&mut editor, 30.0, 100, now + Duration::from_secs(1));
        assert_eq!((editor.frame, editor.fractional), (12, 0.0));
        assert!(editor.audio_frame.is_none(), "consumed each frame");
        // Without audio the wall clock takes over from where audio left it.
        advance_clock(&mut editor, 30.0, 100, now + Duration::from_millis(1100));
        assert_eq!(editor.frame, 15);
        // Audio reaching the end stops playback like the wall clock does.
        editor.audio_frame = Some(140);
        advance_clock(&mut editor, 30.0, 100, now + Duration::from_millis(1200));
        assert_eq!(editor.frame, 100);
        assert!(!editor.playing && editor.seek_requested);
    }

    #[test]
    fn paused_clock_does_not_accumulate_elapsed_time() {
        use crate::ui::session::SessionEditor;
        use std::time::Duration;
        let now = Instant::now();
        let mut editor = SessionEditor::default();
        advance_clock(&mut editor, 30.0, 300, now);
        advance_clock(&mut editor, 30.0, 300, now + Duration::from_secs(30));
        assert_eq!(editor.frame, 0);
        editor.playing = true;
        editor.last_tick = None;
        advance_clock(&mut editor, 30.0, 300, now + Duration::from_secs(31));
        assert_eq!(editor.frame, 0);
        advance_clock(&mut editor, 30.0, 300, now + Duration::from_secs(32));
        assert_eq!(editor.frame, 30);
    }

    #[test]
    fn release_restores_bypasses_and_rearm_requests_fresh_launches() {
        let mut editor = crate::ui::session::SessionEditor::default();
        let mut bypassed = [true, false, true, false];
        let mut transports = [virtual_media::DeckTransport::default(); 4];
        editor.armed = true;
        assert!(sync_ownership(&mut editor, &mut bypassed, &mut transports));
        assert!(editor.seek_requested);
        assert!(!sync_ownership(&mut editor, &mut bypassed, &mut transports));
        bypassed = [false, true, false, true];
        editor.active = [Some(1); 4];
        editor.loaded = [Some(2); 4];
        editor.last_scrub = Some(Instant::now());
        editor.armed = false;
        assert!(!sync_ownership(&mut editor, &mut bypassed, &mut transports));
        assert_eq!(bypassed, [true, false, true, false]);
        assert!(transports.iter().all(|transport| !transport.playing));
        assert_eq!(editor.active, [None; 4]);
        assert_eq!(editor.loaded, [None; 4]);
        assert!(editor.last_scrub.is_none());
        editor.seek_requested = false;
        editor.armed = true;
        assert!(sync_ownership(&mut editor, &mut bypassed, &mut transports));
        assert!(editor.seek_requested);
        assert_eq!(editor.saved_bypass, Some([true, false, true, false]));
    }

    #[test]
    fn timeline_decisions_drive_real_decoders_at_nonzero_source_positions() {
        use std::time::Duration;
        use virtual_core::MediaTime;
        use virtual_media::{
            DeckDecoder, DiscontinuityPolicy, FrameScheduler, FrameSelection, VideoFramePayload,
            probe_movie,
        };
        let dir =
            std::env::temp_dir().join(format!("virtual-sequence-decoder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::new();
        for color in ["red", "blue"] {
            let path = dir.join(format!("{color}.mp4"));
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
                .arg(format!("color=c={color}:size=64x64:rate=30:duration=3"))
                .args(["-an", "-c:v", "mpeg4"])
                .arg(&path)
                .status()
                .expect("FFmpeg CLI");
            assert!(status.success());
            paths.push(path);
        }
        let decoder = DeckDecoder::spawn(4);
        let mut loaded = None;
        let mut active = None;
        let mut generation = 0;
        for (clip, path, target, previous_position, expected_blue) in [
            (clip(1, 1, 0, 30), &paths[0], 1, 0.0, false),
            (clip(2, 1, 30, 60), &paths[0], 2, 1.0, false),
            (clip(3, 2, 60, 30), &paths[1], 1, 2.0, true),
        ] {
            let movie = probe_movie(path).unwrap();
            let action = track_action(TrackContext {
                clip: Some(&clip),
                media: MediaState::Ready {
                    on_deck: loaded == Some(clip.asset),
                },
                loaded,
                active,
                current_position: previous_position,
                target_position: target as f64,
                fps: 30.0,
                seek_requested: false,
                transport_changed: false,
            });
            assert_eq!(
                action,
                TrackAction::Play {
                    launch: loaded != Some(clip.asset),
                    seek: true
                }
            );
            generation += 1;
            let time = MediaTime::new(target, 1).unwrap();
            decoder.load_indexed(
                path.clone(),
                movie.decode_path,
                generation,
                Some(time),
                movie.keyframes.nearest_preceding(time),
            );
            let frame = loop {
                let frame = decoder
                    .recv_frame_timeout(Duration::from_secs(5))
                    .expect("decoded frame");
                if frame.generation == generation {
                    break frame;
                }
            };
            assert_eq!(frame.pts, time);
            let VideoFramePayload::Rgba8(ref pixels) = frame.payload else {
                panic!("expected RGBA")
            };
            assert_eq!(pixels.data[2] > pixels.data[0], expected_blue);
            let mut scheduler =
                FrameScheduler::new(4, generation, DiscontinuityPolicy::Blank).unwrap();
            scheduler.enqueue(frame).unwrap();
            assert!(matches!(
                scheduler.select(time),
                FrameSelection::Advanced(_)
            ));
            loaded = Some(clip.asset);
            active = Some(clip.id);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn retimed_and_reversed_clips_map_to_source_and_pick_a_deck_mode() {
        let mut take = clip(1, 1, 100, 30);
        // Double speed: 15 frames in, the deck is 30 source frames on.
        take.speed = 200;
        assert_eq!(source_span(&take, 115, 30.0, false), (2.0, 1.0, 3.0));
        assert_eq!(deck_rate(1.0, 200, false), Some(2.0));
        // L doubles on top of the clip's own speed; past 4× the deck is stepped.
        assert_eq!(deck_rate(2.0, 200, false), Some(4.0));
        assert_eq!(deck_rate(4.0, 200, false), None);
        // Reversed: the first frame shows the end of the range, and decks
        // cannot run backwards, so it is stepped…
        take.speed = -100;
        assert_eq!(source_span(&take, 100, 30.0, false).0, 59.0 / 30.0);
        assert_eq!(source_span(&take, 129, 30.0, false).0, 1.0);
        assert_eq!(deck_rate(1.0, -100, false), None);
        // …unless the shuttle is in reverse too, which runs it forward.
        assert_eq!(deck_rate(-1.0, -100, false), Some(1.0));
        assert_eq!(deck_rate(-1.0, 100, false), None);
        // Slow motion below a quarter speed is stepped; stills never are.
        assert_eq!(deck_rate(1.0, 10, false), None);
        assert_eq!(deck_rate(1.0, 25, false), Some(0.25));
        assert_eq!(deck_rate(-2.0, -100, true), Some(2.0));
    }

    #[test]
    fn stills_hold_from_zero_and_movies_follow_their_source_in() {
        let take = clip(1, 1, 100, 30);
        assert_eq!(source_span(&take, 115, 30.0, false), (1.5, 1.0, 2.0));
        // Before the clip starts the deck parks on its first source frame.
        assert_eq!(source_span(&take, 0, 30.0, false).0, 1.0);
        assert_eq!(source_span(&take, 115, 30.0, true), (0.0, 0.0, 1.0));
    }

    #[test]
    fn folder_imports_take_media_files_only() {
        assert!(is_media(Path::new("/show/Take 1.MOV")));
        assert!(is_media(Path::new("still.jpeg")));
        assert!(!is_media(Path::new("notes.txt")));
        assert!(!is_media(Path::new("mov")));
        assert!(folder_media(Path::new("/nonexistent/virtual-folder-test")).is_err());
    }
}
