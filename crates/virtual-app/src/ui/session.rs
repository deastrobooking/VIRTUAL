//! Planned-show workspace: edit tools, bounded history and frame-based tracks.
use super::{UiAction, UiState};
use crate::pool::MediaPool;
use std::time::Instant;
use virtual_core::sequence::{
    Edge, MAX_SEQUENCE_CLIPS, MAX_SEQUENCE_MARKERS, SequenceClip, SequenceMarker, ShowSequence,
    timecode,
};
use virtual_media::{ClipAddress, ClipBank, DeckId};

const HEADER: f32 = 132.0;
const RULER: f32 = 34.0;
const ROW: f32 = 48.0;
const EDGE_GRAB: f32 = 7.0;
const SNAP_PIXELS: f32 = 8.0;
const MIN_ZOOM: f32 = 2.0;
const MAX_ZOOM: f32 = 600.0;
const UNDO_STEPS: usize = 64;
const NOT_EDITABLE: &str = "Pause playback and release the timeline before editing";

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) enum TimelineTool {
    #[default]
    Selection,
    Ripple,
    Roll,
    Razor,
    Slip,
    Slide,
}

impl TimelineTool {
    const ALL: [(Self, &'static str, &'static str); 6] = [
        (
            Self::Selection,
            "Selection (V)",
            "Drag a clip to move it. Drag an edge to trim, leaving or filling a gap.",
        ),
        (
            Self::Ripple,
            "Ripple (R)",
            "Drag an edge to trim; later clips follow so no gap opens.",
        ),
        (
            Self::Roll,
            "Roll (N)",
            "Drag a cut between two clips; one grows as the other shrinks.",
        ),
        (
            Self::Razor,
            "Razor (C)",
            "Click a clip to cut it. Shift-click cuts every unlocked track.",
        ),
        (
            Self::Slip,
            "Slip (Y)",
            "Drag a clip to change which source frames it shows, without moving it.",
        ),
        (
            Self::Slide,
            "Slide (U)",
            "Drag a clip between its neighbours; they trim to make room.",
        ),
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DragKind {
    Move,
    Trim(Edge),
    Ripple(Edge),
    Roll(Edge),
    Slip,
    Slide,
}

/// A pointer edit in progress. `base` is the arrangement when it began;
/// every frame re-applies the whole gesture to it, so a drag never drifts.
struct Drag {
    kind: DragKind,
    id: u64,
    origin_frame: f64,
    /// Track under the pointer when the drag began; moves carry clips across tracks.
    origin_track: i8,
    base: ShowSequence,
    preview: Option<ShowSequence>,
    delta: i64,
    tracks: i8,
}

/// Every timeline edit, shared by buttons, menus and the keyboard.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Command {
    Undo,
    Redo,
    /// Cut selected clips under the playhead, or every unlocked track.
    Split,
    SplitAll,
    RazorAt {
        id: u64,
        frame: u64,
        all_tracks: bool,
    },
    Delete,
    RippleDelete,
    TrimHead,
    TrimTail,
    RippleTrimPrevious,
    RippleTrimNext,
    Lift,
    Extract,
    MarkIn,
    MarkOut,
    MarkClip,
    ClearIn,
    ClearOut,
    ClearMarks,
    ToggleEnabled,
    Copy,
    Cut,
    Paste {
        insert: bool,
    },
    SelectAll,
    Deselect,
    AddMarker,
    DeleteMarker(usize),
    CloseGap {
        track: u8,
        frame: u64,
    },
    Nudge(i64),
    /// Move the selection up or down a track.
    NudgeTrack(i8),
    Insert(SequenceClip),
    Overwrite(SequenceClip),
}

pub(crate) struct SessionEditor {
    pub frame: u64,
    pub playing: bool,
    /// Signed playback rate of the planning clock: J/K/L shuttle.
    pub shuttle: f64,
    pub armed: bool,
    pub seek_requested: bool,
    pub last_tick: Option<Instant>,
    pub last_scrub: Option<Instant>,
    pub fractional: f64,
    pub active: [Option<u64>; 4],
    /// Pool asset each deck was last launched with by the timeline.
    pub loaded: [Option<u64>; 4],
    pub saved_bypass: Option<[bool; 4]>,
    pub was_playing: bool,
    pub selection: Vec<u64>,
    zoom: f32,
    snap: bool,
    /// Ripple edits move every unlocked track instead of one.
    sync: bool,
    tool: TimelineTool,
    /// Track that Insert and Overwrite place the source on.
    target: u8,
    marker_name: String,
    undo: Vec<ShowSequence>,
    redo: Vec<ShowSequence>,
    pub status: String,
    drag: Option<Drag>,
    scrubbing: bool,
    clipboard: Vec<SequenceClip>,
    /// A source edit requested from the keyboard; `true` inserts.
    source_edit: Option<bool>,
    fit_requested: bool,
    reveal_playhead: bool,
    context: Option<(u8, u64)>,
    /// Where the lanes were last drawn, so tests can aim a pointer at them.
    #[cfg(test)]
    lanes: Option<egui::Rect>,
}

impl Default for SessionEditor {
    fn default() -> Self {
        Self {
            frame: 0,
            playing: false,
            shuttle: 1.0,
            armed: false,
            seek_requested: false,
            last_tick: None,
            last_scrub: None,
            fractional: 0.0,
            active: [None; 4],
            loaded: [None; 4],
            saved_bypass: None,
            was_playing: false,
            selection: Vec::new(),
            zoom: 70.0,
            snap: true,
            sync: false,
            tool: TimelineTool::Selection,
            target: 0,
            marker_name: "Cue".into(),
            undo: Vec::new(),
            redo: Vec::new(),
            status: String::new(),
            drag: None,
            scrubbing: false,
            clipboard: Vec::new(),
            source_edit: None,
            fit_requested: false,
            reveal_playhead: false,
            context: None,
            #[cfg(test)]
            lanes: None,
        }
    }
}

/// What a successful edit does to the editor once it is committed.
#[derive(Default)]
struct After {
    select: Option<Vec<u64>>,
    frame: Option<u64>,
}

fn limit(fps: u32) -> u64 {
    u64::from(fps) * 21_600
}

impl SessionEditor {
    fn can_edit(&self) -> bool {
        !self.armed && !self.playing
    }

    fn commit(&mut self, sequence: &mut ShowSequence, next: ShowSequence) -> bool {
        if next == *sequence {
            return false;
        }
        if let Err(error) = next.validate() {
            self.status = error.into();
            return false;
        }
        if self.undo.len() == UNDO_STEPS {
            self.undo.remove(0);
        }
        self.undo.push(sequence.clone());
        self.redo.clear();
        *sequence = next;
        self.seek_requested = true;
        self.status.clear();
        true
    }

    /// Swap in a history snapshot. Track lock/mute and the name are not edits.
    fn restore(sequence: &mut ShowSequence, mut snapshot: ShowSequence) -> ShowSequence {
        snapshot.tracks = sequence.tracks;
        snapshot.name = sequence.name.clone();
        std::mem::replace(sequence, snapshot)
    }

    fn go(&mut self, frame: u64, fps: u32) {
        self.frame = frame.min(limit(fps));
        self.fractional = 0.0;
        self.seek_requested = true;
        self.reveal_playhead = true;
    }

    fn toggle_play(&mut self, sequence: &ShowSequence) {
        self.shuttle = 1.0;
        if !self.playing && self.frame >= sequence.duration() {
            self.go(0, sequence.fps);
        }
        self.playing = !self.playing;
        self.last_tick = None;
        self.seek_requested = true;
    }

    fn stop(&mut self) {
        self.playing = false;
        self.shuttle = 1.0;
        self.seek_requested = true;
    }

    /// J/L: start in a direction, or double the speed when already going that way.
    fn shuttle(&mut self, direction: f64, sequence: &ShowSequence) {
        self.shuttle = if self.playing && self.shuttle.signum() == direction {
            (self.shuttle * 2.0).clamp(-4.0, 4.0)
        } else {
            direction
        };
        if direction > 0.0 && self.frame >= sequence.duration() {
            self.go(0, sequence.fps);
        }
        self.playing = true;
        self.last_tick = None;
        self.seek_requested = true;
    }

    /// Selected clips, or the topmost clip under the playhead.
    fn targets(&self, sequence: &ShowSequence) -> Vec<u64> {
        if !self.selection.is_empty() {
            return self.selection.clone();
        }
        (0..4)
            .rev()
            .find_map(|track| sequence.at(track, self.frame))
            .map(|clip| vec![clip.id])
            .unwrap_or_default()
    }

    fn copy(&mut self, sequence: &ShowSequence) -> bool {
        let clips: Vec<_> = sequence
            .clips
            .iter()
            .filter(|clip| self.selection.contains(&clip.id))
            .cloned()
            .collect();
        if clips.is_empty() {
            self.status = "Select a clip to copy".into();
            return false;
        }
        self.status = format!("Copied {} clip(s)", clips.len());
        self.clipboard = clips;
        true
    }

    pub(crate) fn run(&mut self, sequence: &mut ShowSequence, command: Command) {
        let frame = self.frame;
        // Marks, selection and the clipboard never restructure the edit, so
        // they stay available during playback and are not undo steps.
        match command {
            Command::MarkIn => {
                sequence.mark_in = Some(frame);
                if sequence.mark_out.is_some_and(|out| out <= frame) {
                    sequence.mark_out = None;
                }
                return;
            }
            Command::MarkOut => {
                if frame == 0 {
                    self.status = "Out must be after the sequence start".into();
                    return;
                }
                sequence.mark_out = Some(frame);
                if sequence.mark_in.is_some_and(|start| start >= frame) {
                    sequence.mark_in = None;
                }
                return;
            }
            Command::MarkClip => {
                let ids = self.targets(sequence);
                let clips = || sequence.clips.iter().filter(|c| ids.contains(&c.id));
                if let (Some(start), Some(end)) = (
                    clips().map(|c| c.start).min(),
                    clips().map(SequenceClip::end).max(),
                ) {
                    sequence.mark_in = Some(start);
                    sequence.mark_out = Some(end);
                }
                return;
            }
            Command::ClearIn => {
                sequence.mark_in = None;
                return;
            }
            Command::ClearOut => {
                sequence.mark_out = None;
                return;
            }
            Command::ClearMarks => {
                sequence.mark_in = None;
                sequence.mark_out = None;
                return;
            }
            Command::SelectAll => {
                self.selection = sequence
                    .clips
                    .iter()
                    .filter(|clip| !sequence.locked(clip.track))
                    .map(|clip| clip.id)
                    .collect();
                return;
            }
            Command::Deselect => {
                self.selection.clear();
                return;
            }
            Command::Copy => {
                self.copy(sequence);
                return;
            }
            // Cue markers can be dropped on the fly; that one is not undoable.
            Command::AddMarker if !self.can_edit() => {
                if sequence.markers.len() < MAX_SEQUENCE_MARKERS
                    && sequence.markers.iter().all(|m| m.frame != frame)
                {
                    sequence.markers.push(SequenceMarker {
                        frame,
                        name: self.marker_name.chars().take(128).collect(),
                    });
                }
                return;
            }
            _ => {}
        }
        if !self.can_edit() {
            self.status = NOT_EDITABLE.into();
            return;
        }
        match command {
            Command::Undo => {
                if let Some(snapshot) = self.undo.pop() {
                    self.redo.push(Self::restore(sequence, snapshot));
                }
            }
            Command::Redo => {
                if let Some(snapshot) = self.redo.pop() {
                    self.undo.push(Self::restore(sequence, snapshot));
                }
            }
            command => {
                let mut next = sequence.clone();
                match self.edit(&mut next, command) {
                    Ok(after) => {
                        if self.commit(sequence, next) {
                            if let Some(select) = after.select {
                                self.selection = select;
                            }
                            if let Some(frame) = after.frame {
                                self.go(frame, sequence.fps);
                            }
                        }
                    }
                    Err(message) => self.status = message.into(),
                }
            }
        }
        self.selection
            .retain(|id| sequence.clips.iter().any(|clip| clip.id == *id));
        self.seek_requested = true;
    }

