//! Sequence playback uses the existing generation-safe deck launch/seek path.
use crate::State;
use std::path::{Path, PathBuf};
use std::time::Instant;
use virtual_media::{DeckId, DeckState, EndMode};
use virtual_session::{CommandOperation, CommandOrigin};

impl State {
    pub(crate) fn process_sequence(&mut self, now: Instant) {
        let editor = &mut self.ui.session_editor;
        let fps = self.ui.sequence.fps;
        let elapsed = editor.last_tick.replace(now).map_or(0.0, |last| {
            now.saturating_duration_since(last).as_secs_f64()
        });
        if editor.playing {
            // J/K/L shuttle: the planning clock runs at a signed rate.
            let frames = elapsed * f64::from(fps) * editor.shuttle + editor.fractional;
            let whole = frames.trunc();
            let target = editor.frame as i64 + whole as i64;
            editor.frame = target.max(0) as u64;
            editor.fractional = frames - whole;
            let end = self.ui.sequence.duration();
            if editor.shuttle > 0.0 && editor.frame >= end {
                editor.frame = end;
                editor.playing = false;
            } else if editor.shuttle < 0.0 && target <= 0 {
                editor.playing = false;
            }
            if !editor.playing {
                editor.shuttle = 1.0;
                editor.fractional = 0.0;
            }
        }
        if !editor.armed {
            if let Some(saved) = editor.saved_bypass.take() {
                self.ui.bypassed = saved;
                // Release ownership without starting paused layers unexpectedly.
                for transport in &mut self.transports {
                    transport.playing = false;
                }
            }
            editor.active = [None; 4];
            editor.loaded = [None; 4];
            editor.was_playing = false;
            return;
        }
        if editor.saved_bypass.is_none() {
            editor.saved_bypass = Some(self.ui.bypassed);
            self.launches = Default::default();
            editor.loaded = [None; 4];
            editor.seek_requested = true;
        }
        let frame = editor.frame;
        // Decks only run forward: reverse shuttle holds them paused and scrubs
        // with throttled seeks instead.
        let reverse = editor.playing && editor.shuttle < 0.0;
        let scrub = reverse
            && editor.last_scrub.is_none_or(|last| {
                now.saturating_duration_since(last) >= std::time::Duration::from_millis(80)
            });
        if scrub {
            editor.last_scrub = Some(now);
        }
        let speed = editor.shuttle.clamp(0.25, 4.0) as f32;
        let playing = editor.playing && !reverse;
        let seek = std::mem::take(&mut editor.seek_requested) || scrub;
        let transport_changed = playing != editor.was_playing;
        editor.was_playing = playing;
        let desired: [Option<virtual_core::sequence::SequenceClip>; 4] =
            std::array::from_fn(|i| self.ui.sequence.playable_at(i as u8, frame).cloned());
        for (i, clip) in desired.into_iter().enumerate() {
            let deck = DeckId::ALL[i];
            let Some(clip) = clip else {
                self.ui.bypassed[i] = true;
                self.transports[i].playing = false;
                self.ui.session_editor.active[i] = None;
                continue;
            };
            let position =
                (clip.source_in + frame.saturating_sub(clip.start)) as f64 / f64::from(fps);
            let source_in = clip.source_in as f64 / f64::from(fps);
            let source_end = (clip.source_in + clip.duration) as f64 / f64::from(fps);
            // Any track can play any pool asset; the track only picks the deck.
            let movie = self
                .ui
                .media_pool
                .get(clip.asset)
                .and_then(|asset| asset.movie.clone())
                .filter(|movie| {
                    movie
                        .duration
                        .is_none_or(|d| source_end <= d.as_seconds() + 1.0 / f64::from(fps))
                });
            let Some(movie) = movie else {
                self.ui.bypassed[i] = true;
                self.transports[i].playing = false;
                self.ui.session_editor.active[i] = None;
                self.ui.session_editor.status = format!(
                    "V{}: \"{}\" has offline, unreadable or too-short media",
                    i + 1,
                    clip.name
                );
                continue;
            };
            // Relaunch only when the deck holds different media. Cuts within
            // one asset keep the decoder running and seek only if they jump.
            let on_deck = matches!(
                &self.mixer.deck(deck).state,
                DeckState::Ready(loaded) if loaded.path == movie.path
            );
            let relaunch = self.ui.session_editor.loaded[i] != Some(clip.asset) || !on_deck;
            let cut = self.ui.session_editor.active[i] != Some(clip.id);
            let jumped =
                cut && (self.transports[i].position - position).abs() > 1.5 / f64::from(fps);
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
            if relaunch || seek || transport_changed || jumped {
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
        for (id, path) in self.ui.media_pool.take_unrequested() {
            self.pool_worker.submit(id, path, self.project_epoch);
        }
        while let Some(probe) = self.pool_worker.try_recv() {
            if probe.epoch != self.project_epoch
                || !self
                    .ui
                    .media_pool
                    .complete(probe.id, &probe.path, probe.metadata)
            {
                continue;
            }
            if let (Some(thumbnail), Some(asset)) =
                (probe.thumbnail, self.ui.media_pool.get_mut(probe.id))
            {
                let [width, height] = thumbnail.extent;
                asset.poster = Some(self.egui_state.egui_ctx().load_texture(
                    format!("pool-poster-{}", probe.id),
                    egui::ColorImage::from_rgba_unmultiplied(
                        [width as usize, height as usize],
                        &thumbnail.rgba,
                    ),
                    egui::TextureOptions::LINEAR,
                ));
            }
            self.window.request_redraw();
        }
    }

    /// Add a dropped or chosen file (or a folder's files) to the media pool.
    pub(crate) fn import_pool_path(&mut self, path: PathBuf) {
        let path = path.canonicalize().unwrap_or(path);
        let mut files = if path.is_dir() {
            std::fs::read_dir(&path)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.path())
                        .filter(|file| file.is_file() && is_media(file))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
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
        let Some(path) = rfd::FileDialog::new()
            .set_file_name("show.otio")
            .add_filter("OpenTimelineIO", &["otio"])
            .save_file()
        else {
            return;
        };
        let sources: Vec<_> = self
            .ui
            .sequence
            .clips
            .iter()
            .filter_map(|clip| {
                self.ui
                    .media_pool
                    .get(clip.asset)
                    .filter(|asset| !asset.offline())
                    .map(|asset| (clip.id, asset.path.clone()))
            })
            .collect();
        if sources.len() != self.ui.sequence.clips.len() {
            self.ui.session_editor.status =
                "Export needs online media for every timeline clip; relink the offline ones".into();
            return;
        }
        let sequence = self.ui.sequence.clone();
        // Bounded timeline export never writes on the render thread.
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if self.sequence_export.is_some() {
            self.ui.session_editor.status = "A timeline export is already running".into();
            return;
        }
        std::thread::spawn(move || {
            let result =
                virtual_io::export_sequence_otio(&path, &sequence, &sources).map(|()| path);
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

const MEDIA_EXTENSIONS: [&str; 10] = [
    "mov", "mp4", "m4v", "mkv", "avi", "webm", "mxf", "png", "jpg", "jpeg",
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

fn media_dialog() -> rfd::FileDialog {
    rfd::FileDialog::new().add_filter("Video and still media", &MEDIA_EXTENSIONS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_imports_take_media_files_only() {
        assert!(is_media(Path::new("/show/Take 1.MOV")));
        assert!(is_media(Path::new("still.jpeg")));
        assert!(!is_media(Path::new("notes.txt")));
        assert!(!is_media(Path::new("mov")));
    }
}