    /// Apply one structural edit to a working copy.
    fn edit(&mut self, next: &mut ShowSequence, command: Command) -> Result<After, &'static str> {
        let frame = self.frame;
        let selection = self.selection.clone();
        let none = &|_: &SequenceClip| None;
        let mut after = After::default();
        let done = |changed: bool, message: &'static str| changed.then_some(()).ok_or(message);
        let inserting = matches!(command, Command::Insert(_));
        match command {
            Command::Split | Command::SplitAll => {
                let mut cut = false;
                if command == Command::Split {
                    for id in &selection {
                        cut |= next.split(*id, frame);
                    }
                }
                if !cut {
                    for track in 0..4 {
                        cut |= next.split_track_at(track, frame);
                    }
                }
                done(cut, "No unlocked clip crosses the playhead")?;
            }
            Command::RazorAt {
                id,
                frame,
                all_tracks,
            } => {
                let mut cut = false;
                if all_tracks {
                    for track in 0..4 {
                        cut |= next.split_track_at(track, frame);
                    }
                } else {
                    cut = next.split(id, frame);
                }
                done(cut, "Cut must be inside an unlocked clip")?;
            }
            Command::Delete | Command::Cut => {
                if command == Command::Cut && !self.copy(next) {
                    return Err("Select a clip to cut");
                }
                let locked = next.tracks;
                next.clips.retain(|clip| {
                    !selection.contains(&clip.id) || locked[usize::from(clip.track.min(3))].locked
                });
            }
            Command::RippleDelete => {
                // Latest first, so earlier removals do not move later targets.
                let mut clips: Vec<_> = next
                    .clips
                    .iter()
                    .filter(|clip| selection.contains(&clip.id))
                    .map(|clip| (clip.start, clip.id))
                    .collect();
                clips.sort_unstable_by(|a, b| b.cmp(a));
                let mut removed = false;
                for (_, id) in clips {
                    removed |= next.ripple_delete(id, self.sync);
                }
                done(removed, "Select an unlocked clip to ripple delete")?;
            }
            Command::TrimHead | Command::TrimTail => {
                let mut trimmed = false;
                for id in self.targets(next) {
                    trimmed |= next.trim_at(id, frame, command == Command::TrimHead);
                }
                done(trimmed, "Park the playhead inside an unlocked clip to trim")?;
            }
            Command::RippleTrimPrevious | Command::RippleTrimNext => {
                let previous = command == Command::RippleTrimPrevious;
                if self.sync {
                    // All tracks move together: remove the span up to the edit point.
                    let edit = next.edit_point(frame, !previous);
                    let (start, end) = if previous {
                        (edit.unwrap_or(0), frame)
                    } else {
                        (frame, edit.ok_or("No edit point after the playhead")?)
                    };
                    done(next.extract(start, end), "Nothing to trim at the playhead")?;
                    after.frame = Some(start);
                } else {
                    let under: Vec<_> = (0..4)
                        .filter_map(|track| next.at(track, frame))
                        .filter(|clip| selection.is_empty() || selection.contains(&clip.id))
                        .map(|clip| (clip.id, clip.start, clip.end()))
                        .collect();
                    let mut trimmed = false;
                    for (id, start, end) in under {
                        let delta = if previous {
                            next.ripple_trim(id, Edge::Head, (frame - start) as i64, none, false)
                        } else {
                            next.ripple_trim(id, Edge::Tail, -((end - frame) as i64), none, false)
                        };
                        trimmed |= delta != 0;
                        if previous && delta != 0 {
                            after.frame = Some(after.frame.map_or(start, |f| f.min(start)));
                        }
                    }
                    done(trimmed, "Park the playhead inside an unlocked clip to trim")?;
                }
            }
            Command::Lift | Command::Extract => {
                let (start, end) = next
                    .marked_range()
                    .ok_or("Mark an In/Out range first (I and O)")?;
                if command == Command::Lift {
                    done(next.lift(start, end), "Nothing to lift in the marked range")?;
                } else {
                    done(
                        next.extract(start, end),
                        "Nothing to extract in the marked range",
                    )?;
                    next.mark_in = None;
                    next.mark_out = None;
                }
                after.frame = Some(start);
            }
            Command::ToggleEnabled => {
                let ids = self.targets(next);
                let locked = next.tracks;
                let enable = next
                    .clips
                    .iter()
                    .find(|clip| ids.contains(&clip.id))
                    .is_some_and(|clip| !clip.enabled);
                for clip in &mut next.clips {
                    if ids.contains(&clip.id) && !locked[usize::from(clip.track.min(3))].locked {
                        clip.enabled = enable;
                    }
                }
            }
            Command::Paste { insert } => {
                let mut clips = self.clipboard.clone();
                clips.sort_by_key(|clip| clip.start);
                let first = clips.first().ok_or("Nothing to paste")?.start;
                let span = clips.iter().map(SequenceClip::end).max().unwrap_or(first) - first;
                if clips.iter().any(|clip| next.locked(clip.track)) {
                    return Err("A destination track is locked");
                }
                if insert {
                    for track in 0..4 {
                        if self.sync || clips.iter().any(|clip| clip.track == track) {
                            next.split_track_at(track, frame);
                            if !self.sync {
                                next.shift_from(Some(track), frame, span as i64);
                            }
                        }
                    }
                    if self.sync {
                        next.shift_from(None, frame, span as i64);
                    }
                }
                let mut pasted = Vec::new();
                for mut clip in clips {
                    clip.start = frame + (clip.start - first);
                    // Room is already open for an insert, so both paths just place.
                    pasted.push(
                        next.overwrite_edit(clip)
                            .ok_or("Sequence capacity exceeded")?,
                    );
                }
                after.select = Some(pasted);
                after.frame = Some(frame + span);
            }
            Command::AddMarker => {
                if next.markers.len() >= MAX_SEQUENCE_MARKERS {
                    return Err("Marker capacity exceeded");
                }
                if next.markers.iter().any(|marker| marker.frame == frame) {
                    return Err("A marker already sits on this frame");
                }
                next.markers.push(SequenceMarker {
                    frame,
                    name: self.marker_name.chars().take(128).collect(),
                });
            }
            Command::DeleteMarker(index) => {
                if index < next.markers.len() {
                    next.markers.remove(index);
                }
            }
            Command::CloseGap { track, frame } => {
                done(
                    next.close_gap(track, frame),
                    "No closable gap here (empty space before a clip on an unlocked track)",
                )?;
            }
            Command::Nudge(delta) => {
                done(
                    next.move_clips(&selection, delta, 0).0 != 0,
                    "Select an unlocked clip to nudge",
                )?;
            }
            Command::NudgeTrack(tracks) => {
                done(
                    next.move_clips(&selection, 0, tracks).1 != 0,
                    "No unlocked track to move the selection to",
                )?;
            }
            Command::Insert(clip) | Command::Overwrite(clip) => {
                let end = clip.end();
                let placed = if inserting {
                    next.insert_edit(clip, self.sync)
                } else {
                    next.overwrite_edit(clip)
                };
                let id = placed.ok_or("Destination track is locked or the sequence is full")?;
                after.select = Some(vec![id]);
                after.frame = Some(end);
            }
            _ => {}
        }
        Ok(after)
    }
}

/// Build a timeline clip from the selected pool asset and its In/Out range.
/// Sequence marks give three-point editing: In places it, In+Out caps its length.
fn source_clip(
    sequence: &ShowSequence,
    frame: u64,
    track: u8,
    pool: &MediaPool,
) -> Result<SequenceClip, &'static str> {
    let asset = pool
        .selected_asset()
        .ok_or("Select a source in Project media first")?;
    if asset.offline() {
        return Err("This media is offline. Relink it before editing with it.");
    }
    if asset.movie.is_none() {
        return Err(if asset.error.is_some() {
            "This media could not be read. Relink it to a playable file."
        } else {
            "This media is still loading. Try again in a moment."
        });
    }
    let fps = f64::from(sequence.fps);
    let (source_in, source_out) = asset.range();
    let mut duration = ((source_out - source_in) * fps).round().max(1.0) as u64;
    if let (Some(start), Some(end)) = (sequence.mark_in, sequence.mark_out) {
        duration = duration.min(end.saturating_sub(start).max(1));
    }
    Ok(SequenceClip {
        id: 0,
        track: track.min(3),
        asset: asset.id,
        legacy_slot: None,
        name: asset.name.chars().take(128).collect(),
        start: sequence.mark_in.unwrap_or(frame),
        duration,
        source_in: (source_in * fps).round() as u64,
        linked_audio: false,
        enabled: true,
    })
}

/// Pull a dragged edge onto a nearby edit point, marker, mark or the playhead.
fn snap_delta(delta: i64, references: &[u64], targets: &[u64], reach: i64) -> i64 {
    let mut best: Option<(i64, i64)> = None;
    for reference in references {
        let moved = *reference as i64 + delta;
        for target in targets {
            let offset = *target as i64 - moved;
            if offset.abs() <= reach && best.is_none_or(|(distance, _)| offset.abs() < distance) {
                best = Some((offset.abs(), delta + offset));
            }
        }
    }
    best.map_or(delta, |(_, snapped)| snapped)
}

fn signed_timecode(delta: i64, fps: u32) -> String {
    format!(
        "{}{}",
        if delta < 0 { "−" } else { "+" },
        timecode(delta.unsigned_abs(), fps)
    )
}

fn ruler_step(zoom: f32) -> u64 {
    [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 1800, 3600]
        .into_iter()
        .find(|seconds| *seconds as f32 * zoom >= 90.0)
        .unwrap_or(3600)
}

pub(super) fn draw(ui: &mut egui::Ui, state: &mut UiState, actions: &mut Vec<UiAction>) {
    let palette = state.theme.palette();
    let pool = &state.media_pool;
    let seq = &mut state.sequence;
    let ed = &mut state.session_editor;
    let fps = seq.fps;
    let mut commands: Vec<Command> = Vec::new();

    ui.horizontal_wrapped(|ui| {
        ui.strong("TIMELINE");
        ui.add(
            egui::TextEdit::singleline(&mut seq.name)
                .char_limit(128)
                .desired_width(140.0),
        );
        ui.monospace(timecode(ed.frame, fps));
        if ui
            .button("|◀")
            .on_hover_text("Go to start (Home)")
            .clicked()
        {
            ed.go(0, fps);
        }
        if ui
            .button("◀ Edit")
            .on_hover_text("Previous edit point (Up)")
            .clicked()
            && let Some(frame) = seq.edit_point(ed.frame, false)
        {
            ed.go(frame, fps);
        }
        if ui
            .button("◀◀")
            .on_hover_text("Shuttle reverse; press again to go faster (J)")
            .clicked()
        {
            ed.shuttle(-1.0, seq);
        }
        if ui
            .button(if ed.playing { "Pause" } else { "Play" })
            .on_hover_text("Play / pause (Space). K stops.")
            .clicked()
        {
            ed.toggle_play(seq);
        }
        if ui
            .button("▶▶")
            .on_hover_text("Shuttle forward; press again to go faster (L)")
            .clicked()
        {
            ed.shuttle(1.0, seq);
        }
        if ui
            .button("Edit ▶")
            .on_hover_text("Next edit point (Down)")
            .clicked()
            && let Some(frame) = seq.edit_point(ed.frame, true)
        {
            ed.go(frame, fps);
        }
        if ui.button("▶|").on_hover_text("Go to end (End)").clicked() {
            ed.go(seq.duration(), fps);
        }
        if ed.playing && ed.shuttle != 1.0 {
            ui.colored_label(palette.accent, format!("{:+.0}×", ed.shuttle));
        }
        ui.separator();
        if ui.checkbox(&mut ed.armed, "Drive live Program").changed() {
            ed.seek_requested = true;
        }
        if ui.button("Save project").clicked() {
            actions.push(UiAction::SaveProject);
        }
        if ui.button("Export timeline…").clicked() {
            actions.push(UiAction::ExportSequence);
        }
    });

    ui.horizontal_wrapped(|ui| {
        for (tool, label, hint) in TimelineTool::ALL {
            ui.selectable_value(&mut ed.tool, tool, label)
                .on_hover_text(hint);
        }
        ui.separator();
        ui.checkbox(&mut ed.snap, "Snap (S)")
            .on_hover_text("Dragged clips and edges snap to edit points, markers, marks and the playhead");
        ui.checkbox(&mut ed.sync, "Ripple all tracks").on_hover_text(
            "Ripple edits, insert and ripple delete shift every unlocked track together. Off: only the edited track moves.",
        );
        ui.separator();
        // Changing rate reinterprets frames; avoid silently retiming an existing edit.
        ui.add_enabled_ui(seq.clips.is_empty() && !ed.playing, |ui| {
            egui::ComboBox::from_id_salt("sequence-fps")
                .selected_text(format!("{} fps", seq.fps))
                .show_ui(ui, |ui| {
                    for fps in [24, 25, 30, 50, 60] {
                        ui.selectable_value(&mut seq.fps, fps, fps.to_string());
                    }
                });
        });
        ui.weak(timecode(seq.duration(), fps));
        ui.add(
            egui::Slider::new(&mut ed.zoom, MIN_ZOOM..=MAX_ZOOM)
                .logarithmic(true)
                .text("zoom px/s"),
        );
        if ui
            .button("Fit")
            .on_hover_text("Zoom to show the whole sequence (\\)")
            .clicked()
        {
            ed.fit_requested = true;
        }
        if ui
            .add_enabled(
                !ed.undo.is_empty() && ed.can_edit(),
                egui::Button::new("Undo"),
            )
            .clicked()
        {
            commands.push(Command::Undo);
        }
        if ui
            .add_enabled(
                !ed.redo.is_empty() && ed.can_edit(),
                egui::Button::new("Redo"),
            )
            .clicked()
        {
            commands.push(Command::Redo);
        }
    });

    if ed.armed {
        ui.colored_label(
            palette.warning,
            "LIVE · Timeline owns deck transport and gap bypass. Release to return to live mixing.",
        );
    }

    let has_selection = !ed.selection.is_empty();
    let has_range = seq.marked_range().is_some();
    let source_edit = ed.source_edit.take();
    ui.add_enabled_ui(ed.can_edit(), |ui| {
        ui.horizontal_wrapped(|ui| {
            let room = seq.clips.len() < MAX_SEQUENCE_CLIPS;
            let insert = ui
                .add_enabled(room, egui::Button::new("Insert"))
                .on_hover_text(
                    "Place the selected source on the targeted track at the playhead (or sequence In) and push later clips right (,)",
                )
                .clicked();
            let overwrite = ui
                .add_enabled(room, egui::Button::new("Overwrite"))
                .on_hover_text(
                    "Place the selected source on the targeted track at the playhead (or sequence In), replacing what is there (.)",
                )
                .clicked();
            let wanted = if insert {
                Some(true)
            } else if overwrite {
                Some(false)
            } else {
                source_edit
            };
            if let Some(insert) = wanted {
                match source_clip(seq, ed.frame, ed.target, pool) {
                    Ok(clip) if insert => commands.push(Command::Insert(clip)),
                    Ok(clip) => commands.push(Command::Overwrite(clip)),
                    Err(message) => ed.status = message.into(),
                }
            }
            ui.separator();
            let mut button = |ui: &mut egui::Ui, enabled: bool, label: &str, hint: &str, command: Command| {
                if ui
                    .add_enabled(enabled, egui::Button::new(label))
                    .on_hover_text(hint)
                    .clicked()
                {
                    commands.push(command);
                }
            };
            button(ui, true, "Add edit", "Cut at the playhead: selected clips, or every unlocked track (Cmd/Ctrl+K)", Command::Split);
            button(ui, has_selection, "Delete", "Remove selected clips and leave a gap (Delete)", Command::Delete);
            button(ui, has_selection, "Ripple delete", "Remove selected clips and close the gap (Shift+Delete)", Command::RippleDelete);
            button(ui, true, "Trim head", "Ripple trim from the previous edit to the playhead (Q). Shift+Q trims without closing the gap.", Command::RippleTrimPrevious);
            button(ui, true, "Trim tail", "Ripple trim from the playhead to the next edit (W). Shift+W trims without closing the gap.", Command::RippleTrimNext);
            button(ui, true, "Enable", "Enable or disable the selected clips; disabled clips do not play (Shift+E)", Command::ToggleEnabled);
            ui.separator();
            button(ui, has_range, "Lift", "Remove the In/Out range from unlocked tracks, leaving a gap (;)", Command::Lift);
            button(ui, has_range, "Extract", "Remove the In/Out range and close the gap on all unlocked tracks (')", Command::Extract);
        });
    });
    ui.horizontal_wrapped(|ui| {
        if ui.button("Mark In").on_hover_text("Set sequence In at the playhead (I)").clicked() {
            commands.push(Command::MarkIn);
        }
        if ui
            .button("Mark Out")
            .on_hover_text("Set sequence Out at the playhead; the range ends before this frame (O)")
            .clicked()
        {
            commands.push(Command::MarkOut);
        }
        if ui.button("Mark clip").on_hover_text("Mark the selected clips, or the clip under the playhead (X)").clicked() {
            commands.push(Command::MarkClip);
        }
        if ui
            .add_enabled(seq.mark_in.is_some() || seq.mark_out.is_some(), egui::Button::new("Clear marks"))
            .on_hover_text("Clear In and Out (Alt+X)")
            .clicked()
        {
            commands.push(Command::ClearMarks);
        }
        if let Some((start, end)) = seq.marked_range() {
            ui.weak(format!(
                "In {} · Out {} · {}",
                timecode(start, fps),
                timecode(end, fps),
                timecode(end - start, fps)
            ));
        }
        ui.separator();
        ui.add(egui::TextEdit::singleline(&mut ed.marker_name).char_limit(128).desired_width(110.0));
        if ui
            .add_enabled(seq.markers.len() < MAX_SEQUENCE_MARKERS, egui::Button::new("Add marker"))
            .on_hover_text("Add a cue marker at the playhead (M). Shift+M / Cmd/Ctrl+Shift+M jump between markers.")
            .clicked()
        {
            commands.push(Command::AddMarker);
        }
    });
    for command in commands.drain(..) {
        ed.run(seq, command);
    }

    draw_tracks(ui, seq, ed, pool, palette, &mut commands);
    for command in commands.drain(..) {
        ed.run(seq, command);
    }

    let mut next = seq.clone();
    ui.add_enabled_ui(ed.can_edit(), |ui| {
        if ed.selection.len() > 1 {
            ui.weak(format!("{} clips selected", ed.selection.len()));
        } else if let Some(c) = next
            .clips
            .iter_mut()
            .find(|c| ed.selection.first() == Some(&c.id))
        {
            let locked = seq.locked(c.track);
            ui.add_enabled_ui(!locked, |ui| {
                ui.group(|ui| {
                    ui.strong(if locked {
                        "CLIP INSPECTOR · track locked"
                    } else {
                        "CLIP INSPECTOR · frames"
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut c.enabled, "Enabled")
                            .on_hover_text("Disabled clips keep their place but do not play");
                        ui.checkbox(&mut c.linked_audio, "Include linked source audio in timeline export")
                            .on_hover_text("The source must contain audio. Linked audio follows video edits; Session playback is silent.");
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut c.name).char_limit(128));
                        ui.label("Start");
                        ui.add(egui::DragValue::new(&mut c.start).range(0..=limit(fps)));
                        ui.label("Duration");
                        ui.add(egui::DragValue::new(&mut c.duration).range(1..=limit(fps)));
                        ui.label("Source In");
                        ui.add(egui::DragValue::new(&mut c.source_in).range(0..=limit(fps)));
                        ui.weak(format!(
                            "ends {} · source out {}",
                            timecode(c.end(), fps),
                            timecode(c.source_in + c.duration, fps)
                        ));
                    });
                });
            });
        }
        if !next.markers.is_empty() {
            egui::CollapsingHeader::new(format!("Markers ({})", next.markers.len()))
                .id_salt("sequence-markers")
                .show(ui, |ui| {
                    let mut order: Vec<usize> = (0..next.markers.len()).collect();
                    order.sort_by_key(|index| next.markers[*index].frame);
                    for index in order {
                        ui.horizontal(|ui| {
                            let marker = &mut next.markers[index];
                            if ui
                                .button(timecode(marker.frame, fps))
                                .on_hover_text("Go to marker")
                                .clicked()
                            {
                                ed.go(marker.frame, fps);
                            }
                            ui.add(
                                egui::TextEdit::singleline(&mut marker.name)
                                    .char_limit(128)
                                    .desired_width(180.0),
                            );
                            ui.add(egui::DragValue::new(&mut marker.frame).range(0..=limit(fps)));
                            if ui.small_button("Delete").clicked() {
                                commands.push(Command::DeleteMarker(index));
                            }
                        });
                    }
                });
        }
    });
    ed.commit(seq, next);
    for command in commands.drain(..) {
        ed.run(seq, command);
    }
    if !ed.status.is_empty() {
        ui.colored_label(palette.warning, &ed.status);
    }
    egui::CollapsingHeader::new("Keyboard shortcuts")
        .id_salt("sequence-shortcuts")
        .show(ui, |ui| {
            for line in [
                "Transport: Space play/pause · J / K / L shuttle reverse / stop / forward · Left/Right one frame (Shift: five) · Up/Down edit points · Home/End",
                "Tools: V selection · R ripple · N roll · C razor · Y slip · U slide · S snap",
                "Marks: I / O mark In / Out · X mark clip · Alt+I / Alt+O / Alt+X clear · Shift+I / Shift+O go to In / Out · M add marker · Shift+M next marker · Cmd/Ctrl+Shift+M previous",
                "Edit: , insert · . overwrite · Cmd/Ctrl+K add edit (Shift: all tracks) · Q / W ripple trim to playhead (Shift: leave the gap) · ; lift · ' extract · Delete lift clip · Shift+Delete ripple delete · Shift+E enable",
                "Clipboard: Cmd/Ctrl+C / X / V · Cmd/Ctrl+Shift+V paste insert · Cmd/Ctrl+A select all · Cmd/Ctrl+Shift+A deselect · Alt+Left/Right nudge (Shift: five frames) · Alt+Up/Down move to the track above / below",
                "View: = / − zoom · \\ fit sequence · Cmd/Ctrl+Z undo · Cmd/Ctrl+Shift+Z redo",
                "B stays the emergency blackout, so the ripple tool is on R rather than Premiere's B.",
            ] {
                ui.small(line);
            }
        });
    ui.weak("Linked audio is exported with source edits. Session audio playback, waveforms and rendered movies are not available yet.");
}

fn draw_tracks(
    ui: &mut egui::Ui,
    seq: &mut ShowSequence,
    ed: &mut SessionEditor,
    pool: &MediaPool,
    palette: super::theme::ThemePalette,
    commands: &mut Vec<Command>,
) {
    let fps = seq.fps;
    let rate = fps as f32;
    let height = RULER + 8.0 * ROW;
    let viewport = (ui.available_width() - HEADER - 12.0).max(120.0);
    if std::mem::take(&mut ed.fit_requested) && seq.duration() > 0 {
        let seconds = (seq.duration() as f32 / rate).max(1.0);
        ed.zoom = ((viewport - 24.0) / seconds).clamp(MIN_ZOOM, MAX_ZOOM);
    }
    let zoom = ed.zoom;
    let seconds = (seq.duration() as f32 / rate + 10.0).max(60.0);
    let width = (seconds * zoom).max(viewport);
    let can_edit = ed.can_edit();
    // While dragging, show the gesture applied to the arrangement it started from.
    let view = ed
        .drag
        .as_ref()
        .and_then(|drag| drag.preview.clone())
        .unwrap_or_else(|| seq.clone());

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        // Track headers stay put while the lanes scroll.
        let (head, _) = ui.allocate_exact_size(egui::vec2(HEADER, height), egui::Sense::hover());
        let painter = ui.painter_at(head);
        painter.rect_filled(head, 0.0, palette.surface);
        // A detached child: placing buttons must not move the row's cursor.
        let mut header = ui.new_child(egui::UiBuilder::new().max_rect(head));
        for row in 0..8_u8 {
            let top = head.top() + RULER + f32::from(row) * ROW;
            painter.line_segment(
                [egui::pos2(head.left(), top), egui::pos2(head.right(), top)],
                egui::Stroke::new(1.0, palette.stroke),
            );
            if row >= 4 {
                painter.text(
                    egui::pos2(head.left() + 8.0, top + 14.0),
                    egui::Align2::LEFT_TOP,
                    format!("A{} · linked", row - 3),
                    egui::FontId::proportional(12.0),
                    palette.muted_text,
                );
                continue;
            }
            let track = usize::from(3 - row);
            let deck = DeckId::ALL[track];
            if header
                .put(
                    egui::Rect::from_min_size(
                        egui::pos2(head.left() + 8.0, top + 3.0),
                        egui::vec2(34.0, 18.0),
                    ),
                    egui::Button::new(egui::RichText::new(format!("V{}", track + 1)).small())
                        .selected(usize::from(ed.target) == track),
                )
                .on_hover_text("Target this track: Insert and Overwrite place the source here")
                .clicked()
            {
                ed.target = track as u8;
            }
            painter.text(
                egui::pos2(head.left() + 48.0, top + 6.0),
                egui::Align2::LEFT_TOP,
                format!("Deck {}", deck.label()),
                egui::FontId::proportional(12.0),
                palette.deck_color(deck),
            );
            let button = |column: f32| {
                egui::Rect::from_min_size(
                    egui::pos2(head.left() + 8.0 + column * 58.0, top + 23.0),
                    egui::vec2(54.0, 19.0),
                )
            };
            let state = &mut seq.tracks[track];
            if header
                .put(
                    button(0.0),
                    egui::Button::new(egui::RichText::new("Lock").small()).selected(state.locked),
                )
                .on_hover_text("Locked tracks cannot be edited and ignore ripples")
                .clicked()
            {
                state.locked = !state.locked;
            }
            if header
                .put(
                    button(1.0),
                    egui::Button::new(egui::RichText::new("Mute").small()).selected(state.muted),
                )
                .on_hover_text("Muted tracks keep their clips but do not play")
                .clicked()
            {
                state.muted = !state.muted;
                ed.seek_requested = true;
            }
        }

        egui::ScrollArea::horizontal()
            .id_salt("sequence-tracks")
            .show(ui, |ui| {
                let (rect, response) = ui
                    .allocate_exact_size(egui::vec2(width, height), egui::Sense::click_and_drag());
                let painter = ui.painter_at(rect);
                #[cfg(test)]
                {
                    ed.lanes = Some(rect);
                }
                let origin = rect.left();
                let x_of = |frame: u64| origin + frame as f32 / rate * zoom;
                let frame_at = |x: f32| f64::from((x - origin).max(0.0) / zoom * rate);
                let visible = ui.clip_rect().intersect(rect);
                let lanes_top = rect.top() + RULER;
                let video_top = |track: u8| lanes_top + f32::from(3 - track.min(3)) * ROW;
                let audio_top = |track: u8| lanes_top + (4.0 + f32::from(track.min(3))) * ROW;
                painter.rect_filled(rect, 0.0, palette.background);

                // Ruler: seconds, then frames once they are wide enough to read.
                let step = ruler_step(zoom);
                let first =
                    (frame_at(visible.left()) / f64::from(fps)).floor() as u64 / step * step;
                let last = (frame_at(visible.right()) / f64::from(fps)).ceil() as u64;
                for second in (first..=last).step_by(step as usize) {
                    let x = x_of(second * u64::from(fps));
                    painter.line_segment(
                        [
                            egui::pos2(x, rect.top() + 22.0),
                            egui::pos2(x, rect.bottom()),
                        ],
                        egui::Stroke::new(1.0, palette.stroke),
                    );
                    painter.text(
                        egui::pos2(x + 3.0, rect.top() + 3.0),
                        egui::Align2::LEFT_TOP,
                        timecode(second * u64::from(fps), fps),
                        egui::FontId::monospace(10.0),
                        palette.text,
                    );
                }
                if zoom / rate >= 6.0 {
                    let start = frame_at(visible.left()).floor() as u64;
                    let end = frame_at(visible.right()).ceil() as u64;
                    for frame in start..=end {
                        let x = x_of(frame);
                        painter.line_segment(
                            [egui::pos2(x, rect.top() + 28.0), egui::pos2(x, lanes_top)],
                            egui::Stroke::new(1.0, palette.stroke),
                        );
                    }
                }
                for row in 0..8_u8 {
                    let top = lanes_top + f32::from(row) * ROW;
                    painter.line_segment(
                        [egui::pos2(rect.left(), top), egui::pos2(rect.right(), top)],
                        egui::Stroke::new(1.0, palette.stroke),
                    );
                    if row < 4 && view.tracks[usize::from(3 - row)].locked {
                        painter.rect_filled(
                            egui::Rect::from_min_size(
                                egui::pos2(rect.left(), top),
                                egui::vec2(rect.width(), ROW),
                            ),
                            0.0,
                            palette.stroke.gamma_multiply(0.25),
                        );
                    }
                }
                if let Some((start, end)) = view.marked_range() {
                    painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(x_of(start), rect.top()),
                            egui::pos2(x_of(end), rect.bottom()),
                        ),
                        0.0,
                        palette.accent.gamma_multiply(0.12),
                    );
                }
                for (mark, label) in [(view.mark_in, "In"), (view.mark_out, "Out")] {
                    if let Some(frame) = mark {
                        let x = x_of(frame);
                        painter.line_segment(
                            [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                            egui::Stroke::new(1.0, palette.accent.gamma_multiply(0.7)),
                        );
                        painter.text(
                            egui::pos2(x + 2.0, rect.top() + 12.0),
                            egui::Align2::LEFT_TOP,
                            label,
                            egui::FontId::proportional(9.0),
                            palette.accent,
                        );
                    }
                }

                let modifiers = ui.input(|input| input.modifiers);
                let press = ui.input(|input| input.pointer.press_origin());
                let hover = ui.input(|input| input.pointer.hover_pos());
                for clip in &view.clips {
                    let x = x_of(clip.start);
                    let w = (clip.duration as f32 / rate * zoom).max(3.0);
                    let tile = egui::Rect::from_min_size(
                        egui::pos2(x, video_top(clip.track) + 4.0),
                        egui::vec2(w, ROW - 8.0),
                    );
                    let track = view.tracks[usize::from(clip.track.min(3))];
                    let live = clip.enabled && !track.muted;
                    let selected = ed.selection.contains(&clip.id);
                    let color = palette.deck_color(DeckId::ALL[usize::from(clip.track.min(3))]);
                    if tile.intersects(visible) {
                        painter.rect_filled(
                            tile,
                            3.0,
                            color.gamma_multiply(if live { 0.3 } else { 0.1 }),
                        );
                        painter.rect_stroke(
                            tile,
                            3.0,
                            egui::Stroke::new(
                                if selected { 2.5 } else { 1.0 },
                                if selected { palette.strong_text } else { color },
                            ),
                            egui::StrokeKind::Inside,
                        );
                        // A clip whose media cannot play says so on its face.
                        let problem = match pool.get(clip.asset).map(|asset| asset.problem()) {
                            None | Some(Some("offline")) => Some("media offline"),
                            Some(Some("loading")) => Some("loading"),
                            Some(Some(_)) => Some("media unreadable"),
                            Some(None) => None,
                        };
                        if problem.is_some_and(|problem| problem != "loading") {
                            painter.rect_stroke(
                                tile.shrink(2.0),
                                2.0,
                                egui::Stroke::new(1.0, palette.danger),
                                egui::StrokeKind::Inside,
                            );
                        }
                        let label = match (clip.enabled, problem) {
                            (false, _) => format!("{} · disabled", clip.name),
                            (true, Some(problem)) => format!("{} · {problem}", clip.name),
                            (true, None) => clip.name.clone(),
                        };
                        let text = painter.with_clip_rect(tile.intersect(rect));
                        text.text(
                            tile.min + egui::vec2(5.0, 5.0),
                            egui::Align2::LEFT_TOP,
                            label,
                            egui::FontId::proportional(12.0),
                            if live {
                                palette.text
                            } else {
                                palette.muted_text
                            },
                        );
                        if w > 150.0 {
                            text.text(
                                tile.left_bottom() + egui::vec2(5.0, -4.0),
                                egui::Align2::LEFT_BOTTOM,
                                format!(
                                    "{} → {}",
                                    timecode(clip.source_in, fps),
                                    timecode(clip.source_in + clip.duration, fps)
                                ),
                                egui::FontId::monospace(9.0),
                                palette.muted_text,
                            );
                        }
                    }
                    let hit = ui.interact(
                        tile,
                        ui.id().with(("sequence-clip", clip.id)),
                        egui::Sense::click_and_drag(),
                    );
                    // Which part of the clip a position grabs: an edge, or the body.
                    let zone = |x: f32| {
                        let grab = EDGE_GRAB.min(w / 3.0);
                        if x <= tile.left() + grab {
                            Some(Edge::Head)
                        } else if x >= tile.right() - grab {
                            Some(Edge::Tail)
                        } else {
                            None
                        }
                    };
                    let nearest = |x: f32| {
                        if x < tile.center().x {
                            Edge::Head
                        } else {
                            Edge::Tail
                        }
                    };
                    if hit.hovered()
                        && can_edit
                        && !track.locked
                        && let Some(pos) = hover
                    {
                        let icon = match ed.tool {
                            TimelineTool::Razor => egui::CursorIcon::Crosshair,
                            TimelineTool::Selection if zone(pos.x).is_none() => {
                                egui::CursorIcon::Grab
                            }
                            TimelineTool::Slip | TimelineTool::Slide => {
                                egui::CursorIcon::ResizeHorizontal
                            }
                            _ => egui::CursorIcon::ResizeColumn,
                        };
                        ui.ctx().set_cursor_icon(icon);
                    }
                    if hit.clicked() {
                        if ed.tool == TimelineTool::Razor {
                            if let Some(pos) = hit.interact_pointer_pos() {
                                let mut frame = frame_at(pos.x).round() as u64;
                                let reach = (SNAP_PIXELS / zoom * rate) as u64;
                                if ed.snap && frame.abs_diff(ed.frame) <= reach {
                                    frame = ed.frame;
                                }
                                commands.push(Command::RazorAt {
                                    id: clip.id,
                                    frame,
                                    all_tracks: modifiers.shift,
                                });
                            }
                        } else if modifiers.shift || modifiers.command {
                            if selected {
                                ed.selection.retain(|id| *id != clip.id);
                            } else {
                                ed.selection.push(clip.id);
                            }
                        } else {
                            ed.selection = vec![clip.id];
                        }
                    }
                    if hit.drag_started()
                        && ed.drag.is_none()
                        && can_edit
                        && !track.locked
                        && ed.tool != TimelineTool::Razor
                        && let Some(pos) = press.or(hit.interact_pointer_pos())
                    {
                        let kind = match ed.tool {
                            TimelineTool::Selection => {
                                zone(pos.x).map_or(DragKind::Move, DragKind::Trim)
                            }
                            TimelineTool::Ripple => DragKind::Ripple(nearest(pos.x)),
                            TimelineTool::Roll => DragKind::Roll(nearest(pos.x)),
                            TimelineTool::Slip => DragKind::Slip,
                            _ => DragKind::Slide,
                        };
                        if !selected {
                            ed.selection = vec![clip.id];
                        }
                        ed.drag = Some(Drag {
                            kind,
                            id: clip.id,
                            origin_frame: frame_at(pos.x),
                            origin_track: i8::try_from(clip.track).unwrap_or(0),
                            base: seq.clone(),
                            preview: None,
                            delta: 0,
                            tracks: 0,
                        });
                    }
                    hit.context_menu(|ui| {
                        if !ed.selection.contains(&clip.id) {
                            ed.selection = vec![clip.id];
                        }
                        for (label, command) in [
                            ("Add edit at playhead", Command::Split),
                            (
                                if clip.enabled { "Disable" } else { "Enable" },
                                Command::ToggleEnabled,
                            ),
                            ("Mark clip", Command::MarkClip),
                            ("Copy", Command::Copy),
                            ("Cut", Command::Cut),
                            ("Delete", Command::Delete),
                            ("Ripple delete", Command::RippleDelete),
                        ] {
                            if ui.button(label).clicked() {
                                commands.push(command);
                                ui.close();
                            }
                        }
                    });
                }
                for clip in view.clips.iter().filter(|clip| clip.linked_audio) {
                    let tile = egui::Rect::from_min_size(
                        egui::pos2(x_of(clip.start), audio_top(clip.track) + 4.0),
                        egui::vec2((clip.duration as f32 / rate * zoom).max(3.0), ROW - 8.0),
                    );
                    let color = palette.deck_color(DeckId::ALL[usize::from(clip.track.min(3))]);
                    let selected = ed.selection.contains(&clip.id);
                    painter.rect_filled(tile, 3.0, color.gamma_multiply(0.22));
                    painter.rect_stroke(
                        tile,
                        3.0,
                        egui::Stroke::new(if selected { 2.0 } else { 1.0 }, color),
                        egui::StrokeKind::Inside,
                    );
                    painter.with_clip_rect(tile.intersect(rect)).text(
                        tile.min + egui::vec2(5.0, 6.0),
                        egui::Align2::LEFT_TOP,
                        format!("{} · linked audio", clip.name),
                        egui::FontId::proportional(11.0),
                        palette.text,
                    );
                    if ui
                        .interact(
                            tile,
                            ui.id().with(("sequence-audio", clip.id)),
                            egui::Sense::click(),
                        )
                        .clicked()
                    {
                        ed.selection = vec![clip.id];
                    }
                }
                for marker in &view.markers {
                    let x = x_of(marker.frame);
                    painter.line_segment(
                        [
                            egui::pos2(x, rect.top() + 20.0),
                            egui::pos2(x, rect.bottom()),
                        ],
                        egui::Stroke::new(1.0, palette.accent.gamma_multiply(0.35)),
                    );
                    painter.text(
                        egui::pos2(x, rect.top() + 20.0),
                        egui::Align2::LEFT_TOP,
                        format!("◆ {}", marker.name),
                        egui::FontId::proportional(10.0),
                        palette.accent,
                    );
                }
                let x = x_of(ed.frame);
                painter.line_segment(
                    [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                    egui::Stroke::new(2.0, palette.accent),
                );
                let reveal = std::mem::take(&mut ed.reveal_playhead) || ed.playing;
                // Follow sideways only: a rect inside the visible rows never
                // drags the surrounding workspace up or down.
                if reveal && visible.is_positive() {
                    ui.scroll_to_rect(
                        egui::Rect::from_min_max(
                            egui::pos2(x - 40.0, visible.top()),
                            egui::pos2(x + 40.0, visible.top() + 1.0),
                        ),
                        None,
                    );
                }

                // Ruler scrubbing starts in the ruler and keeps following the pointer.
                let in_ruler = |pos: egui::Pos2| pos.y < lanes_top;
                if response.drag_started() && press.is_some_and(in_ruler) {
                    ed.scrubbing = true;
                }
                if !response.dragged() && !response.drag_started() {
                    ed.scrubbing = false;
                }
                if let Some(pos) = response.interact_pointer_pos()
                    && (ed.scrubbing || (response.clicked() && in_ruler(pos)))
                {
                    let mut frame = frame_at(pos.x).round() as u64;
                    // Like Premiere, the playhead only snaps while Shift is held.
                    if modifiers.shift {
                        let mut targets: Vec<u64> = seq
                            .clips
                            .iter()
                            .flat_map(|clip| [clip.start, clip.end()])
                            .chain(seq.markers.iter().map(|marker| marker.frame))
                            .collect();
                        targets.extend(seq.mark_in);
                        targets.extend(seq.mark_out);
                        let reach = (SNAP_PIXELS / zoom * rate).ceil() as i64;
                        frame =
                            frame.saturating_add_signed(snap_delta(0, &[frame], &targets, reach));
                    }
                    ed.frame = frame.min(limit(fps));
                    ed.fractional = 0.0;
                    ed.seek_requested = true;
                } else if response.clicked() {
                    ed.selection.clear();
                }
                if response.secondary_clicked()
                    && let Some(pos) = response.interact_pointer_pos()
                    && !in_ruler(pos)
                {
                    let row = ((pos.y - lanes_top) / ROW).floor().clamp(0.0, 7.0) as u8;
                    let track = if row < 4 { 3 - row } else { row - 4 };
                    ed.context = Some((track, frame_at(pos.x).round() as u64));
                }
                response.context_menu(|ui| {
                    let Some((track, frame)) = ed.context else {
                        ui.close();
                        return;
                    };
                    ui.weak(format!("V{} · {}", track + 1, timecode(frame, fps)));
                    if ui
                        .add_enabled(
                            can_edit && seq.gap_at(track, frame).is_some(),
                            egui::Button::new("Ripple delete gap"),
                        )
                        .clicked()
                    {
                        commands.push(Command::CloseGap { track, frame });
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            can_edit && !ed.clipboard.is_empty(),
                            egui::Button::new("Paste at playhead"),
                        )
                        .clicked()
                    {
                        commands.push(Command::Paste { insert: false });
                        ui.close();
                    }
                });

                // Re-apply the whole gesture to the starting arrangement.
                let pointer =
                    ui.input(|input| (input.pointer.latest_pos(), input.pointer.primary_down()));
                let (snap, sync) = (ed.snap && !modifiers.shift, ed.sync);
                let (playhead, moving) = (ed.frame, ed.selection.clone());
                let mut finished = None;
                if let Some(drag) = &mut ed.drag {
                    if let (Some(pos), Some(clip)) = (pointer.0, drag.base.clip(drag.id)) {
                        let mut delta = (frame_at(pos.x) - drag.origin_frame).round() as i64;
                        let references: Vec<u64> = match drag.kind {
                            DragKind::Move | DragKind::Slide => vec![clip.start, clip.end()],
                            DragKind::Trim(Edge::Head) | DragKind::Roll(Edge::Head) => {
                                vec![clip.start]
                            }
                            DragKind::Trim(Edge::Tail)
                            | DragKind::Roll(Edge::Tail)
                            | DragKind::Ripple(Edge::Tail) => vec![clip.end()],
                            // A head ripple and a slip leave the clip's edges in place.
                            DragKind::Ripple(Edge::Head) | DragKind::Slip => Vec::new(),
                        };
                        if snap {
                            let carried = |id: u64| match drag.kind {
                                DragKind::Move => moving.contains(&id),
                                _ => id == drag.id,
                            };
                            let mut targets: Vec<u64> = drag
                                .base
                                .clips
                                .iter()
                                .filter(|other| !carried(other.id))
                                .flat_map(|other| [other.start, other.end()])
                                .chain(drag.base.markers.iter().map(|marker| marker.frame))
                                .collect();
                            targets.push(playhead);
                            targets.extend(drag.base.mark_in);
                            targets.extend(drag.base.mark_out);
                            let reach = (SNAP_PIXELS / zoom * rate).ceil() as i64;
                            delta = snap_delta(delta, &references, &targets, reach);
                        }
                        let length = |clip: &SequenceClip| pool.source_frames(clip.asset, fps);
                        // The video lane under the pointer picks the destination track.
                        let row = ((pos.y - lanes_top) / ROW).floor().clamp(0.0, 3.0) as i8;
                        let mut next = drag.base.clone();
                        let applied = match drag.kind {
                            DragKind::Move => {
                                let (applied, tracks) =
                                    next.move_clips(&moving, delta, (3 - row) - drag.origin_track);
                                drag.tracks = tracks;
                                applied
                            }
                            DragKind::Trim(edge) => next.trim_edge(drag.id, edge, delta, &length),
                            DragKind::Ripple(edge) => {
                                next.ripple_trim(drag.id, edge, delta, &length, sync)
                            }
                            DragKind::Roll(edge) => next.roll(drag.id, edge, delta, &length),
                            // Dragging left pulls later source frames into view.
                            DragKind::Slip => -next.slip(drag.id, -delta, &length),
                            DragKind::Slide => next.slide(drag.id, delta, &length),
                        };
                        drag.delta = applied;
                        drag.preview = next.validate().is_ok().then_some(next);
                        let note = if drag.preview.is_some() {
                            signed_timecode(applied, fps)
                        } else {
                            "overlaps another clip".to_owned()
                        };
                        ui.ctx()
                            .layer_painter(egui::LayerId::new(
                                egui::Order::Tooltip,
                                ui.id().with("sequence-drag-note"),
                            ))
                            .text(
                                pos + egui::vec2(14.0, -18.0),
                                egui::Align2::LEFT_BOTTOM,
                                note,
                                egui::FontId::monospace(11.0),
                                if drag.preview.is_some() {
                                    palette.strong_text
                                } else {
                                    palette.warning
                                },
                            );
                    }
                    if !pointer.1 {
                        finished = ed.drag.take();
                    }
                }
                if let Some(drag) = finished {
                    match drag.preview {
                        Some(next) if can_edit => {
                            ed.commit(seq, next);
                        }
                        Some(_) => ed.status = NOT_EDITABLE.into(),
                        None if drag.delta != 0 || drag.tracks != 0 => {
                            ed.status = "Clips cannot overlap on the same track".into();
                        }
                        None => {}
                    }
                }
            });
    });
}

impl UiState {
    /// Arrow keys step frames, so they may auto-repeat while held.
    pub(crate) fn session_repeats(&self, code: winit::keyboard::KeyCode) -> bool {
        use winit::keyboard::KeyCode;
        self.workspace == super::Workspace::Session
            && !self.show_mode
            && matches!(code, KeyCode::ArrowLeft | KeyCode::ArrowRight)
    }

    pub(crate) fn session_key(
        &mut self,
        code: winit::keyboard::KeyCode,
        modifiers: winit::keyboard::ModifiersState,
    ) -> bool {
        use winit::keyboard::KeyCode;
        if self.workspace != super::Workspace::Session || self.show_mode {
            return false;
        }
        let ed = &mut self.session_editor;
        let seq = &mut self.sequence;
        let fps = seq.fps;
        let command = modifiers.control_key() || modifiers.super_key();
        let (shift, alt) = (modifiers.shift_key(), modifiers.alt_key());
        let plain = !command && !shift && !alt;
        let step = if shift { 5 } else { 1 };
        let edit = match code {
            // Transport and navigation.
            KeyCode::Space if plain => {
                ed.toggle_play(seq);
                None
            }
            KeyCode::KeyK if plain => {
                ed.stop();
                None
            }
            KeyCode::KeyJ if plain => {
                ed.shuttle(-1.0, seq);
                None
            }
            KeyCode::KeyL if plain => {
                ed.shuttle(1.0, seq);
                None
            }
            KeyCode::Home if plain => {
                ed.go(0, fps);
                None
            }
            KeyCode::End if plain => {
                ed.go(seq.duration(), fps);
                None
            }
            KeyCode::ArrowLeft | KeyCode::ArrowRight if alt && !command => {
                Some(Command::Nudge(if code == KeyCode::ArrowLeft {
                    -step
                } else {
                    step
                }))
            }
            KeyCode::ArrowLeft if !command => {
                ed.go(ed.frame.saturating_sub(step as u64), fps);
                None
            }
            KeyCode::ArrowRight if !command => {
                ed.go(ed.frame + step as u64, fps);
                None
            }
            KeyCode::ArrowUp | KeyCode::ArrowDown if alt && !command && !shift => {
                Some(Command::NudgeTrack(if code == KeyCode::ArrowUp {
                    1
                } else {
                    -1
                }))
            }
            KeyCode::ArrowUp | KeyCode::ArrowDown if plain => {
                if let Some(frame) = seq.edit_point(ed.frame, code == KeyCode::ArrowDown) {
                    ed.go(frame, fps);
                }
                None
            }
            KeyCode::KeyI if shift && !command && !alt => {
                if let Some(frame) = seq.mark_in {
                    ed.go(frame, fps);
                }
                None
            }
            KeyCode::KeyO if shift && !command && !alt => {
                if let Some(frame) = seq.mark_out {
                    ed.go(frame, fps);
                }
                None
            }
            KeyCode::KeyM if shift && !alt => {
                if let Some(frame) = seq.marker_point(ed.frame, !command) {
                    ed.go(frame, fps);
                }
                None
            }
            // Tools and view.
            KeyCode::KeyV if plain => {
                ed.tool = TimelineTool::Selection;
                None
            }
            KeyCode::KeyR if plain => {
                ed.tool = TimelineTool::Ripple;
                None
            }
            KeyCode::KeyN if plain => {
                ed.tool = TimelineTool::Roll;
                None
            }
            KeyCode::KeyC if plain => {
                ed.tool = TimelineTool::Razor;
                None
            }
            KeyCode::KeyY if plain => {
                ed.tool = TimelineTool::Slip;
                None
            }
            KeyCode::KeyU if plain => {
                ed.tool = TimelineTool::Slide;
                None
            }
            KeyCode::KeyS if plain => {
                ed.snap = !ed.snap;
                None
            }
            KeyCode::Equal | KeyCode::NumpadAdd if !command && !alt => {
                ed.zoom = (ed.zoom * 1.4).min(MAX_ZOOM);
                ed.reveal_playhead = true;
                None
            }
            KeyCode::Minus | KeyCode::NumpadSubtract if plain => {
                ed.zoom = (ed.zoom / 1.4).max(MIN_ZOOM);
                ed.reveal_playhead = true;
                None
            }
            KeyCode::Backslash if plain => {
                ed.fit_requested = true;
                None
            }
            // Marks and markers.
            KeyCode::KeyI if plain => Some(Command::MarkIn),
            KeyCode::KeyO if plain => Some(Command::MarkOut),
            KeyCode::KeyX if plain => Some(Command::MarkClip),
            KeyCode::KeyI if alt && !command && !shift => Some(Command::ClearIn),
            KeyCode::KeyO if alt && !command && !shift => Some(Command::ClearOut),
            KeyCode::KeyX if alt && !command && !shift => Some(Command::ClearMarks),
            KeyCode::KeyM if plain => Some(Command::AddMarker),
            // Edits.
            KeyCode::Comma if plain => {
                ed.source_edit = Some(true);
                None
            }
            KeyCode::Period if plain => {
                ed.source_edit = Some(false);
                None
            }
            KeyCode::KeyK if command && !alt => Some(if shift {
                Command::SplitAll
            } else {
                Command::Split
            }),
            KeyCode::KeyQ if plain => Some(Command::RippleTrimPrevious),
            KeyCode::KeyW if plain => Some(Command::RippleTrimNext),
            // Shift keeps the gap: a regular trim of the clip under the playhead.
            KeyCode::KeyQ if shift && !command && !alt => Some(Command::TrimHead),
            KeyCode::KeyW if shift && !command && !alt => Some(Command::TrimTail),
            KeyCode::Semicolon if plain => Some(Command::Lift),
            KeyCode::Quote if plain => Some(Command::Extract),
            KeyCode::KeyE if shift && !command && !alt => Some(Command::ToggleEnabled),
            KeyCode::Delete | KeyCode::Backspace if !command => Some(if shift || alt {
                Command::RippleDelete
            } else {
                Command::Delete
            }),
            KeyCode::KeyZ if command && !alt => {
                Some(if shift { Command::Redo } else { Command::Undo })
            }
            KeyCode::KeyC if command && !shift && !alt => Some(Command::Copy),
            KeyCode::KeyX if command && !shift && !alt => Some(Command::Cut),
            // With nothing copied the key is not ours to swallow.
            KeyCode::KeyV if command && !alt && !ed.clipboard.is_empty() => {
                Some(Command::Paste { insert: shift })
            }
            KeyCode::KeyA if command && !alt => Some(if shift {
                Command::Deselect
            } else {
                Command::SelectAll
            }),
            _ => return false,
        };
        if let Some(command) = edit {
            ed.run(seq, command);
        }
        true
    }
}

/// Project media: the pool the timeline edits with.
pub(super) fn draw_bin(
    ui: &mut egui::Ui,
    state: &mut UiState,
    bank: &ClipBank,
    actions: &mut Vec<UiAction>,
) {
    let palette = state.theme.palette();
    let pool = &mut state.media_pool;
    let uses = |id: u64| {
        state
            .sequence
            .clips
            .iter()
            .filter(|clip| clip.asset == id)
            .count()
    };
    ui.strong("PROJECT · MEDIA");
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Import…")
            .on_hover_text(
                "Add media files to the project. Files can also be dropped on this workspace.",
            )
            .clicked()
        {
            actions.push(UiAction::ImportPoolMedia);
        }
        if ui
            .button("Add deck clips")
            .on_hover_text("Add every file loaded in the Performance clip grid")
            .clicked()
        {
            for deck in DeckId::ALL {
                for slot in 0..virtual_media::CLIPS_PER_DECK {
                    if let Some(path) = bank.path(ClipAddress { deck, slot }) {
                        pool.add(path.to_path_buf());
                    }
                }
            }
        }
    });
    egui::ScrollArea::vertical()
        .id_salt("session-source-bin")
        .max_height(220.0)
        .show(ui, |ui| {
            if pool.assets().is_empty() {
                ui.weak("No media yet. Import files, or add the clips already on the decks.");
            }
            let mut select = None;
            for asset in pool.assets() {
                let label = match asset.problem() {
                    Some("offline") => format!("{} · offline", asset.name),
                    Some("loading") => format!("{} · loading…", asset.name),
                    Some(_) => format!("{} · unreadable", asset.name),
                    None => asset.name.clone(),
                };
                let text = if asset.problem().is_some_and(|problem| problem != "loading") {
                    egui::RichText::new(label).color(palette.danger)
                } else {
                    egui::RichText::new(label)
                };
                let response = ui
                    .add_sized(
                        [ui.available_width(), 25.0],
                        egui::Button::new(text).selected(pool.selected == Some(asset.id)),
                    )
                    .on_hover_text(asset.path.display().to_string());
                if response.clicked() {
                    select = Some(asset.id);
                }
            }
            if select.is_some() {
                pool.selected = select;
            }
        });
    let Some(asset) = pool.selected_asset() else {
        return;
    };
    let (id, used) = (asset.id, uses(asset.id));
    // Undo, redo or paste could bring back a clip that needs this media.
    let editor = &state.session_editor;
    let recallable = editor
        .undo
        .iter()
        .chain(&editor.redo)
        .flat_map(|snapshot| &snapshot.clips)
        .chain(&editor.clipboard)
        .any(|clip| clip.asset == id);
    ui.small(match (asset.duration(), used) {
        (Some(seconds), used) => format!("{seconds:.2} s · used by {used} clip(s)"),
        (None, used) => format!("used by {used} clip(s)"),
    });
    if let Some(error) = &asset.error {
        ui.colored_label(palette.danger, error);
    }
    let mut remove = false;
    ui.horizontal(|ui| {
        if ui
            .button("Relink…")
            .on_hover_text("Point this asset at another file. Timeline clips keep their edits.")
            .clicked()
        {
            actions.push(UiAction::RelinkPoolMedia(id));
        }
        remove = ui
            .add_enabled(used == 0 && !recallable, egui::Button::new("Remove"))
            .on_hover_text("Remove from the project. Media used on the timeline cannot be removed.")
            .on_disabled_hover_text(if used > 0 {
                "Still used on the timeline"
            } else {
                "An undo step or the clipboard still needs this media"
            })
            .clicked();
    });
    if remove {
        pool.remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::{KeyCode, ModifiersState};

    fn item(id: u64, start: u64) -> SequenceClip {
        SequenceClip {
            id,
            track: 0,
            asset: 1,
            legacy_slot: None,
            name: "Shot".into(),
            start,
            duration: 30,
            source_in: 0,
            linked_audio: false,
            enabled: true,
        }
    }

    fn session(clips: Vec<SequenceClip>) -> UiState {
        let mut state = UiState {
            workspace: super::super::Workspace::Session,
            ..UiState::default()
        };
        state.sequence.clips = clips;
        state
    }

    fn key(state: &mut UiState, code: KeyCode) -> bool {
        state.session_key(code, ModifiersState::empty())
    }

    fn starts(state: &UiState) -> Vec<(u64, u64)> {
        let mut clips: Vec<_> = state
            .sequence
            .clips
            .iter()
            .map(|c| (c.start, c.duration))
            .collect();
        clips.sort_unstable();
        clips
    }

    #[test]
    fn invalid_move_does_not_destroy_arrangement_or_history() {
        let mut sequence = ShowSequence {
            clips: vec![item(1, 0), item(2, 30)],
            ..ShowSequence::default()
        };
        let original = sequence.clone();
        let mut editor = SessionEditor::default();
        let mut overlapping = sequence.clone();
        overlapping.clips[1].start = 15;
        assert!(!editor.commit(&mut sequence, overlapping));
        assert_eq!(sequence, original);
        assert!(editor.undo.is_empty());
        assert!(!editor.status.is_empty());
    }

    #[test]
    fn session_delete_undo_and_transport_are_distinct_from_performance_controls() {
        let mut state = session(vec![item(1, 0)]);
        state.session_editor.selection = vec![1];
        assert!(key(&mut state, KeyCode::Delete));
        assert!(state.sequence.clips.is_empty());
        assert!(state.session_key(KeyCode::KeyZ, ModifiersState::SUPER));
        assert_eq!(state.sequence.clips.len(), 1);
        assert!(key(&mut state, KeyCode::KeyC));
        assert!(state.session_editor.tool == TimelineTool::Razor);
        // Nothing copied: paste is left for whoever else wants the key.
        assert!(!state.session_key(KeyCode::KeyV, ModifiersState::SUPER));
        assert!(key(&mut state, KeyCode::KeyV));
        assert!(state.session_editor.tool == TimelineTool::Selection);
        assert!(key(&mut state, KeyCode::Space));
        assert!(state.session_editor.playing);
        assert!(!state.master_freeze);
        state.show_mode = true;
        assert!(!key(&mut state, KeyCode::Delete));
        assert_eq!(state.sequence.clips.len(), 1);
    }

    #[test]
    fn blackout_save_and_open_keys_are_never_claimed_by_the_timeline() {
        let mut state = session(vec![item(1, 0)]);
        assert!(!key(&mut state, KeyCode::KeyB));
        for modifier in [ModifiersState::SUPER, ModifiersState::CONTROL] {
            assert!(!state.session_key(KeyCode::KeyS, modifier));
            assert!(!state.session_key(KeyCode::KeyO, modifier));
        }
        assert!(key(&mut state, KeyCode::KeyR));
        assert!(state.session_editor.tool == TimelineTool::Ripple);
    }

    #[test]
    fn edits_are_refused_while_playing_but_marks_and_markers_still_work() {
        let mut state = session(vec![item(1, 0), item(2, 30)]);
        state.session_editor.selection = vec![1];
        state.session_editor.frame = 10;
        assert!(key(&mut state, KeyCode::Space));
        assert!(key(&mut state, KeyCode::Delete));
        assert!(state.session_key(KeyCode::KeyK, ModifiersState::SUPER));
        assert_eq!(state.sequence.clips.len(), 2);
        assert_eq!(state.session_editor.status, NOT_EDITABLE);
        assert!(key(&mut state, KeyCode::KeyI));
        assert!(key(&mut state, KeyCode::KeyM));
        assert_eq!(state.sequence.mark_in, Some(10));
        assert_eq!(state.sequence.markers.len(), 1);
        assert!(state.session_editor.undo.is_empty());
    }

    #[test]
    fn marks_drive_lift_and_extract_and_undo_restores_the_range() {
        let mut state = session(vec![item(1, 0), item(2, 30), item(3, 60)]);
        state.session_editor.frame = 20;
        key(&mut state, KeyCode::KeyI);
        state.session_editor.frame = 40;
        key(&mut state, KeyCode::KeyO);
        assert_eq!(state.sequence.marked_range(), Some((20, 40)));
        key(&mut state, KeyCode::Semicolon);
        assert_eq!(starts(&state), vec![(0, 20), (40, 20), (60, 30)]);
        assert_eq!(state.session_editor.frame, 20);
        state.session_key(KeyCode::KeyZ, ModifiersState::SUPER);
        key(&mut state, KeyCode::Quote);
        assert_eq!(starts(&state), vec![(0, 20), (20, 20), (40, 30)]);
        assert_eq!(state.sequence.marked_range(), None);
        state.session_key(KeyCode::KeyZ, ModifiersState::SUPER);
        assert_eq!(starts(&state), vec![(0, 30), (30, 30), (60, 30)]);
        assert_eq!(state.sequence.marked_range(), Some((20, 40)));
        // Marking Out at or before In drops the stale In instead of inverting.
        state.session_editor.frame = 10;
        key(&mut state, KeyCode::KeyO);
        assert_eq!(
            (state.sequence.mark_in, state.sequence.mark_out),
            (None, Some(10))
        );
        assert!(state.session_key(KeyCode::KeyX, ModifiersState::ALT));
        assert_eq!(state.sequence.mark_out, None);
    }

    #[test]
    fn ripple_trim_keys_add_edit_and_ripple_delete_follow_the_playhead() {
        let mut state = session(vec![item(1, 0), item(2, 30)]);
        state.session_editor.frame = 10;
        key(&mut state, KeyCode::KeyQ);
        assert_eq!(starts(&state), vec![(0, 20), (20, 30)]);
        assert_eq!(state.sequence.clips[0].source_in, 10);
        assert_eq!(state.session_editor.frame, 0);
        state.session_editor.frame = 30;
        key(&mut state, KeyCode::KeyW);
        assert_eq!(starts(&state), vec![(0, 20), (20, 10)]);
        state.session_editor.frame = 5;
        assert!(state.session_key(KeyCode::KeyK, ModifiersState::SUPER));
        assert_eq!(starts(&state), vec![(0, 5), (5, 15), (20, 10)]);
        state.session_editor.selection = vec![1];
        assert!(state.session_key(KeyCode::Delete, ModifiersState::SHIFT));
        assert_eq!(starts(&state), vec![(0, 15), (15, 10)]);
        assert!(state.session_editor.selection.is_empty());
    }

    #[test]
    fn clipboard_pastes_overwrite_or_insert_with_fresh_identities() {
        let mut state = session(vec![item(1, 0), item(2, 30)]);
        state.session_editor.selection = vec![1];
        assert!(state.session_key(KeyCode::KeyC, ModifiersState::SUPER));
        state.session_editor.frame = 45;
        assert!(state.session_key(KeyCode::KeyV, ModifiersState::SUPER));
        assert_eq!(starts(&state), vec![(0, 30), (30, 15), (45, 30)]);
        assert_eq!(state.session_editor.frame, 75);
        assert_eq!(state.session_editor.selection.len(), 1);
        state.session_editor.frame = 15;
        assert!(state.session_key(KeyCode::KeyV, ModifiersState::SUPER | ModifiersState::SHIFT));
        assert_eq!(
            starts(&state),
            vec![(0, 15), (15, 30), (45, 15), (60, 15), (75, 30)]
        );
        assert!(state.sequence.validate().is_ok());
        assert!(state.session_key(KeyCode::KeyA, ModifiersState::SUPER));
        assert_eq!(state.session_editor.selection.len(), 5);
        assert!(state.session_key(KeyCode::KeyX, ModifiersState::SUPER));
        assert!(state.sequence.clips.is_empty());
        assert_eq!(state.session_editor.clipboard.len(), 5);
    }

    #[test]
    fn insert_and_overwrite_commands_place_select_and_advance() {
        let mut state = session(vec![item(1, 0)]);
        let (ed, seq) = (&mut state.session_editor, &mut state.sequence);
        ed.frame = 10;
        ed.run(seq, Command::Insert(item(0, 10)));
        assert_eq!(starts(&state), vec![(0, 10), (10, 30), (40, 20)]);
        assert_eq!(state.session_editor.frame, 40);
        let (ed, seq) = (&mut state.session_editor, &mut state.sequence);
        ed.run(seq, Command::Overwrite(item(0, 35)));
        assert_eq!(starts(&state), vec![(0, 10), (10, 25), (35, 30)]);
        assert_eq!(state.session_editor.selection.len(), 1);
        state.sequence.tracks[0].locked = true;
        let before = state.sequence.clone();
        let (ed, seq) = (&mut state.session_editor, &mut state.sequence);
        ed.run(seq, Command::Overwrite(item(0, 0)));
        ed.run(seq, Command::SelectAll);
        ed.run(seq, Command::Delete);
        assert_eq!(state.sequence, before);
    }

    #[test]
    fn shuttle_doubles_in_one_direction_and_stops_cleanly() {
        let mut state = session(vec![item(1, 0)]);
        state.session_editor.frame = 15;
        key(&mut state, KeyCode::KeyL);
        key(&mut state, KeyCode::KeyL);
        assert_eq!(state.session_editor.shuttle, 2.0);
        key(&mut state, KeyCode::KeyJ);
        assert_eq!(state.session_editor.shuttle, -1.0);
        for _ in 0..5 {
            key(&mut state, KeyCode::KeyJ);
        }
        assert_eq!(state.session_editor.shuttle, -4.0);
        key(&mut state, KeyCode::KeyK);
        assert!(!state.session_editor.playing);
        assert_eq!(state.session_editor.shuttle, 1.0);
        assert_eq!(state.session_editor.frame, 15);
    }

    #[test]
    fn undo_keeps_track_locks_and_nudge_refuses_overlap() {
        let mut state = session(vec![item(1, 0), item(2, 40)]);
        state.session_editor.selection = vec![1];
        assert!(state.session_key(KeyCode::ArrowRight, ModifiersState::ALT));
        assert_eq!(starts(&state), vec![(1, 30), (40, 30)]);
        for _ in 0..3 {
            state.session_key(
                KeyCode::ArrowRight,
                ModifiersState::ALT | ModifiersState::SHIFT,
            );
        }
        // The third five-frame nudge would overlap clip 2 and is rejected whole.
        assert_eq!(starts(&state), vec![(6, 30), (40, 30)]);
        state.sequence.tracks[2].muted = true;
        state.session_key(KeyCode::KeyZ, ModifiersState::SUPER);
        assert_eq!(starts(&state), vec![(1, 30), (40, 30)]);
        assert!(state.sequence.tracks[2].muted);
    }

    /// Drive the real timeline widget with a simulated mouse.
    struct Rig {
        ctx: egui::Context,
        state: UiState,
        events: Vec<egui::Event>,
    }

    impl Rig {
        fn new(clips: Vec<SequenceClip>) -> Self {
            let mut rig = Self {
                ctx: egui::Context::default(),
                state: session(clips),
                events: Vec::new(),
            };
            rig.frame();
            rig
        }

        fn frame(&mut self) {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 1000.0),
                )),
                events: std::mem::take(&mut self.events),
                ..Default::default()
            };
            let state = &mut self.state;
            let _ = self.ctx.run_ui(input, |ui| {
                draw(ui, state, &mut Vec::new());
            });
        }

        /// Screen position of a frame on a video track's lane.
        fn at(&self, track: u8, frame: f32) -> egui::Pos2 {
            let lanes = self.state.session_editor.lanes.unwrap();
            let zoom = self.state.session_editor.zoom;
            egui::pos2(
                lanes.left() + frame / self.state.sequence.fps as f32 * zoom,
                lanes.top() + RULER + f32::from(3 - track) * ROW + ROW / 2.0,
            )
        }

        fn button(&mut self, pos: egui::Pos2, pressed: bool) {
            self.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            self.frame();
        }

        fn hover(&mut self, pos: egui::Pos2) {
            self.events.push(egui::Event::PointerMoved(pos));
            self.frame();
        }

        fn click(&mut self, pos: egui::Pos2) {
            self.hover(pos);
            self.button(pos, true);
            self.button(pos, false);
        }

        /// Press at `from`, travel in steps to `to`, release.
        fn drag(&mut self, from: egui::Pos2, to: egui::Pos2) {
            self.hover(from);
            self.button(from, true);
            for step in 1..=4 {
                self.hover(from + (to - from) * (step as f32 / 4.0));
            }
            self.button(to, false);
            self.frame();
        }

        fn clip(&self, id: u64) -> (u64, u64, u64) {
            let clip = self.state.sequence.clip(id).unwrap();
            (clip.start, clip.duration, clip.source_in)
        }
    }

    fn shot(id: u64, start: u64, source_in: u64) -> SequenceClip {
        SequenceClip {
            source_in,
            ..item(id, start)
        }
    }

    #[test]
    fn pointer_moves_trims_and_selects_with_the_selection_tool() {
        let mut rig = Rig::new(vec![shot(1, 0, 20), shot(2, 90, 20)]);
        // Body drag moves the clip; its end snaps onto clip 2's start.
        rig.drag(rig.at(0, 15.0), rig.at(0, 73.0));
        assert_eq!(rig.clip(1), (60, 30, 20));
        assert_eq!(rig.state.session_editor.selection, vec![1]);
        // Tail edge drag is a regular trim that leaves a gap.
        rig.drag(rig.at(0, 89.0), rig.at(0, 74.0));
        assert_eq!(rig.clip(1), (60, 15, 20));
        assert_eq!(rig.clip(2), (90, 30, 20));
        // Head edge drag reveals earlier source and moves the start.
        rig.drag(rig.at(0, 61.0), rig.at(0, 51.0));
        assert_eq!(rig.clip(1), (50, 25, 10));
        // A drop that would overlap is refused and nothing moves.
        rig.drag(rig.at(0, 100.0), rig.at(0, 80.0));
        assert_eq!(rig.clip(2), (90, 30, 20));
        assert!(!rig.state.session_editor.status.is_empty());
        // Each gesture is one undo step.
        assert_eq!(rig.state.session_editor.undo.len(), 3);
        // Clicking empty lane space clears the selection.
        rig.click(rig.at(2, 200.0));
        assert!(rig.state.session_editor.selection.is_empty());
    }

    #[test]
    fn pointer_ripple_roll_slip_slide_and_razor_tools_edit_as_named() {
        let clips = || vec![shot(1, 0, 20), shot(2, 30, 20), shot(3, 60, 20)];
        let tool = |tool: TimelineTool| {
            let mut rig = Rig::new(clips());
            rig.state.session_editor.tool = tool;
            rig.state.session_editor.snap = false;
            rig
        };

        let mut rig = tool(TimelineTool::Ripple);
        rig.drag(rig.at(0, 28.0), rig.at(0, 18.0));
        assert_eq!(rig.clip(1), (0, 20, 20));
        assert_eq!((rig.clip(2).0, rig.clip(3).0), (20, 50));

        let mut rig = tool(TimelineTool::Roll);
        rig.drag(rig.at(0, 32.0), rig.at(0, 42.0));
        assert_eq!(rig.clip(1), (0, 40, 20));
        assert_eq!(rig.clip(2), (40, 20, 30));
        assert_eq!(rig.clip(3), (60, 30, 20));

        let mut rig = tool(TimelineTool::Slip);
        rig.drag(rig.at(0, 45.0), rig.at(0, 35.0));
        assert_eq!(rig.clip(2), (30, 30, 30));

        let mut rig = tool(TimelineTool::Slide);
        rig.drag(rig.at(0, 45.0), rig.at(0, 55.0));
        assert_eq!(rig.clip(1), (0, 40, 20));
        assert_eq!(rig.clip(2), (40, 30, 20));
        assert_eq!(rig.clip(3), (70, 20, 30));

        let mut rig = tool(TimelineTool::Razor);
        rig.click(rig.at(0, 45.0));
        assert_eq!(rig.clip(2), (30, 15, 20));
        assert_eq!(rig.state.sequence.at(0, 45).unwrap().source_in, 35);
        assert_eq!(rig.state.sequence.clips.len(), 4);
    }

    #[test]
    fn locked_tracks_ignore_the_pointer_and_ruler_clicks_move_the_playhead() {
        let mut rig = Rig::new(vec![shot(1, 0, 20)]);
        rig.state.sequence.tracks[0].locked = true;
        rig.drag(rig.at(0, 15.0), rig.at(0, 75.0));
        assert_eq!(rig.clip(1), (0, 30, 20));
        let lanes = rig.state.session_editor.lanes.unwrap();
        let ruler = egui::pos2(rig.at(0, 45.0).x, lanes.top() + 10.0);
        rig.click(ruler);
        assert_eq!(rig.state.session_editor.frame, 45);
        assert!(rig.state.session_editor.seek_requested);
    }

    #[test]
    fn pointer_carries_clips_between_tracks_and_alt_arrows_nudge_them() {
        let mut rig = Rig::new(vec![shot(1, 0, 20), shot(2, 60, 20)]);
        rig.state.session_editor.snap = false;
        // Straight up two lanes: same time, new track.
        rig.drag(rig.at(0, 15.0), rig.at(2, 15.0));
        assert_eq!(rig.state.sequence.clip(1).unwrap().track, 2);
        assert_eq!(rig.clip(1), (0, 30, 20));
        // Diagonal: time and track change in one gesture and one undo step.
        rig.drag(rig.at(2, 15.0), rig.at(3, 45.0));
        assert_eq!(rig.state.sequence.clip(1).unwrap().track, 3);
        assert_eq!(rig.clip(1).0, 30);
        assert_eq!(rig.state.session_editor.undo.len(), 2);
        // A locked lane is not a destination.
        rig.state.sequence.tracks[1].locked = true;
        rig.drag(rig.at(0, 75.0), rig.at(1, 75.0));
        assert_eq!(rig.state.sequence.clip(2).unwrap().track, 0);
        // Alt+Up skips nothing: it stops below the locked track.
        rig.state.session_editor.selection = vec![2];
        assert!(rig.state.session_key(KeyCode::ArrowUp, ModifiersState::ALT));
        assert_eq!(rig.state.sequence.clip(2).unwrap().track, 0);
        rig.state.sequence.tracks[1].locked = false;
        assert!(rig.state.session_key(KeyCode::ArrowUp, ModifiersState::ALT));
        assert_eq!(rig.state.sequence.clip(2).unwrap().track, 1);
        assert!(rig.state.sequence.validate().is_ok());
    }

    fn probed(seconds: i64) -> virtual_media::MovieMetadata {
        virtual_media::MovieMetadata {
            path: "/show/take.mov".into(),
            display_name: "take.mov".into(),
            container: "mov".into(),
            stream_index: 0,
            codec: "h264".into(),
            codec_tag: *b"avc1",
            visible_extent: [1920, 1080],
            frame_rate: None,
            duration: virtual_core::MediaTime::new(seconds * 1_000_000, 1_000_000).ok(),
            frame_count: None,
            alpha: virtual_media::AlphaMode::Absent,
            decode_path: virtual_media::DecodePath::FfmpegVideo,
            health: virtual_media::MediaHealth::Caution,
            health_reason: String::new(),
            keyframes: virtual_media::KeyframeIndex::default(),
        }
    }

    #[test]
    fn pool_source_goes_to_the_targeted_track_and_respects_marks_and_length() {
        let mut state = session(Vec::new());
        assert!(source_clip(&state.sequence, 0, 0, &state.media_pool).is_err());
        let id = state.media_pool.add("/show/take.mov".into()).unwrap();
        state.media_pool.selected = Some(id);
        // Not probed yet: refuse instead of guessing a length.
        assert!(source_clip(&state.sequence, 0, 0, &state.media_pool).is_err());
        state
            .media_pool
            .complete(id, std::path::Path::new("/show/take.mov"), Ok(probed(4)));
        let asset = state.media_pool.get_mut(id).unwrap();
        asset.mark_in = 1.0;
        asset.mark_out = Some(3.0);
        let clip = source_clip(&state.sequence, 45, 2, &state.media_pool).unwrap();
        assert_eq!((clip.track, clip.asset, clip.start), (2, id, 45));
        assert_eq!((clip.source_in, clip.duration), (30, 60));
        // Sequence In places it; In+Out caps the length (three-point edit).
        state.sequence.mark_in = Some(10);
        state.sequence.mark_out = Some(25);
        let clip = source_clip(&state.sequence, 45, 2, &state.media_pool).unwrap();
        assert_eq!((clip.start, clip.duration), (10, 15));
        // Trims stop at the end of the probed media: 4 s = 120 frames.
        assert_eq!(state.media_pool.source_frames(id, 30), Some(120));
        state.media_pool.relink(id, std::path::PathBuf::new());
        assert!(source_clip(&state.sequence, 0, 0, &state.media_pool).is_err());
    }

    #[test]
    fn bin_and_source_monitor_draw_every_media_state_and_guard_used_assets() {
        let mut state = session(vec![item(1, 0)]);
        for path in ["/show/used.mov", "/show/loading.mov", "/show/bad.mov"] {
            state.media_pool.add(path.into());
        }
        state
            .media_pool
            .complete(1, std::path::Path::new("/show/used.mov"), Ok(probed(4)));
        state.media_pool.complete(
            3,
            std::path::Path::new("/show/bad.mov"),
            Err("no video stream".into()),
        );
        state.media_pool.relink(2, std::path::PathBuf::new());
        let bank = ClipBank::default();
        let ctx = egui::Context::default();
        for selected in [None, Some(1), Some(2), Some(3)] {
            state.media_pool.selected = selected;
            let mut actions = Vec::new();
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                super::super::monitors::draw_session(ui, &mut state);
                draw_bin(ui, &mut state, &bank, &mut actions);
                draw(ui, &mut state, &mut actions);
            });
            assert!(actions.is_empty());
        }
        // Drawing never mutates marks or the pool on its own.
        assert_eq!(state.media_pool.assets().len(), 3);
        assert_eq!(state.media_pool.get(1).unwrap().range(), (0.0, 4.0));
    }

    #[test]
    fn snapping_prefers_the_nearest_target_within_reach() {
        assert_eq!(snap_delta(7, &[30, 60], &[40, 100], 4), 10);
        assert_eq!(snap_delta(7, &[30, 60], &[45, 69], 4), 9);
        assert_eq!(snap_delta(7, &[30], &[45], 4), 7);
        assert_eq!(snap_delta(-3, &[30], &[26], 4), -4);
        assert_eq!(ruler_step(70.0), 2);
        assert_eq!(ruler_step(2.0), 60);
        assert_eq!(signed_timecode(-31, 30), "−00:00:01:01");
    }
}
