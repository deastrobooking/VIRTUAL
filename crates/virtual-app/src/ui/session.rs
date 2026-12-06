//! Planned-show workspace: edit tools, bounded history and frame-based tracks.
use super::{UiAction, UiState};
use crate::pool::MediaPool;
use std::time::Instant;
use virtual_core::sequence::{
    AUDIO_TRACK_BASE, DECK_COUNT, Edge, MAX_AUDIO_TRACKS, MAX_SEQUENCE_CLIPS, MAX_SEQUENCE_MARKERS,
    MAX_VIDEO_TRACKS, SequenceClip, SequenceMarker, SequenceRate, ShowSequence, is_audio,
    track_label,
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
/// How long a still image is held when it has no Out mark.
pub(crate) const STILL_SECONDS: f64 = 5.0;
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
    TrackSelect,
}

impl TimelineTool {
    const ALL: [(Self, &'static str, &'static str); 7] = [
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
        (
            Self::TrackSelect,
            "Track select (A)",
            "Click a clip to select it and everything after it on its track; drag to move them all. Shift selects forward on every track.",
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
    origin_track: u8,
    /// Whether linked partners follow this gesture (Alt at the start opts out).
    linked: bool,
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
    /// Place source clips that start together: a video clip and its audio.
    Insert(Vec<SequenceClip>),
    Overwrite(Vec<SequenceClip>),
    Link,
    Unlink,
    AddTrack {
        audio: bool,
    },
    RemoveTrack(u8),
    /// Percent; negative plays backwards.
    SetSpeed(i32),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BinSort {
    Name,
    Duration,
    Usage,
    Imported,
}

impl BinSort {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Name, "Name"),
        (Self::Duration, "Duration"),
        (Self::Usage, "Most used"),
        (Self::Imported, "Import order"),
    ];
}

/// Display colours for `virtual_core::sequence::MARKER_COLORS`, in order.
const MARKER_SWATCHES: [egui::Color32; 8] = [
    egui::Color32::from_rgb(70, 200, 220),
    egui::Color32::from_rgb(90, 200, 110),
    egui::Color32::from_rgb(230, 210, 80),
    egui::Color32::from_rgb(240, 150, 60),
    egui::Color32::from_rgb(230, 80, 80),
    egui::Color32::from_rgb(220, 90, 200),
    egui::Color32::from_rgb(150, 110, 230),
    egui::Color32::from_rgb(90, 130, 240),
];

/// A sequence that is not open in the timeline, with its own edit history.
pub(crate) struct ParkedSequence {
    pub sequence: ShowSequence,
    undo: Vec<ShowSequence>,
    redo: Vec<ShowSequence>,
    frame: u64,
}

impl ParkedSequence {
    pub fn new(sequence: ShowSequence) -> Self {
        Self {
            sequence,
            undo: Vec::new(),
            redo: Vec::new(),
            frame: 0,
        }
    }

    /// Whether this sequence, or a step of its history, uses an asset.
    pub fn uses(&self, asset: u64) -> bool {
        std::iter::once(&self.sequence)
            .chain(&self.undo)
            .chain(&self.redo)
            .flat_map(|sequence| &sequence.clips)
            .any(|clip| clip.asset == asset)
    }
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
    /// The frame the audio device is on, when it is the master clock this frame.
    pub audio_frame: Option<u64>,
    pub active: [Option<u64>; 4],
    /// Pool asset each deck was last launched with by the timeline.
    pub loaded: [Option<u64>; 4],
    pub saved_bypass: Option<[bool; 4]>,
    pub was_playing: bool,
    /// Decks the timeline currently has running forward.
    pub running: [bool; 4],
    pub selection: Vec<u64>,
    zoom: f32,
    snap: bool,
    /// Ripple edits move every unlocked track instead of one.
    sync: bool,
    tool: TimelineTool,
    /// Track that Insert and Overwrite place the source on.
    target: u8,
    /// Audio track that takes the source's audio, if any.
    audio_target: Option<u8>,
    /// Linked selection: edits to a clip carry its linked partners.
    linked: bool,
    /// Where a rubber-band selection began, in screen points.
    marquee: Option<egui::Pos2>,
    /// A pool asset being dragged from the bin toward the timeline.
    pub(crate) bin_drag: Option<u64>,
    /// A speed being typed or dragged in the inspector: (clip, percent).
    speed_edit: Option<(u64, i32)>,
    bin_search: String,
    bin_sort: BinSort,
    /// Bin shown in the media list; `None` shows every bin.
    bin_filter: Option<String>,
    marker_name: String,
    undo: Vec<ShowSequence>,
    redo: Vec<ShowSequence>,
    pub status: String,
    drag: Option<Drag>,
    scrubbing: bool,
    clipboard: Vec<SequenceClip>,
    /// Pool assets that are single images, refreshed from the pool.
    pub(crate) stills: Vec<u64>,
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
            audio_frame: None,
            active: [None; 4],
            loaded: [None; 4],
            saved_bypass: None,
            was_playing: false,
            running: [false; 4],
            selection: Vec::new(),
            zoom: 70.0,
            snap: true,
            sync: false,
            tool: TimelineTool::Selection,
            target: 0,
            audio_target: Some(AUDIO_TRACK_BASE),
            linked: true,
            marquee: None,
            bin_drag: None,
            speed_edit: None,
            bin_search: String::new(),
            bin_sort: BinSort::Name,
            bin_filter: None,
            marker_name: "Cue".into(),
            undo: Vec::new(),
            redo: Vec::new(),
            status: String::new(),
            drag: None,
            scrubbing: false,
            clipboard: Vec::new(),
            stills: Vec::new(),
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

    fn commit(&mut self, sequence: &mut ShowSequence, mut next: ShowSequence) -> bool {
        // Every frame of a still is the same picture, so razor, head trims and
        // slips must not leave it pointing past frame zero.
        for clip in &mut next.clips {
            if self.stills.contains(&clip.asset) {
                clip.source_in = 0;
            }
        }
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
    /// Removing a track renumbers clips, so it clears the history instead.
    fn restore(sequence: &mut ShowSequence, mut snapshot: ShowSequence) -> ShowSequence {
        snapshot.tracks = sequence.tracks.clone();
        snapshot.audio_tracks = sequence.audio_tracks.clone();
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
        (0..sequence.tracks.len() as u8)
            .rev()
            .find_map(|track| sequence.at(track, self.frame))
            .map(|clip| self.group(sequence, &[clip.id]))
            .unwrap_or_default()
    }

    /// Clips an edit applies to: with linked selection, partners come along.
    fn group(&self, sequence: &ShowSequence, ids: &[u64]) -> Vec<u64> {
        if self.linked {
            sequence.with_links(ids)
        } else {
            ids.to_vec()
        }
    }

    /// Park the open sequence's history and playhead with it.
    fn park(&mut self, sequence: ShowSequence) -> ParkedSequence {
        self.selection.clear();
        self.drag = None;
        ParkedSequence {
            sequence,
            undo: std::mem::take(&mut self.undo),
            redo: std::mem::take(&mut self.redo),
            frame: self.frame,
        }
    }

    /// Open a parked sequence, restoring its history and playhead.
    fn open(&mut self, parked: ParkedSequence) -> ShowSequence {
        self.undo = parked.undo;
        self.redo = parked.redo;
        self.frame = parked.frame;
        self.fractional = 0.0;
        self.seek_requested = true;
        self.fit_requested = true;
        let has = |track: u8| parked.sequence.track(track).is_some();
        if !has(self.target) {
            self.target = 0;
        }
        if self.audio_target.is_some_and(|track| !has(track)) {
            self.audio_target = has(AUDIO_TRACK_BASE).then_some(AUDIO_TRACK_BASE);
        }
        parked.sequence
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
                        ..Default::default()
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
                let removal = match command {
                    Command::RemoveTrack(track) => Some(track),
                    _ => None,
                };
                match self.edit(&mut next, command) {
                    Ok(after) => {
                        if self.commit(sequence, next) {
                            if let Some(track) = removal {
                                // Clips above were renumbered: older snapshots no longer fit.
                                self.undo.clear();
                                self.redo.clear();
                                let fix = |target: u8| {
                                    if target > track && is_audio(target) == is_audio(track) {
                                        target - 1
                                    } else {
                                        target
                                    }
                                };
                                self.target = fix(self.target).min(sequence.tracks.len() as u8 - 1);
                                self.audio_target = self
                                    .audio_target
                                    .map(fix)
                                    .filter(|track| sequence.track(*track).is_some());
                            }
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
        let selection = self.group(next, &self.selection);
        let linked = self.linked;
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
                    for track in next.track_ids() {
                        cut |= next.split_track_at(track, frame);
                    }
                }
                next.normalize_links();
                done(cut, "No unlocked clip crosses the playhead")?;
            }
            Command::RazorAt {
                id,
                frame,
                all_tracks,
            } => {
                let mut cut = false;
                if all_tracks {
                    for track in next.track_ids() {
                        cut |= next.split_track_at(track, frame);
                    }
                } else if linked {
                    cut = next.split_linked(id, frame);
                } else {
                    cut = next.split(id, frame);
                }
                next.normalize_links();
                done(cut, "Cut must be inside an unlocked clip")?;
            }
            Command::Delete | Command::Cut => {
                if command == Command::Cut && !self.copy(next) {
                    return Err("Select a clip to cut");
                }
                let locked: Vec<u8> = next
                    .track_ids()
                    .into_iter()
                    .filter(|track| next.locked(*track))
                    .collect();
                next.clips
                    .retain(|clip| !selection.contains(&clip.id) || locked.contains(&clip.track));
                next.normalize_links();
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
                    // A linked partner may already have gone with its clip.
                    if next.clip(id).is_none() {
                        continue;
                    }
                    removed |= if linked {
                        next.ripple_delete_linked(id, self.sync)
                    } else {
                        next.ripple_delete(id, self.sync)
                    };
                }
                next.normalize_links();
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
                    let under: Vec<_> = next
                        .track_ids()
                        .into_iter()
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
                let locked: Vec<u8> = next
                    .track_ids()
                    .into_iter()
                    .filter(|track| next.locked(*track))
                    .collect();
                let enable = next
                    .clips
                    .iter()
                    .find(|clip| ids.contains(&clip.id))
                    .is_some_and(|clip| !clip.enabled);
                for clip in &mut next.clips {
                    if ids.contains(&clip.id) && !locked.contains(&clip.track) {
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
                    return Err("A destination track is locked or no longer exists");
                }
                if insert {
                    for track in next.track_ids() {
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
                let mut links: Vec<(u64, Vec<u64>)> = Vec::new();
                for mut clip in clips {
                    clip.start = frame + (clip.start - first);
                    let link = clip.link;
                    // Room is already open for an insert, so both paths just place.
                    let id = next
                        .overwrite_edit(clip)
                        .ok_or("Sequence capacity exceeded")?;
                    pasted.push(id);
                    if link != 0 {
                        match links.iter_mut().find(|(known, _)| *known == link) {
                            Some((_, ids)) => ids.push(id),
                            None => links.push((link, vec![id])),
                        }
                    }
                }
                // Clips copied as a linked group arrive linked to each other.
                for (_, ids) in links {
                    next.link(&ids);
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
                    ..Default::default()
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
            Command::Insert(clips) | Command::Overwrite(clips) => {
                let end = clips.iter().map(SequenceClip::end).max().unwrap_or(frame);
                let placed = if inserting {
                    next.insert_edits(clips, self.sync)
                } else {
                    next.overwrite_edits(clips)
                };
                if placed.is_empty() {
                    return Err("A destination track is locked or the sequence is full");
                }
                after.select = Some(placed);
                after.frame = Some(end);
            }
            Command::Link => {
                done(
                    next.link(&self.selection),
                    "Select two or more clips on unlocked tracks to link",
                )?;
            }
            Command::Unlink => {
                done(next.unlink(&self.selection), "The selection is not linked")?;
            }
            Command::AddTrack { audio } => {
                next.add_track(audio).ok_or("Track limit reached")?;
            }
            Command::SetSpeed(speed) => {
                let mut changed = false;
                for id in &selection {
                    changed |= next.set_speed(*id, speed);
                }
                done(
                    changed,
                    "Select an unlocked clip; speed is 10% to 1000%, forward or reverse",
                )?;
            }
            Command::RemoveTrack(track) => {
                done(
                    next.remove_track(track),
                    "Only an empty, unlocked track can be removed, and one video track must stay",
                )?;
            }
            _ => {}
        }
        Ok(after)
    }
}

/// Build a timeline clip from the selected pool asset and its In/Out range.
/// Sequence marks give three-point editing: In places it, In+Out caps its length.
fn assemble_stop_motion(
    sequence: &ShowSequence,
    pool: &MediaPool,
    frame: u64,
    track: u8,
) -> Result<ShowSequence, String> {
    if sequence.locked(track) {
        return Err("Unlock the target track first".into());
    }
    let mut assets: Vec<_> = pool
        .assets()
        .iter()
        .filter(|asset| {
            asset
                .path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    ["png", "jpg", "jpeg"]
                        .iter()
                        .any(|known| known.eq_ignore_ascii_case(ext))
                })
        })
        .collect();
    assets.sort_by(|a, b| {
        a.path
            .file_name()
            .cmp(&b.path.file_name())
            .then_with(|| a.path.cmp(&b.path))
    });
    if assets.is_empty() {
        return Err("Import PNG or JPEG frames into Project media first".into());
    }
    if assets.iter().any(|asset| {
        asset
            .movie
            .as_ref()
            .is_none_or(|movie| !virtual_media::is_single_image(movie))
    }) {
        return Err(
            "Some image frames are loading, offline, or unreadable; resolve them before assembling"
                .into(),
        );
    }
    if sequence.clips.len() + assets.len() > MAX_SEQUENCE_CLIPS {
        return Err("Not enough timeline clip capacity for these frames".into());
    }
    let mut next = sequence.clone();
    for (offset, asset) in assets.into_iter().enumerate() {
        let id = next.next_id();
        next.clips.push(SequenceClip {
            id,
            track,
            asset: asset.id,
            legacy_slot: None,
            name: asset.name.chars().take(128).collect(),
            start: frame + offset as u64,
            duration: 1,
            source_in: 0,
            link: 0,
            legacy_linked_audio: false,
            speed: 100,
            gain_cb: 0,
            fade_in: 0,
            fade_out: 0,
            enabled: true,
        });
    }
    next.validate().map_err(str::to_owned)?;
    Ok(next)
}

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
    let rate = sequence.rate();
    let (source_in, source_out) = if asset.still() {
        // A still has no source timeline: Out is how long it is held.
        let hold = asset.mark_out.unwrap_or(STILL_SECONDS).max(0.0);
        (0, rate.frames_round(hold).max(1))
    } else {
        let (source_in, source_out) = asset.range();
        let source_out =
            source_out.ok_or("Source duration is unknown. Set an Out point before inserting.")?;
        (
            rate.frames_round(source_in),
            rate.frames_round(source_out)
                .min(pool.source_frames(asset.id, rate).unwrap_or(u64::MAX)),
        )
    };
    let mut duration = source_out.saturating_sub(source_in);
    if duration == 0 {
        return Err("The source range has no complete frames. Adjust In and Out.");
    }
    if let (Some(start), Some(end)) = (sequence.mark_in, sequence.mark_out) {
        duration = duration.min(end.saturating_sub(start).max(1));
    }
    Ok(SequenceClip {
        id: 0,
        track,
        asset: asset.id,
        legacy_slot: None,
        name: asset.name.chars().take(128).collect(),
        start: sequence.mark_in.unwrap_or(frame),
        duration,
        source_in,
        link: 0,
        legacy_linked_audio: false,
        speed: 100,
        gain_cb: 0,
        fade_in: 0,
        fade_out: 0,
        enabled: true,
    })
}

/// The clips one source edit places: the picture on the targeted video track
/// and, when the source has audio and an audio track is targeted, its sound
/// on that track. They start together and are linked by the edit.
fn source_clips(
    sequence: &ShowSequence,
    frame: u64,
    track: u8,
    audio: Option<u8>,
    pool: &MediaPool,
) -> Result<Vec<SequenceClip>, &'static str> {
    // Audio-only media goes on the audio target alone.
    if pool
        .selected_asset()
        .is_some_and(|asset| asset.audio_only())
    {
        let track = audio
            .filter(|track| sequence.track(*track).is_some())
            .ok_or("This media is audio only. Target an audio track (click A1) to place it.")?;
        return Ok(vec![source_clip(sequence, frame, track, pool)?]);
    }
    let video = source_clip(sequence, frame, track, pool)?;
    let has_audio = pool
        .get(video.asset)
        .and_then(|asset| asset.movie.as_ref())
        .is_some_and(|movie| movie.has_audio);
    let sound = audio
        .filter(|track| has_audio && sequence.track(*track).is_some())
        .map(|track| SequenceClip {
            track,
            ..video.clone()
        });
    Ok(std::iter::once(video).chain(sound).collect())
}

/// Media to list, in order: filtered by search text (name or bin) and by
/// bin, then sorted. `bin` of `Some("")` means unfiled media only.
fn media_rows(
    pool: &MediaPool,
    search: &str,
    sort: BinSort,
    bin: Option<&str>,
    uses: &dyn Fn(u64) -> usize,
) -> Vec<u64> {
    let needle = search.trim().to_lowercase();
    let mut rows: Vec<_> = pool
        .assets()
        .iter()
        .filter(|asset| bin.is_none_or(|bin| asset.bin == bin))
        .filter(|asset| {
            needle.is_empty()
                || asset.name.to_lowercase().contains(&needle)
                || asset.bin.to_lowercase().contains(&needle)
        })
        .collect();
    match sort {
        BinSort::Name => rows.sort_by_key(|asset| asset.name.to_lowercase()),
        // Longest first; media of unknown length last.
        BinSort::Duration => rows.sort_by(|a, b| {
            b.duration()
                .unwrap_or(-1.0)
                .total_cmp(&a.duration().unwrap_or(-1.0))
        }),
        BinSort::Usage => rows.sort_by_key(|asset| std::cmp::Reverse(uses(asset.id))),
        BinSort::Imported => {}
    }
    rows.into_iter().map(|asset| asset.id).collect()
}

/// Lanes from the top: video tracks highest first, then audio tracks.
fn lanes(sequence: &ShowSequence) -> Vec<u8> {
    (0..sequence.tracks.len() as u8)
        .rev()
        .chain((0..sequence.audio_tracks.len() as u8).map(|index| AUDIO_TRACK_BASE + index))
        .collect()
}

fn rate_label(fps: u32, denominator: u32) -> String {
    match (fps, denominator) {
        (24, 1001) => "23.976 fps".into(),
        (30, 1001) => "29.97 fps (drop-frame)".into(),
        (60, 1001) => "59.94 fps (drop-frame)".into(),
        _ => format!("{fps} fps"),
    }
}

const AUDIO_COLOR: egui::Color32 = egui::Color32::from_rgb(86, 168, 132);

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

fn signed_timecode(delta: i64, rate: SequenceRate) -> String {
    format!(
        "{}{}",
        if delta < 0 { "−" } else { "+" },
        rate.timecode(delta.unsigned_abs())
    )
}

fn ruler_step(zoom: f32) -> u64 {
    [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 1800, 3600]
        .into_iter()
        .find(|seconds| *seconds as f32 * zoom >= 90.0)
        .unwrap_or(3600)
}

/// The project's sequences: pick the one open in the timeline, or manage them.
fn draw_sequences(ui: &mut egui::Ui, state: &mut UiState) {
    let names = state.sequence_names();
    let can_edit = state.session_editor.can_edit();
    let mut open = None;
    ui.horizontal_wrapped(|ui| {
        ui.strong("SEQUENCE");
        ui.add_enabled_ui(can_edit, |ui| {
            egui::ComboBox::from_id_salt("sequence-picker")
                .selected_text(names[state.active_sequence].clone())
                .show_ui(ui, |ui| {
                    for (position, name) in names.iter().enumerate() {
                        if ui
                            .selectable_label(position == state.active_sequence, name)
                            .clicked()
                        {
                            open = Some(position);
                        }
                    }
                })
                .response
                .on_disabled_hover_text(NOT_EDITABLE);
            let room = names.len() < virtual_io::MAX_SEQUENCES;
            if ui
                .add_enabled(room, egui::Button::new("New"))
                .on_hover_text("Add an empty sequence and open it")
                .clicked()
            {
                state.new_sequence(None);
            }
            if ui
                .add_enabled(room, egui::Button::new("Duplicate"))
                .on_hover_text("Copy this sequence and open the copy")
                .clicked()
            {
                let mut copy = state.sequence.clone();
                copy.name = format!("{} copy", copy.name).chars().take(128).collect();
                state.new_sequence(Some(copy));
            }
            if ui
                .add_enabled(names.len() > 1, egui::Button::new("Delete"))
                .on_hover_text("Delete this sequence. This cannot be undone.")
                .clicked()
            {
                state.delete_sequence();
            }
        });
        ui.weak(format!("{} of {}", state.active_sequence + 1, names.len()));
    });
    if let Some(position) = open {
        state.open_sequence(position);
    }
}

pub(super) fn draw(ui: &mut egui::Ui, state: &mut UiState, actions: &mut Vec<UiAction>) {
    draw_sequences(ui, state);
    let palette = state.theme.palette();
    let pool = &state.media_pool;
    let seq = &mut state.sequence;
    let ed = &mut state.session_editor;
    let monitor = &mut state.audio_monitor;
    let state_movie_preset = &mut state.movie_preset;
    let movie_progress = state.movie_progress;
    ed.stills = pool.stills();
    let fps = seq.fps;
    let seq_rate = seq.rate();
    let mut commands: Vec<Command> = Vec::new();

    ui.horizontal_wrapped(|ui| {
        ui.strong("TIMELINE");
        ui.add(
            egui::TextEdit::singleline(&mut seq.name)
                .char_limit(128)
                .desired_width(140.0),
        );
        ui.monospace(seq_rate.timecode(ed.frame));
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
        if ui
            .button("Export audio…")
            .on_hover_text("Mix this sequence's audio clips, with gains and fades, to a 48 kHz stereo WAV")
            .clicked()
        {
            actions.push(UiAction::ExportSequenceAudio);
        }
        egui::ComboBox::from_id_salt("movie-preset")
            .selected_text(state_movie_preset.label())
            .show_ui(ui, |ui| {
                for preset in virtual_media::MoviePreset::ALL {
                    ui.add_enabled_ui(preset.available().is_ok(), |ui| {
                        ui.selectable_value(state_movie_preset, preset, preset.label())
                            .on_disabled_hover_text("This machine's FFmpeg has no encoder for this");
                    });
                }
            });
        match movie_progress {
            Some((done, total)) => {
                ui.add(
                    egui::ProgressBar::new(done as f32 / total.max(1) as f32)
                        .desired_width(120.0)
                        .text(format!("{done} / {total}")),
                );
                if ui
                    .button("Cancel export")
                    .on_hover_text("Stop the movie export and remove the partial file")
                    .clicked()
                {
                    actions.push(UiAction::CancelMovieExport);
                }
            }
            None => {
                if ui
                    .button("Export movie…")
                    .on_hover_text("Render the sequence (the In/Out range when marked) with its audio to a movie, at the composition size. Rendered offline on its own GPU device: the live show keeps running. Uses the mixer's current look; master effects, modulation and output mapping are not applied.")
                    .clicked()
                {
                    actions.push(UiAction::ExportMovie);
                }
            }
        }
        ui.separator();
        ui.toggle_value(&mut monitor.enabled, "Audio")
            .on_hover_text("Play timeline audio on the default output device. Off by default. Audio plays forward at normal speed only; while it plays, the device is the timeline's clock.");
        if monitor.enabled {
            // Peak meters, falling back a little each frame.
            for level in [&mut monitor.left, &mut monitor.right] {
                let (bar, _) = ui.allocate_exact_size(egui::vec2(46.0, 7.0), egui::Sense::hover());
                ui.painter().rect_filled(bar, 1.0, palette.stroke);
                let mut lit = bar;
                lit.set_width(bar.width() * level.clamp(0.0, 1.0));
                ui.painter().rect_filled(
                    lit,
                    1.0,
                    if *level > 1.0 { palette.danger } else { AUDIO_COLOR },
                );
                *level *= 0.88;
            }
            if monitor.clipped
                && ui
                    .add(egui::Button::new(egui::RichText::new("CLIP").small().color(palette.danger)))
                    .on_hover_text("The mix went over full scale and was clipped. Lower a clip or track gain. Click to clear.")
                    .clicked()
            {
                monitor.clipped = false;
            }
            ui.weak(&monitor.device);
        }
        if !monitor.status.is_empty() {
            ui.colored_label(palette.warning, &monitor.status);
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
        ui.checkbox(&mut ed.linked, "Linked selection").on_hover_text(
            "Selecting or editing a clip carries the clips linked to it, such as its audio. Hold Alt while clicking or dragging to act on one clip only.",
        );
        ui.add_enabled_ui(ed.can_edit(), |ui| {
            if ui
                .add_enabled(seq.tracks.len() < MAX_VIDEO_TRACKS, egui::Button::new("+ Video track"))
                .on_hover_text("Add a video track on top. Route it to a deck in its header to see it in Program.")
                .clicked()
            {
                commands.push(Command::AddTrack { audio: false });
            }
            if ui
                .add_enabled(seq.audio_tracks.len() < MAX_AUDIO_TRACKS, egui::Button::new("+ Audio track"))
                .on_hover_text("Add an audio track. Right-click an empty track's lane to remove it.")
                .clicked()
            {
                commands.push(Command::AddTrack { audio: true });
            }
        });
        ui.separator();
        // Changing rate reinterprets frames; avoid silently retiming an existing edit.
        ui.add_enabled_ui(seq.clips.is_empty() && !ed.playing, |ui| {
            egui::ComboBox::from_id_salt("sequence-fps")
                .selected_text(rate_label(seq.fps, seq.fps_denominator))
                .show_ui(ui, |ui| {
                    for (fps, denominator) in SequenceRate::SUPPORTED {
                        if ui
                            .selectable_label(
                                (seq.fps, seq.fps_denominator) == (fps, denominator),
                                rate_label(fps, denominator),
                            )
                            .clicked()
                        {
                            seq.fps = fps;
                            seq.fps_denominator = denominator;
                        }
                    }
                })
                .response
                .on_disabled_hover_text("The rate is fixed once the sequence has clips, so an edit is never silently retimed");
        });
        ui.weak(seq_rate.timecode(seq.duration()));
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
                match source_clips(seq, ed.frame, ed.target, ed.audio_target, pool) {
                    Ok(clips) if insert => commands.push(Command::Insert(clips)),
                    Ok(clips) => commands.push(Command::Overwrite(clips)),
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
                seq_rate.timecode(start),
                seq_rate.timecode(end),
                seq_rate.timecode(end - start)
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
            ui.horizontal(|ui| {
                ui.weak(format!("{} clips selected", ed.selection.len()));
                if ui
                    .button("Link")
                    .on_hover_text("Edit the selected clips together")
                    .clicked()
                {
                    commands.push(Command::Link);
                }
                if ui.button("Unlink").clicked() {
                    commands.push(Command::Unlink);
                }
            });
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
                        let partners = seq.linked(c.id).len() - 1;
                        if partners > 0 {
                            ui.weak(format!("Linked to {partners} clip(s)"));
                            if ui
                                .button("Unlink")
                                .on_hover_text(
                                    "Let this clip and its partners be edited separately",
                                )
                                .clicked()
                            {
                                commands.push(Command::Unlink);
                            }
                        }
                        if is_audio(c.track)
                            && pool
                                .get(c.asset)
                                .and_then(|asset| asset.movie.as_ref())
                                .is_some_and(|movie| !movie.has_audio)
                        {
                            ui.colored_label(
                                palette.warning,
                                "No audio stream was detected in this source.",
                            );
                        }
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
                            seq_rate.timecode(c.end()),
                            seq_rate.timecode(c.source_end())
                        ));
                    });
                    ui.horizontal_wrapped(|ui| {
                        // A drag is one edit: commit when it ends, not per pixel.
                        let current = c.speed.abs();
                        let mut percent = ed
                            .speed_edit
                            .filter(|(id, _)| *id == c.id)
                            .map_or(current, |(_, percent)| percent);
                        ui.label("Speed");
                        let field = ui
                            .add(egui::DragValue::new(&mut percent).range(10..=1000).suffix("%"))
                            .on_hover_text("Keeps the same source range: slower is longer, faster is shorter. A longer clip stops at the next clip. Linked clips change together.");
                        if field.changed() {
                            ed.speed_edit = Some((c.id, percent));
                        }
                        if (field.drag_stopped() || field.lost_focus())
                            && let Some((_, percent)) = ed.speed_edit.take()
                            && percent != current
                        {
                            commands.push(Command::SetSpeed(if c.speed < 0 { -percent } else { percent }));
                        }
                        for preset in [25, 50, 100, 200, 400] {
                            if ui.small_button(format!("{preset}%")).clicked() && preset != current {
                                commands.push(Command::SetSpeed(if c.speed < 0 { -preset } else { preset }));
                            }
                        }
                        let mut reverse = c.speed < 0;
                        if ui
                            .checkbox(&mut reverse, "Reverse")
                            .on_hover_text("Play the same source range backwards. Armed playback steps a reversed clip with seeks, because decks only run forward.")
                            .changed()
                        {
                            commands.push(Command::SetSpeed(-c.speed));
                        }
                        ui.weak(format!("{} source frame(s)", c.source_used()));
                    });
                    if is_audio(c.track) {
                        ui.horizontal_wrapped(|ui| {
                            let mut decibels = f32::from(c.gain_cb) / 10.0;
                            ui.label("Gain");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut decibels)
                                        .range(-60.0..=24.0)
                                        .speed(0.1)
                                        .suffix(" dB"),
                                )
                                .changed()
                            {
                                c.gain_cb = (decibels * 10.0).round() as i16;
                            }
                            ui.label("Fade in");
                            ui.add(egui::DragValue::new(&mut c.fade_in).range(0..=c.duration));
                            ui.label("Fade out");
                            ui.add(egui::DragValue::new(&mut c.fade_out).range(0..=c.duration));
                            ui.weak("frames · linear");
                        });
                    }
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
                                .button(seq_rate.timecode(marker.frame))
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
                            ui.label("Length")
                                .on_hover_text("Frames this marker spans; 0 marks a single frame");
                            ui.add(egui::DragValue::new(&mut marker.duration).range(0..=limit(fps)));
                            egui::ComboBox::from_id_salt(("marker-color", index))
                                .width(70.0)
                                .selected_text(
                                    egui::RichText::new(
                                        virtual_core::sequence::MARKER_COLORS
                                            [usize::from(marker.color).min(7)],
                                    )
                                    .color(MARKER_SWATCHES[usize::from(marker.color).min(7)]),
                                )
                                .show_ui(ui, |ui| {
                                    for (color, name) in
                                        virtual_core::sequence::MARKER_COLORS.iter().enumerate()
                                    {
                                        ui.selectable_value(
                                            &mut marker.color,
                                            color as u8,
                                            egui::RichText::new(*name).color(MARKER_SWATCHES[color]),
                                        );
                                    }
                                });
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
                "Tools: V selection · R ripple · N roll · C razor · Y slip · U slide · A track select forward (Shift: all tracks) · S snap · drag empty lane space to rubber-band select",
                "Marks: I / O mark In / Out · X mark clip · Alt+I / Alt+O / Alt+X clear · Shift+I / Shift+O go to In / Out · M add marker · Shift+M next marker · Cmd/Ctrl+Shift+M previous",
                "Edit: , insert · . overwrite · Cmd/Ctrl+K add edit (Shift: all tracks) · Q / W ripple trim to playhead (Shift: leave the gap) · ; lift · ' extract · Delete lift clip · Shift+Delete ripple delete · Shift+E enable",
                "Tracks and links: click a V or A header to target it · click → Deck to route a video track · Cmd/Ctrl+L link / unlink the selection · Alt-click or Alt-drag acts on one clip of a linked group · right-click an empty lane to remove its track",
                "Clipboard: Cmd/Ctrl+C / X / V · Cmd/Ctrl+Shift+V paste insert · Cmd/Ctrl+A select all · Cmd/Ctrl+Shift+A deselect · Alt+Left/Right nudge (Shift: five frames) · Alt+Up/Down move to the track above / below",
                "View: = / − zoom · \\ fit sequence · Cmd/Ctrl+Z undo · Cmd/Ctrl+Shift+Z redo",
                "Source monitor: click it, then Space, J / K / L, Left/Right, Home/End, I / O and Shift+I / Shift+O act on the source. Esc or a click on the timeline returns the keys.",
                "B stays the emergency blackout, so the ripple tool is on R rather than Premiere's B.",
            ] {
                ui.small(line);
            }
        });
    ui.weak("Audio clips play when Audio is on, forward at normal speed. Export movie… renders the sequence offline.");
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
    let seq_rate = seq.rate();
    let rate = fps as f32;
    let rows = lanes(seq);
    let height = RULER + rows.len() as f32 * ROW;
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
        for (row, track) in rows.iter().copied().enumerate() {
            let top = head.top() + RULER + row as f32 * ROW;
            painter.line_segment(
                [egui::pos2(head.left(), top), egui::pos2(head.right(), top)],
                egui::Stroke::new(1.0, palette.stroke),
            );
            let audio = is_audio(track);
            let targeted = if audio {
                ed.audio_target == Some(track)
            } else {
                ed.target == track
            };
            if header
                .put(
                    egui::Rect::from_min_size(
                        egui::pos2(head.left() + 8.0, top + 3.0),
                        egui::vec2(34.0, 18.0),
                    ),
                    egui::Button::new(egui::RichText::new(track_label(track)).small())
                        .selected(targeted),
                )
                .on_hover_text(if audio {
                    "Target this track for the source's audio. Click again to place picture only."
                } else {
                    "Target this track: Insert and Overwrite place the source here"
                })
                .clicked()
            {
                if !audio {
                    ed.target = track;
                } else if targeted {
                    ed.audio_target = None;
                } else {
                    ed.audio_target = Some(track);
                }
            }
            let Some(state) = seq.track_mut(track) else {
                continue;
            };
            if !audio {
                // The four-deck bridge: which live deck shows this track.
                let (label, color) = match state.deck {
                    Some(deck) => {
                        let deck = DeckId::ALL[usize::from(deck.min(DECK_COUNT - 1))];
                        (format!("→ Deck {}", deck.label()), palette.deck_color(deck))
                    }
                    None => ("→ no deck".to_owned(), palette.muted_text),
                };
                if header
                    .put(
                        egui::Rect::from_min_size(
                            egui::pos2(head.left() + 46.0, top + 3.0),
                            egui::vec2(78.0, 18.0),
                        ),
                        egui::Button::new(egui::RichText::new(label).small().color(color)),
                    )
                    .on_hover_text("Click to route this track to the next deck, or to none. Program shows a track only through a deck; when tracks share a deck the highest one with a clip wins.")
                    .clicked()
                {
                    state.deck = match state.deck {
                        None => Some(0),
                        Some(deck) if deck + 1 < DECK_COUNT => Some(deck + 1),
                        Some(_) => None,
                    };
                    ed.seek_requested = true;
                }
            }
            if audio {
                if header
                    .put(
                        egui::Rect::from_min_size(
                            egui::pos2(head.left() + 46.0, top + 3.0),
                            egui::vec2(36.0, 18.0),
                        ),
                        egui::Button::new(egui::RichText::new("Solo").small()).selected(state.solo),
                    )
                    .on_hover_text("Hear only soloed audio tracks")
                    .clicked()
                {
                    state.solo = !state.solo;
                    ed.seek_requested = true;
                }
                let mut decibels = f32::from(state.gain_cb) / 10.0;
                if header
                    .put(
                        egui::Rect::from_min_size(
                            egui::pos2(head.left() + 84.0, top + 3.0),
                            egui::vec2(42.0, 18.0),
                        ),
                        egui::DragValue::new(&mut decibels)
                            .range(-60.0..=24.0)
                            .speed(0.1)
                            .max_decimals(1),
                    )
                    .on_hover_text("Track gain in dB")
                    .changed()
                {
                    state.gain_cb = (decibels * 10.0).round() as i16;
                    ed.seek_requested = true;
                }
            }
            let button = |column: f32| {
                egui::Rect::from_min_size(
                    egui::pos2(head.left() + 8.0 + column * 58.0, top + 23.0),
                    egui::vec2(54.0, 19.0),
                )
            };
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
                let lane_top = |track: u8| {
                    let row = rows.iter().position(|lane| *lane == track).unwrap_or(0);
                    lanes_top + row as f32 * ROW
                };
                let lane_at = |y: f32| {
                    let row = ((y - lanes_top) / ROW).floor().max(0.0) as usize;
                    rows[row.min(rows.len() - 1)]
                };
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
                        seq_rate.timecode(second * u64::from(fps)),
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
                for (row, track) in rows.iter().copied().enumerate() {
                    let top = lanes_top + row as f32 * ROW;
                    painter.line_segment(
                        [egui::pos2(rect.left(), top), egui::pos2(rect.right(), top)],
                        egui::Stroke::new(1.0, palette.stroke),
                    );
                    if view.locked(track) {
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
                        egui::pos2(x, lane_top(clip.track) + 4.0),
                        egui::vec2(w, ROW - 8.0),
                    );
                    let track = view.track(clip.track).copied().unwrap_or_default();
                    let audio = is_audio(clip.track);
                    let live = clip.enabled && !track.muted;
                    let selected = ed.selection.contains(&clip.id);
                    // Video takes its deck's colour; an unrouted track is grey.
                    let color = match track.deck {
                        _ if audio => AUDIO_COLOR,
                        Some(deck) => {
                            palette.deck_color(DeckId::ALL[usize::from(deck.min(DECK_COUNT - 1))])
                        }
                        None => palette.muted_text,
                    };
                    let linked = ed.linked && !modifiers.alt;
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
                        let asset = pool.get(clip.asset);
                        let problem = match asset.map(|asset| asset.problem()) {
                            None | Some(Some("offline")) => Some("media offline"),
                            Some(Some("loading")) => Some("loading"),
                            Some(Some(_)) => Some("media unreadable"),
                            Some(None)
                                if audio
                                    && asset
                                        .and_then(|asset| asset.movie.as_ref())
                                        .is_some_and(|movie| !movie.has_audio) =>
                            {
                                Some("no audio in source")
                            }
                            Some(None) if audio && clip.speed != 100 => {
                                Some("retimed audio is silent")
                            }
                            // The bridge shows one track per deck at a time.
                            Some(None) if !audio && track.deck.is_none() => Some("no deck"),
                            Some(None) if view.deck_conflict(clip) => Some("shares its deck"),
                            Some(None) => None,
                        };
                        let hard = !matches!(
                            problem,
                            None | Some(
                                "loading" | "no deck" | "shares its deck" | "retimed audio is silent"
                            )
                        );
                        // Waveform: one peak per two pixels across what is visible.
                        if audio
                            && clip.speed == 100
                            && let Some(peaks) = asset.and_then(|asset| asset.peaks.as_ref())
                        {
                            let span = tile.intersect(visible);
                            let half = (ROW - 12.0) / 2.0;
                            let mut x = span.left();
                            while x < span.right() {
                                let offset = f64::from((x - tile.left()) / zoom * rate);
                                let seconds =
                                    seq_rate.seconds(clip.source_in) + offset / seq_rate.fps();
                                let index = (seconds
                                    * f64::from(crate::pool::PEAKS_PER_SECOND))
                                    as usize;
                                if let Some(peak) = peaks.get(index) {
                                    let height = (f32::from(*peak) / 255.0 * half).max(0.5);
                                    painter.line_segment(
                                        [
                                            egui::pos2(x, tile.center().y - height),
                                            egui::pos2(x, tile.center().y + height),
                                        ],
                                        egui::Stroke::new(
                                            1.0,
                                            color.gamma_multiply(if live { 0.8 } else { 0.3 }),
                                        ),
                                    );
                                }
                                x += 2.0;
                            }
                        }
                        if hard {
                            painter.rect_stroke(
                                tile.shrink(2.0),
                                2.0,
                                egui::Stroke::new(1.0, palette.danger),
                                egui::StrokeKind::Inside,
                            );
                        }
                        let mut name = if clip.link != 0 {
                            format!("{} ⛓", clip.name)
                        } else {
                            clip.name.clone()
                        };
                        if clip.speed != 100 {
                            name = format!(
                                "{name} · {}{}%",
                                if clip.reversed() { "◀ " } else { "" },
                                clip.speed.abs()
                            );
                        }
                        let label = match (clip.enabled, problem) {
                            (false, _) => format!("{name} · disabled"),
                            (true, Some(problem)) => format!("{name} · {problem}"),
                            (true, None) => name,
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
                                    seq_rate.timecode(clip.source_in),
                                    seq_rate.timecode(clip.source_in + clip.duration)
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
                            TimelineTool::TrackSelect => egui::CursorIcon::Grab,
                            TimelineTool::Slip | TimelineTool::Slide => {
                                egui::CursorIcon::ResizeHorizontal
                            }
                            _ => egui::CursorIcon::ResizeColumn,
                        };
                        ui.ctx().set_cursor_icon(icon);
                    }
                    // Track select: this clip and everything after it on its
                    // track, or on every track with Shift.
                    let forward = |sequence: &ShowSequence| -> Vec<u64> {
                        sequence
                            .clips
                            .iter()
                            .filter(|other| {
                                other.start >= clip.start
                                    && (modifiers.shift || other.track == clip.track)
                                    && !sequence.locked(other.track)
                            })
                            .map(|other| other.id)
                            .collect()
                    };
                    if hit.clicked() && ed.tool == TimelineTool::TrackSelect {
                        let ids = forward(&view);
                        ed.selection = if linked { view.with_links(&ids) } else { ids };
                    } else if hit.clicked() {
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
                        } else {
                            let group = if linked {
                                view.linked(clip.id)
                            } else {
                                vec![clip.id]
                            };
                            if modifiers.shift || modifiers.command {
                                if selected {
                                    ed.selection.retain(|id| !group.contains(id));
                                } else {
                                    ed.selection.extend(group);
                                }
                            } else {
                                ed.selection = group;
                            }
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
                            TimelineTool::TrackSelect => DragKind::Move,
                            _ => DragKind::Slide,
                        };
                        if ed.tool == TimelineTool::TrackSelect {
                            let ids = forward(seq);
                            ed.selection = if linked { seq.with_links(&ids) } else { ids };
                        } else if !selected {
                            ed.selection = if linked {
                                seq.linked(clip.id)
                            } else {
                                vec![clip.id]
                            };
                        }
                        ed.drag = Some(Drag {
                            kind,
                            id: clip.id,
                            origin_frame: frame_at(pos.x),
                            origin_track: clip.track,
                            linked,
                            base: seq.clone(),
                            preview: None,
                            delta: 0,
                            tracks: 0,
                        });
                    }
                    hit.context_menu(|ui| {
                        if !ed.selection.contains(&clip.id) {
                            ed.selection = if ed.linked {
                                view.linked(clip.id)
                            } else {
                                vec![clip.id]
                            };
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
                            ("Link", Command::Link),
                            ("Unlink", Command::Unlink),
                        ] {
                            if ui.button(label).clicked() {
                                commands.push(command);
                                ui.close();
                            }
                        }
                    });
                }
                for marker in &view.markers {
                    let x = x_of(marker.frame);
                    let color = MARKER_SWATCHES[usize::from(marker.color).min(7)];
                    if marker.duration > 0 {
                        // A ranged marker is a band across the ruler.
                        painter.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(x, rect.top() + 20.0),
                                egui::pos2(x_of(marker.frame + marker.duration), lanes_top),
                            ),
                            2.0,
                            color.gamma_multiply(0.35),
                        );
                    }
                    painter.line_segment(
                        [
                            egui::pos2(x, rect.top() + 20.0),
                            egui::pos2(x, rect.bottom()),
                        ],
                        egui::Stroke::new(1.0, color.gamma_multiply(0.45)),
                    );
                    painter.text(
                        egui::pos2(x, rect.top() + 20.0),
                        egui::Align2::LEFT_TOP,
                        format!("◆ {}", marker.name),
                        egui::FontId::proportional(10.0),
                        color,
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
                    ed.context = Some((lane_at(pos.y), frame_at(pos.x).round() as u64));
                }
                response.context_menu(|ui| {
                    let Some((track, frame)) = ed.context else {
                        ui.close();
                        return;
                    };
                    ui.weak(format!("{} · {}", track_label(track), seq_rate.timecode(frame)));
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
                    let empty = seq.clips.iter().all(|clip| clip.track != track);
                    if ui
                        .add_enabled(
                            can_edit
                                && empty
                                && !seq.locked(track)
                                && (is_audio(track) || seq.tracks.len() > 1),
                            egui::Button::new(format!("Remove track {}", track_label(track))),
                        )
                        .on_hover_text("Only an empty, unlocked track can be removed. This clears the undo history, because tracks above are renumbered.")
                        .clicked()
                    {
                        commands.push(Command::RemoveTrack(track));
                        ui.close();
                    }
                });

                // Re-apply the whole gesture to the starting arrangement.
                let pointer =
                    ui.input(|input| (input.pointer.latest_pos(), input.pointer.primary_down()));
                // Rubber band: a drag that starts on empty lane space selects
                // every clip it touches.
                if response.drag_started()
                    && ed.drag.is_none()
                    && ed.tool != TimelineTool::Razor
                    && press.is_some_and(|pos| !in_ruler(pos))
                {
                    ed.marquee = press;
                }
                if let Some(origin) = ed.marquee {
                    if response.dragged()
                        && let Some(pos) = pointer.0
                    {
                        let band = egui::Rect::from_two_pos(origin, pos);
                        painter.rect_filled(band, 0.0, palette.accent.gamma_multiply(0.12));
                        painter.rect_stroke(
                            band,
                            0.0,
                            egui::Stroke::new(1.0, palette.accent),
                            egui::StrokeKind::Inside,
                        );
                        let hits: Vec<u64> = seq
                            .clips
                            .iter()
                            .filter(|clip| {
                                egui::Rect::from_min_size(
                                    egui::pos2(x_of(clip.start), lane_top(clip.track) + 4.0),
                                    egui::vec2(
                                        (clip.duration as f32 / rate * zoom).max(3.0),
                                        ROW - 8.0,
                                    ),
                                )
                                .intersects(band)
                            })
                            .map(|clip| clip.id)
                            .collect();
                        ed.selection = if ed.linked {
                            seq.with_links(&hits)
                        } else {
                            hits
                        };
                    } else if !response.drag_started() {
                        ed.marquee = None;
                    }
                }

                // Media dragged from the bin: show where it would land, and
                // place it on release. Overwrite by default; Cmd/Ctrl inserts.
                if let Some(asset) = ed.bin_drag {
                    let released = ui.input(|input| input.pointer.any_released());
                    let over = pointer
                        .0
                        .filter(|pos| visible.contains(*pos) && !in_ruler(*pos));
                    if let Some(pos) = over.filter(|_| can_edit && pool.selected == Some(asset)) {
                        let lane = lane_at(pos.y);
                        let track = if is_audio(lane) { ed.target } else { lane };
                        let mut frame = frame_at(pos.x).round() as u64;
                        if ed.snap && !modifiers.shift {
                            let mut targets: Vec<u64> = seq
                                .clips
                                .iter()
                                .flat_map(|clip| [clip.start, clip.end()])
                                .chain(seq.markers.iter().map(|marker| marker.frame))
                                .collect();
                            targets.push(ed.frame);
                            let reach = (SNAP_PIXELS / zoom * rate).ceil() as i64;
                            frame =
                                frame.saturating_add_signed(snap_delta(0, &[frame], &targets, reach));
                        }
                        // A drop lands where it is released, whatever the sequence marks say.
                        let mut plain = seq.clone();
                        plain.mark_in = None;
                        plain.mark_out = None;
                        let insert = modifiers.command;
                        let note = match source_clips(&plain, frame, track, ed.audio_target, pool) {
                            Ok(clips) => {
                                for clip in &clips {
                                    let ghost = egui::Rect::from_min_size(
                                        egui::pos2(x_of(clip.start), lane_top(clip.track) + 4.0),
                                        egui::vec2(
                                            (clip.duration as f32 / rate * zoom).max(3.0),
                                            ROW - 8.0,
                                        ),
                                    );
                                    painter.rect_filled(ghost, 3.0, palette.accent.gamma_multiply(0.25));
                                    painter.rect_stroke(
                                        ghost,
                                        3.0,
                                        egui::Stroke::new(1.5, palette.accent),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                let note = format!(
                                    "{} at {} on {}",
                                    if insert {
                                        "Insert"
                                    } else {
                                        "Overwrite (Cmd/Ctrl inserts)"
                                    },
                                    seq_rate.timecode(frame),
                                    track_label(track)
                                );
                                if released {
                                    commands.push(if insert {
                                        Command::Insert(clips)
                                    } else {
                                        Command::Overwrite(clips)
                                    });
                                }
                                note
                            }
                            Err(message) => {
                                if released {
                                    ed.status = message.into();
                                }
                                message.to_owned()
                            }
                        };
                        ui.ctx()
                            .layer_painter(egui::LayerId::new(
                                egui::Order::Tooltip,
                                ui.id().with("sequence-drop-note"),
                            ))
                            .text(
                                pos + egui::vec2(14.0, -18.0),
                                egui::Align2::LEFT_BOTTOM,
                                note,
                                egui::FontId::monospace(11.0),
                                palette.strong_text,
                            );
                    } else if released && over.is_some() && !can_edit {
                        ed.status = NOT_EDITABLE.into();
                    }
                    if released || !pointer.1 {
                        ed.bin_drag = None;
                    }
                }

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
                        let length =
                            |clip: &SequenceClip| pool.source_frames(clip.asset, seq_rate);
                        let mut next = drag.base.clone();
                        // One-clip edits carry linked partners by the same amount.
                        let each = |next: &mut ShowSequence,
                                    delta: i64,
                                    op: &dyn Fn(&mut ShowSequence, u64, i64) -> i64| {
                            if drag.linked {
                                next.edit_linked(drag.id, delta, op)
                            } else {
                                op(next, drag.id, delta)
                            }
                        };
                        let applied = match drag.kind {
                            DragKind::Move => {
                                // The lane under the pointer picks the destination
                                // track, among tracks of the dragged clip's kind.
                                let lane = lane_at(pos.y);
                                let audio = is_audio(drag.origin_track);
                                let all_audio = drag
                                    .base
                                    .clips
                                    .iter()
                                    .filter(|clip| moving.contains(&clip.id))
                                    .all(|clip| is_audio(clip.track));
                                let rows = if is_audio(lane) == audio && audio == all_audio {
                                    i16::from(lane) - i16::from(drag.origin_track)
                                } else {
                                    0
                                };
                                let (applied, tracks) =
                                    next.move_clips(&moving, delta, rows as i8);
                                drag.tracks = tracks;
                                applied
                            }
                            DragKind::Trim(edge) => each(&mut next, delta, &|s, id, d| {
                                s.trim_edge(id, edge, d, &length)
                            }),
                            DragKind::Ripple(edge) if drag.linked => {
                                next.ripple_trim_linked(drag.id, edge, delta, &length, sync)
                            }
                            DragKind::Ripple(edge) => {
                                next.ripple_trim(drag.id, edge, delta, &length, sync)
                            }
                            DragKind::Roll(edge) => each(&mut next, delta, &|s, id, d| {
                                s.roll(id, edge, d, &length)
                            }),
                            // Dragging left pulls later source frames into view.
                            DragKind::Slip => {
                                -each(&mut next, -delta, &|s, id, d| s.slip(id, d, &length))
                            }
                            DragKind::Slide => each(&mut next, delta, &|s, id, d| {
                                s.slide(id, d, &length)
                            }),
                        };
                        drag.delta = applied;
                        drag.preview = next.validate().is_ok().then_some(next);
                        let note = if let Some(preview) = &drag.preview {
                            // Trims also show the length the clip will have.
                            match (drag.kind, preview.clip(drag.id)) {
                                (
                                    DragKind::Trim(_) | DragKind::Ripple(_) | DragKind::Roll(_),
                                    Some(clip),
                                ) => format!(
                                    "{} · length {}",
                                    signed_timecode(applied, seq_rate),
                                    seq_rate.timecode(clip.duration)
                                ),
                                (DragKind::Slip, Some(clip)) => format!(
                                    "{} · source {} → {}",
                                    signed_timecode(applied, seq_rate),
                                    seq_rate.timecode(clip.source_in),
                                    seq_rate.timecode(clip.source_end())
                                ),
                                _ => signed_timecode(applied, seq_rate),
                            }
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
    /// Sequence names in bin order, the open one at `active_sequence`.
    pub(crate) fn sequence_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .parked
            .iter()
            .map(|parked| parked.sequence.name.clone())
            .collect();
        names.insert(
            self.active_sequence.min(names.len()),
            self.sequence.name.clone(),
        );
        names
    }

    /// Open the sequence at a bin position. Each keeps its own undo history
    /// and playhead. Refused while the timeline is armed or playing.
    pub(crate) fn open_sequence(&mut self, position: usize) -> bool {
        let editor = &mut self.session_editor;
        if !editor.can_edit() {
            editor.status = NOT_EDITABLE.into();
            return false;
        }
        if position == self.active_sequence || position > self.parked.len() {
            return false;
        }
        let current = editor.park(std::mem::take(&mut self.sequence));
        self.parked
            .insert(self.active_sequence.min(self.parked.len()), current);
        self.sequence = editor.open(self.parked.remove(position));
        self.active_sequence = position;
        true
    }

    /// Add a sequence after the open one and open it. `None` makes an empty
    /// one at the open sequence's rate.
    pub(crate) fn new_sequence(&mut self, sequence: Option<ShowSequence>) -> bool {
        if !self.session_editor.can_edit() || self.parked.len() + 1 >= virtual_io::MAX_SEQUENCES {
            return false;
        }
        let sequence = sequence.unwrap_or_else(|| ShowSequence {
            name: format!("Sequence {}", self.parked.len() + 2),
            fps: self.sequence.fps,
            fps_denominator: self.sequence.fps_denominator,
            ..Default::default()
        });
        let position = self.active_sequence + 1;
        self.parked.insert(
            position.min(self.parked.len()),
            ParkedSequence::new(sequence),
        );
        // The new one now sits just after the open one in bin order.
        self.open_sequence(position)
    }

    /// Delete the open sequence and open its neighbour. The last one stays.
    pub(crate) fn delete_sequence(&mut self) -> bool {
        if !self.session_editor.can_edit() || self.parked.is_empty() {
            return false;
        }
        let position = self.active_sequence.min(self.parked.len() - 1);
        let _ = self.session_editor.park(std::mem::take(&mut self.sequence));
        self.sequence = self.session_editor.open(self.parked.remove(position));
        self.active_sequence = position;
        true
    }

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
        self.session_editor.stills = self.media_pool.stills();
        // A focused Source monitor takes transport and marking keys first.
        if self.source_key(code, modifiers) {
            return true;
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
            KeyCode::KeyA if plain => {
                ed.tool = TimelineTool::TrackSelect;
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
            // Cmd/Ctrl+L links the selection, or unlinks it when it already is.
            KeyCode::KeyL if command && !alt && !shift => Some(
                if ed
                    .selection
                    .iter()
                    .any(|id| seq.clip(*id).is_some_and(|clip| clip.link != 0))
                {
                    Command::Unlink
                } else {
                    Command::Link
                },
            ),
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

/// The key is a live deck effect, not a per-clip timeline effect.
pub(super) fn draw_chroma_key(ui: &mut egui::Ui, state: &mut UiState) {
    let target = state.session_editor.target;
    // The key lives on a deck, so it follows the targeted track's routing.
    let Some(track) = state
        .sequence
        .track(target)
        .and_then(|track| track.deck)
        .map(usize::from)
        .filter(|deck| *deck < 4)
    else {
        ui.weak(format!(
            "Chroma key · {} is not routed to a deck. Route it in the track header first.",
            track_label(target)
        ));
        return;
    };
    let Some(package) = state
        .deck_effect_packages
        .iter()
        .find(|package| package.id == "chroma-key")
    else {
        ui.weak("Chroma key package is loading or unavailable.");
        return;
    };
    let slot = &mut state.deck_packages[track];
    egui::CollapsingHeader::new(format!("CHROMA KEY · {} / DECK {}", track_label(target), DeckId::ALL[track].label()))
        .show(ui, |ui| {
            ui.weak("Live deck effect · shared with Performance; not saved per clip or baked into timeline export.");
            if slot.package_id != "chroma-key" {
                let empty = slot.package_id.is_empty();
                if ui.add_enabled(empty, egui::Button::new("Add chroma key to this deck"))
                    .on_disabled_hover_text("This deck's effect package slot is occupied. Clear it in Performance first.")
                    .clicked()
                {
                    *slot = virtual_render::DeckPackageSlot {
                        package_id: package.id.clone(),
                        parameters: package.parameters.iter().map(|parameter| virtual_render::EffectParameterValue {
                            id: parameter.id.clone(), value: parameter.default,
                        }).collect(),
                        ..Default::default()
                    };
                }
                return;
            }
            ui.horizontal(|ui| {
                ui.checkbox(&mut slot.bypassed, "Bypass");
                ui.add(egui::Slider::new(&mut slot.mix, 0.0..=1.0).text("Mix"));
                if ui.button("Remove key").clicked() {
                    *slot = Default::default();
                }
            });
            if slot.package_id != "chroma-key" { return; }
            ui.horizontal(|ui| {
                ui.label("Screen color:");
                for (label, color) in [("Green", [0.0, 1.0, 0.0]), ("Blue", [0.0, 0.0, 1.0])] {
                    if ui.button(label).clicked() {
                        for (id, value) in ["key-red", "key-green", "key-blue"].into_iter().zip(color) {
                            if let Some(parameter) = slot.parameters.iter_mut().find(|parameter| parameter.id == id) {
                                parameter.value = value;
                            }
                        }
                    }
                }
            });
            for parameter in &package.parameters {
                if let Some(value) = slot.parameters.iter_mut().find(|value| value.id == parameter.id) {
                    ui.add(egui::Slider::new(&mut value.value, parameter.minimum..=parameter.maximum).text(&parameter.label));
                }
            }
        });
}

pub(super) fn draw_stop_motion(ui: &mut egui::Ui, state: &mut UiState) {
    egui::CollapsingHeader::new("STOP-MOTION · IMPORTED FRAMES").show(ui, |ui| {
        ui.weak("Build one timeline frame per imported PNG/JPEG, ordered by filename. This is a draft workflow; live playback may drop frames while media loads.");
        let ed = &mut state.session_editor;
        if ui.add_enabled(ed.can_edit(), egui::Button::new(format!("Assemble on {} at playhead", track_label(ed.target))))
            .on_disabled_hover_text("Pause and release the timeline before editing.")
            .clicked()
        {
            match assemble_stop_motion(&state.sequence, &state.media_pool, ed.frame, ed.target) {
                Ok(next) => {
                    let added = next.clips.len() - state.sequence.clips.len();
                    if ed.commit(&mut state.sequence, next) {
                        ed.go(ed.frame.saturating_add(added as u64), state.sequence.fps);
                        ed.status = format!("Added {added} stop-motion frame(s)");
                    }
                }
                Err(error) => ed.status = error,
            }
        }
    });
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
        std::iter::once(&state.sequence)
            .chain(state.parked.iter().map(|parked| &parked.sequence))
            .flat_map(|sequence| &sequence.clips)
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
    let ed = &mut state.session_editor;
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut ed.bin_search)
                .hint_text("Search name or bin")
                .desired_width(130.0),
        );
        egui::ComboBox::from_id_salt("bin-sort")
            .width(96.0)
            .selected_text(
                BinSort::ALL
                    .iter()
                    .find(|(sort, _)| *sort == ed.bin_sort)
                    .map_or("Name", |(_, label)| label),
            )
            .show_ui(ui, |ui| {
                for (sort, label) in BinSort::ALL {
                    ui.selectable_value(&mut ed.bin_sort, sort, label);
                }
            });
    });
    let mut bins: Vec<String> = pool
        .assets()
        .iter()
        .map(|asset| asset.bin.clone())
        .filter(|bin| !bin.is_empty())
        .collect();
    bins.sort();
    bins.dedup();
    // A filter on a bin that no longer exists would hide everything.
    if ed
        .bin_filter
        .as_ref()
        .is_some_and(|bin| !bin.is_empty() && !bins.contains(bin))
    {
        ed.bin_filter = None;
    }
    if !bins.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut ed.bin_filter, None, "All");
            ui.selectable_value(&mut ed.bin_filter, Some(String::new()), "Unfiled");
            for bin in &bins {
                ui.selectable_value(&mut ed.bin_filter, Some(bin.clone()), bin);
            }
        });
    }
    let rows = media_rows(
        pool,
        &ed.bin_search,
        ed.bin_sort,
        ed.bin_filter.as_deref(),
        &uses,
    );
    egui::ScrollArea::vertical()
        .id_salt("session-source-bin")
        .max_height(240.0)
        .show(ui, |ui| {
            if pool.assets().is_empty() {
                ui.weak("No media yet. Import files, or add the clips already on the decks.");
            } else if rows.is_empty() {
                ui.weak("No media matches the search or bin.");
            }
            let mut select = None;
            for asset in rows.iter().filter_map(|id| pool.get(*id)) {
                let label = match asset.problem() {
                    Some("offline") => format!("{} · offline", asset.name),
                    Some("loading") => format!("{} · loading…", asset.name),
                    Some(_) => format!("{} · unreadable", asset.name),
                    None => match asset.duration() {
                        Some(seconds) => format!("{} · {seconds:.1} s", asset.name),
                        None => asset.name.clone(),
                    },
                };
                let text = if asset.problem().is_some_and(|problem| problem != "loading") {
                    egui::RichText::new(label).color(palette.danger)
                } else {
                    egui::RichText::new(label)
                };
                ui.horizontal(|ui| {
                    let size = egui::vec2(44.0, 25.0);
                    if let Some(poster) = &asset.poster {
                        ui.add(
                            egui::Image::new((poster.id(), poster.size_vec2()))
                                .fit_to_exact_size(size)
                                .maintain_aspect_ratio(true),
                        );
                    } else {
                        let (thumb, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                        ui.painter().rect_filled(thumb, 2.0, egui::Color32::BLACK);
                    }
                    let response = ui
                        .add_sized(
                            [ui.available_width(), 25.0],
                            egui::Button::new(text)
                                .selected(pool.selected == Some(asset.id))
                                .sense(egui::Sense::click_and_drag()),
                        )
                        .on_hover_text(format!(
                            "{}\nDrag onto the timeline to overwrite; hold Cmd/Ctrl to insert.",
                            asset.path.display()
                        ));
                    if response.clicked() {
                        select = Some(asset.id);
                    }
                    if response.drag_started() {
                        select = Some(asset.id);
                        ed.bin_drag = Some(asset.id);
                    }
                });
            }
            if select.is_some() {
                pool.selected = select;
            }
        });
    if let Some(asset) = pool.selected.and_then(|id| pool.get_mut(id)) {
        ui.horizontal(|ui| {
            ui.label("Bin");
            let mut bin = asset.bin.clone();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut bin)
                        .char_limit(64)
                        .hint_text("unfiled")
                        .desired_width(130.0),
                )
                .on_hover_text("File this media in a bin. Type a new name to create one.")
                .changed()
            {
                asset.bin = bin;
            }
        });
    }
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
        .any(|clip| clip.asset == id)
        || state.parked.iter().any(|parked| parked.uses(id));
    ui.small(match (asset.duration(), used) {
        (Some(seconds), used) => format!("{seconds:.2} s · used by {used} clip(s)"),
        (None, used) => format!("used by {used} clip(s)"),
    });
    if let Some(error) = &asset.error {
        ui.colored_label(palette.danger, error);
    }
    if let Some(error) = &asset.poster_error {
        ui.colored_label(palette.warning, format!("Poster unavailable: {error}"));
    }
    let can_retry = asset.error.is_some() || asset.poster_error.is_some();
    let editable = !state.session_editor.armed && !state.session_editor.playing;
    let mut remove = false;
    ui.horizontal(|ui| {
        if can_retry
            && ui
                .add_enabled(editable, egui::Button::new("Retry"))
                .on_disabled_hover_text("Pause and release the timeline before retrying media.")
                .clicked()
        {
            pool.retry(id);
        }
        if ui
            .add_enabled(editable, egui::Button::new("Relink…"))
            .on_hover_text("Point this asset at another file. Timeline clips keep their edits.")
            .on_disabled_hover_text("Pause and release the timeline before relinking media.")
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
            link: 0,
            legacy_linked_audio: false,
            speed: 100,
            gain_cb: 0,
            fade_in: 0,
            fade_out: 0,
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
        ed.run(seq, Command::Insert(vec![item(0, 10)]));
        assert_eq!(starts(&state), vec![(0, 10), (10, 30), (40, 20)]);
        assert_eq!(state.session_editor.frame, 40);
        let (ed, seq) = (&mut state.session_editor, &mut state.sequence);
        ed.run(seq, Command::Overwrite(vec![item(0, 35)]));
        assert_eq!(starts(&state), vec![(0, 10), (10, 25), (35, 30)]);
        assert_eq!(state.session_editor.selection.len(), 1);
        state.sequence.tracks[0].locked = true;
        let before = state.sequence.clone();
        let (ed, seq) = (&mut state.session_editor, &mut state.sequence);
        ed.run(seq, Command::Overwrite(vec![item(0, 0)]));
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
                lanes.top()
                    + RULER
                    + super::lanes(&self.state.sequence)
                        .iter()
                        .position(|lane| *lane == track)
                        .unwrap() as f32
                        * ROW
                    + ROW / 2.0,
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
            has_audio: false,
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
        let token = state.media_pool.take_unrequested()[0].2;
        state.media_pool.complete(
            id,
            std::path::Path::new("/show/take.mov"),
            token,
            Ok(probed(4)),
        );
        let asset = state.media_pool.get_mut(id).unwrap();
        asset.mark_in = 1.0;
        asset.mark_out = Some(3.0);
        asset.poster_error = Some("poster decode failed".into());
        assert_eq!(
            asset.problem(),
            None,
            "poster failure must not block editing"
        );
        let clip = source_clip(&state.sequence, 45, 2, &state.media_pool).unwrap();
        assert_eq!((clip.track, clip.asset, clip.start), (2, id, 45));
        assert_eq!((clip.source_in, clip.duration), (30, 60));
        // Sequence In places it; In+Out caps the length (three-point edit).
        state.sequence.mark_in = Some(10);
        state.sequence.mark_out = Some(25);
        let clip = source_clip(&state.sequence, 45, 2, &state.media_pool).unwrap();
        assert_eq!((clip.start, clip.duration), (10, 15));
        // Trims stop at the end of the probed media: 4 s = 120 frames.
        assert_eq!(
            state.media_pool.source_frames(id, state.sequence.rate()),
            Some(120)
        );
        state.media_pool.get_mut(id).unwrap().mark_in = 4.0;
        assert!(source_clip(&state.sequence, 0, 0, &state.media_pool).is_err());
        state.media_pool.relink(id, std::path::PathBuf::new());
        assert!(source_clip(&state.sequence, 0, 0, &state.media_pool).is_err());
    }

    #[test]
    fn unknown_duration_requires_an_explicit_source_out() {
        let mut state = session(Vec::new());
        let id = state.media_pool.add("/show/take.mov".into()).unwrap();
        state.media_pool.selected = Some(id);
        let token = state.media_pool.take_unrequested()[0].2;
        let mut movie = probed(4);
        movie.duration = None;
        assert!(state.media_pool.complete(
            id,
            std::path::Path::new("/show/take.mov"),
            token,
            Ok(movie)
        ));
        assert!(
            source_clip(&state.sequence, 0, 0, &state.media_pool)
                .unwrap_err()
                .contains("Out")
        );
        state.media_pool.get_mut(id).unwrap().mark_out = Some(2.0);
        assert_eq!(
            source_clip(&state.sequence, 0, 0, &state.media_pool)
                .unwrap()
                .duration,
            60
        );
    }

    #[test]
    fn stills_insert_with_a_default_hold_and_survive_razor_and_trims() {
        let mut state = session(Vec::new());
        let path = std::path::PathBuf::from("/show/card.png");
        let id = state.media_pool.add(path.clone()).unwrap();
        let token = state.media_pool.take_unrequested()[0].2;
        let mut movie = probed(1);
        movie.path = path.clone();
        movie.container = "png_pipe".into();
        movie.duration = None;
        assert!(state.media_pool.complete(id, &path, token, Ok(movie)));
        state.media_pool.selected = Some(id);
        // No Out needed: a still is held for the default length, or for Out.
        let clip = source_clip(&state.sequence, 0, 0, &state.media_pool).unwrap();
        assert_eq!((clip.source_in, clip.duration), (0, 150));
        let asset = state.media_pool.get_mut(id).unwrap();
        asset.mark_in = 1.0;
        asset.mark_out = Some(2.0);
        let clip = source_clip(&state.sequence, 0, 0, &state.media_pool).unwrap();
        assert_eq!((clip.source_in, clip.duration), (0, 60));
        // A still never runs out, so the tail trims freely.
        assert_eq!(
            state.media_pool.source_frames(id, state.sequence.rate()),
            None
        );
        // Razor and head trims would move source In; a still stays on frame zero.
        state.session_editor.stills = state.media_pool.stills();
        state.sequence.clips.push(SequenceClip {
            asset: id,
            duration: 60,
            ..item(1, 0)
        });
        state.session_editor.frame = 20;
        state.session_editor.selection = vec![1];
        state
            .session_editor
            .run(&mut state.sequence, Command::Split);
        assert_eq!(starts(&state), vec![(0, 20), (20, 40)]);
        assert!(state.sequence.clips.iter().all(|clip| clip.source_in == 0));
        let mut next = state.sequence.clone();
        let tail = next.at(0, 30).unwrap().id;
        assert_eq!(next.trim_edge(tail, Edge::Head, 5, &|_| None), 5);
        assert!(state.session_editor.commit(&mut state.sequence, next));
        assert_eq!(starts(&state), vec![(0, 20), (25, 35)]);
        assert!(state.sequence.clips.iter().all(|clip| clip.source_in == 0));
    }

    #[test]
    fn clicking_a_monitor_chooses_where_transport_keys_go() {
        let mut state = session(vec![item(1, 0)]);
        let path = std::path::PathBuf::from("/show/take.mov");
        let id = state.media_pool.add(path.clone()).unwrap();
        let token = state.media_pool.take_unrequested()[0].2;
        assert!(state.media_pool.complete(id, &path, token, Ok(probed(4))));
        state.media_pool.selected = Some(id);
        state.audition_tick(std::time::Instant::now());
        let ctx = egui::Context::default();
        let click = |state: &mut UiState, position: egui::Pos2| {
            for pressed in [true, false] {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1600.0, 1000.0),
                    )),
                    events: vec![
                        egui::Event::PointerMoved(position),
                        egui::Event::PointerButton {
                            pos: position,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| {
                    super::super::monitors::draw_session(ui, state);
                    draw(ui, state, &mut Vec::new());
                });
            }
        };
        // Timeline keys by default.
        assert!(key(&mut state, KeyCode::ArrowRight));
        assert_eq!(state.session_editor.frame, 1);
        // The Source picture is at the top left of the monitors.
        click(&mut state, egui::pos2(60.0, 80.0));
        assert!(state.audition.focused);
        assert!(key(&mut state, KeyCode::ArrowRight));
        assert_eq!(state.session_editor.frame, 1);
        assert!(state.audition.position > 0.0);
        // Space plays the source only; Insert still reaches the timeline.
        assert!(key(&mut state, KeyCode::Space));
        assert!(state.audition.playing && !state.session_editor.playing);
        assert!(key(&mut state, KeyCode::KeyK));
        // Clicking the timeline gives the keys back.
        click(&mut state, egui::pos2(800.0, 700.0));
        assert!(!state.audition.focused);
        assert!(key(&mut state, KeyCode::ArrowRight));
        assert_eq!(state.session_editor.frame, 2);
    }

    /// A session whose pool holds one probed four-second file with audio.
    fn with_source(audio: bool) -> (UiState, u64) {
        let mut state = session(Vec::new());
        let path = std::path::PathBuf::from("/show/take.mov");
        let id = state.media_pool.add(path.clone()).unwrap();
        let token = state.media_pool.take_unrequested()[0].2;
        let mut movie = probed(4);
        movie.has_audio = audio;
        assert!(state.media_pool.complete(id, &path, token, Ok(movie)));
        state.media_pool.selected = Some(id);
        (state, id)
    }

    fn place(state: &mut UiState, insert: bool) {
        let ed = &state.session_editor;
        let clips = source_clips(
            &state.sequence,
            ed.frame,
            ed.target,
            ed.audio_target,
            &state.media_pool,
        )
        .unwrap();
        let command = if insert {
            Command::Insert(clips)
        } else {
            Command::Overwrite(clips)
        };
        state.session_editor.run(&mut state.sequence, command);
    }

    #[test]
    fn source_edits_place_linked_picture_and_sound_and_edit_them_together() {
        let (mut state, _) = with_source(true);
        place(&mut state, true);
        let tracks: Vec<u8> = state.sequence.clips.iter().map(|c| c.track).collect();
        assert_eq!(tracks, vec![0, AUDIO_TRACK_BASE]);
        let (video, audio) = (state.sequence.clips[0].id, state.sequence.clips[1].id);
        assert_eq!(state.sequence.linked(video), vec![video, audio]);
        // Both are selected and the playhead sits after them.
        assert_eq!(state.session_editor.selection, vec![video, audio]);
        assert_eq!(state.session_editor.frame, 120);
        // A second insert at the head pushes both tracks, keeping sync.
        state.session_editor.frame = 0;
        place(&mut state, true);
        assert_eq!(state.sequence.clip(video).unwrap().start, 120);
        assert_eq!(state.sequence.clip(audio).unwrap().start, 120);
        // Razor with only the picture selected still cuts its sound.
        state.session_editor.selection = vec![video];
        state.session_editor.frame = 150;
        state
            .session_editor
            .run(&mut state.sequence, Command::Split);
        assert_eq!(state.sequence.clips.len(), 6);
        let right = state.sequence.at(0, 160).unwrap();
        let partner = state.sequence.at(AUDIO_TRACK_BASE, 160).unwrap();
        assert_eq!((right.start, partner.start), (150, 150));
        assert_eq!(state.sequence.linked(right.id), vec![right.id, partner.id]);
        assert_ne!(right.link, state.sequence.clip(video).unwrap().link);
        // Ripple delete of the picture takes the sound and closes both tracks.
        state.session_editor.selection = vec![video];
        state
            .session_editor
            .run(&mut state.sequence, Command::RippleDelete);
        assert_eq!(state.sequence.clips.len(), 4);
        assert_eq!(state.sequence.at(0, 125).unwrap().start, 120);
        assert_eq!(state.sequence.at(AUDIO_TRACK_BASE, 125).unwrap().start, 120);
        // One undo restores the pair.
        state.session_editor.run(&mut state.sequence, Command::Undo);
        assert_eq!(state.sequence.clips.len(), 6);
        // Copy and paste keeps the pair linked to each other, not to the original.
        let ids = state.sequence.linked(video);
        state.session_editor.selection = ids.clone();
        state.session_editor.run(&mut state.sequence, Command::Copy);
        state.session_editor.frame = 400;
        state
            .session_editor
            .run(&mut state.sequence, Command::Paste { insert: false });
        let pasted = state.session_editor.selection.clone();
        assert_eq!(pasted.len(), 2);
        assert_eq!(state.sequence.linked(pasted[0]), pasted);
        assert_ne!(
            state.sequence.clip(pasted[0]).unwrap().link,
            state.sequence.clip(video).unwrap().link
        );
        // With linked selection off, an edit touches one clip only.
        state.session_editor.linked = false;
        state.session_editor.selection = vec![pasted[0]];
        state
            .session_editor
            .run(&mut state.sequence, Command::Delete);
        assert!(state.sequence.clip(pasted[0]).is_none());
        // Its partner stays, and a link of one is no link.
        assert_eq!(state.sequence.clip(pasted[1]).unwrap().link, 0);
        assert!(state.sequence.validate().is_ok());
    }

    #[test]
    fn audio_target_and_silent_sources_decide_whether_sound_is_placed() {
        // No audio stream: picture only.
        let (mut state, _) = with_source(false);
        place(&mut state, false);
        assert_eq!(state.sequence.clips.len(), 1);
        assert_eq!(state.sequence.clips[0].link, 0);
        // Audio target off: picture only, by choice.
        let (mut state, _) = with_source(true);
        state.session_editor.audio_target = None;
        place(&mut state, false);
        assert_eq!(state.sequence.clips.len(), 1);
        // A locked audio target refuses the whole edit instead of half of it.
        let (mut state, _) = with_source(true);
        state.session_editor.audio_target = Some(AUDIO_TRACK_BASE + 2);
        state.sequence.audio_tracks[2].locked = true;
        place(&mut state, true);
        assert!(state.sequence.clips.is_empty());
        assert!(!state.session_editor.status.is_empty());
        state.sequence.audio_tracks[2].locked = false;
        place(&mut state, true);
        assert_eq!(state.sequence.clips[1].track, AUDIO_TRACK_BASE + 2);
    }

    fn linked_pair() -> Rig {
        let mut rig = Rig::new(vec![
            item(1, 30),
            SequenceClip {
                track: AUDIO_TRACK_BASE,
                ..item(2, 30)
            },
        ]);
        assert!(rig.state.sequence.link(&[1, 2]));
        rig.frame();
        rig
    }

    #[test]
    fn pointer_edits_carry_linked_audio_unless_alt_is_held() {
        let mut rig = linked_pair();
        // A click on the picture selects the pair.
        rig.click(rig.at(0, 45.0));
        assert_eq!(rig.state.session_editor.selection, vec![1, 2]);
        // Dragging the picture moves its sound with it.
        rig.drag(rig.at(0, 45.0), rig.at(0, 105.0));
        assert_eq!((rig.clip(1).0, rig.clip(2).0), (90, 90));
        // The audio lane is a real lane: dragging the sound moves the picture.
        rig.drag(
            rig.at(AUDIO_TRACK_BASE, 100.0),
            rig.at(AUDIO_TRACK_BASE, 70.0),
        );
        assert_eq!((rig.clip(1).0, rig.clip(2).0), (60, 60));
        // Trimming the picture's tail trims the sound by the same amount.
        rig.drag(rig.at(0, 89.5), rig.at(0, 79.5));
        assert_eq!((rig.clip(1).1, rig.clip(2).1), (20, 20));
        // Moving the pair up a lane moves the picture only; sound keeps its track.
        rig.drag(rig.at(0, 70.0), rig.at(2, 70.0));
        let track = |rig: &Rig, id| rig.state.sequence.clip(id).unwrap().track;
        assert_eq!((track(&rig, 1), track(&rig, 2)), (2, AUDIO_TRACK_BASE));
        // One undo step per gesture, however many clips it touched.
        rig.state
            .session_editor
            .run(&mut rig.state.sequence, Command::Undo);
        assert_eq!((track(&rig, 1), rig.clip(1).1, rig.clip(2).1), (0, 20, 20));
        // Linked selection off: the same drag is an L-cut on the picture alone.
        rig.state.session_editor.linked = false;
        rig.click(rig.at(0, 70.0));
        assert_eq!(rig.state.session_editor.selection, vec![1]);
        rig.drag(rig.at(0, 79.5), rig.at(0, 74.5));
        assert_eq!((rig.clip(1).1, rig.clip(2).1), (15, 20));
        // The pair stays linked although it is no longer the same length.
        assert_eq!(rig.state.sequence.linked(1), vec![1, 2]);
    }

    #[test]
    fn tracks_are_added_routed_used_and_removed() {
        let mut rig = Rig::new(vec![item(1, 30)]);
        let lanes_before = rig.state.session_editor.lanes.unwrap().height();
        let run = |rig: &mut Rig, command| {
            rig.state
                .session_editor
                .run(&mut rig.state.sequence, command);
            rig.frame();
        };
        run(&mut rig, Command::AddTrack { audio: false });
        run(&mut rig, Command::AddTrack { audio: true });
        assert_eq!(rig.state.sequence.tracks.len(), 5);
        assert_eq!(rig.state.sequence.audio_tracks.len(), 5);
        // Two more lanes are drawn.
        let lanes_after = rig.state.session_editor.lanes.unwrap().height();
        assert_eq!(lanes_after - lanes_before, 2.0 * ROW);
        // Drag the clip from V1 up to the new V5.
        rig.drag(rig.at(0, 45.0), rig.at(4, 45.0));
        assert_eq!(rig.state.sequence.clip(1).unwrap().track, 4);
        // V5 is unrouted: no deck shows it until it is routed.
        assert!((0..4).all(|deck| rig.state.sequence.playable_on_deck(deck, 40).is_none()));
        rig.state.sequence.tracks[4].deck = Some(1);
        assert_eq!(rig.state.sequence.playable_on_deck(1, 40).unwrap().id, 1);
        // A track with clips cannot be removed; an empty one can.
        run(&mut rig, Command::RemoveTrack(4));
        assert_eq!(rig.state.sequence.tracks.len(), 5);
        assert!(!rig.state.session_editor.status.is_empty());
        rig.state.session_editor.target = 4;
        run(&mut rig, Command::RemoveTrack(2));
        assert_eq!(rig.state.sequence.tracks.len(), 4);
        // The clip and the target follow their track down; history is cleared
        // because older snapshots use the old numbering.
        assert_eq!(rig.state.sequence.clip(1).unwrap().track, 3);
        assert_eq!(rig.state.session_editor.target, 3);
        assert_eq!(rig.state.sequence.tracks[3].deck, Some(1));
        assert!(rig.state.session_editor.undo.is_empty());
        run(&mut rig, Command::RemoveTrack(AUDIO_TRACK_BASE + 4));
        assert_eq!(rig.state.sequence.audio_tracks.len(), 4);
        assert!(rig.state.sequence.validate().is_ok());
        // Undo after adding a track keeps the track and restores the clips.
        run(&mut rig, Command::AddTrack { audio: false });
        rig.state.session_editor.selection = vec![1];
        run(&mut rig, Command::NudgeTrack(1));
        assert_eq!(rig.state.sequence.clip(1).unwrap().track, 4);
        run(&mut rig, Command::Undo);
        assert_eq!(rig.state.sequence.clip(1).unwrap().track, 3);
        assert_eq!(rig.state.sequence.tracks.len(), 5);
    }

    #[test]
    fn sequences_switch_with_their_own_history_and_guard_shared_media() {
        let (mut state, asset) = with_source(true);
        place(&mut state, true);
        state.sequence.name = "Main".into();
        state.session_editor.frame = 60;
        // A new sequence opens empty at the same rate, after the current one.
        assert!(state.new_sequence(None));
        assert_eq!(state.sequence_names(), vec!["Main", "Sequence 2"]);
        assert_eq!(state.active_sequence, 1);
        assert!(state.sequence.clips.is_empty());
        assert!(state.session_editor.undo.is_empty());
        assert_eq!(state.session_editor.frame, 0);
        // The parked sequence still counts as using its media.
        assert!(state.parked[0].uses(asset));
        let ctx = egui::Context::default();
        let bank = ClipBank::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_bin(ui, &mut state, &bank, &mut Vec::new());
            draw(ui, &mut state, &mut Vec::new());
        });
        assert_eq!(state.media_pool.assets().len(), 1);
        // Back to Main: its clips, playhead and undo history are as they were.
        assert!(state.open_sequence(0));
        assert_eq!(
            (state.sequence.clips.len(), state.session_editor.frame),
            (2, 60)
        );
        state.session_editor.run(&mut state.sequence, Command::Undo);
        assert!(state.sequence.clips.is_empty());
        state.session_editor.run(&mut state.sequence, Command::Redo);
        // Duplicate, edit the copy, and the original is untouched.
        let copy = state.sequence.clone();
        assert!(state.new_sequence(Some(copy)));
        assert_eq!(state.active_sequence, 1);
        state
            .session_editor
            .run(&mut state.sequence, Command::SelectAll);
        state
            .session_editor
            .run(&mut state.sequence, Command::Delete);
        assert!(state.sequence.clips.is_empty());
        assert_eq!(state.parked[0].sequence.clips.len(), 2);
        // Switching is refused while the timeline is armed.
        state.session_editor.armed = true;
        assert!(!state.open_sequence(0) && !state.new_sequence(None) && !state.delete_sequence());
        state.session_editor.armed = false;
        // Deleting opens a neighbour; the last sequence cannot be deleted.
        assert!(state.delete_sequence());
        assert!(state.delete_sequence());
        assert_eq!(state.sequence_names().len(), 1);
        assert!(!state.delete_sequence());
        // The project file carries every sequence and which one is open.
        assert!(state.new_sequence(None));
        assert!(state.open_sequence(0));
        let names = state.sequence_names();
        assert_eq!(state.active_sequence, 0);
        assert_eq!(names.len(), 2);
    }

    #[test]
    fn fractional_rate_sequences_place_exact_frames_and_show_drop_frame() {
        let (mut state, id) = with_source(false);
        state.sequence.fps_denominator = 1001;
        assert_eq!(rate_label(30, 1001), "29.97 fps (drop-frame)");
        // Four seconds of media hold 119 whole frames at 29.97, not 120.
        assert_eq!(
            state.media_pool.source_frames(id, state.sequence.rate()),
            Some(119)
        );
        let asset = state.media_pool.get_mut(id).unwrap();
        asset.mark_in = 1.0;
        asset.mark_out = Some(3.0);
        let clip = source_clip(&state.sequence, 0, 0, &state.media_pool).unwrap();
        // One second is 29.97 frames: marks land on the nearest frame.
        assert_eq!((clip.source_in, clip.duration), (30, 60));
        state.media_pool.get_mut(id).unwrap().mark_out = None;
        let clip = source_clip(&state.sequence, 0, 0, &state.media_pool).unwrap();
        assert_eq!(clip.source_in + clip.duration, 119);
        assert_eq!(state.sequence.timecode(1800), "00:01:00;02");
        // The whole editor draws at this rate, including the rate picker.
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            super::super::monitors::draw_session(ui, &mut state);
            draw(ui, &mut state, &mut Vec::new());
        });
        assert!(state.sequence.validate().is_ok());
    }

    #[test]
    fn rubber_band_and_track_select_pick_groups_of_clips() {
        let far = |id, start, track| SequenceClip {
            track,
            ..item(id, start)
        };
        let mut rig = Rig::new(vec![
            item(1, 0),
            item(2, 60),
            item(3, 120),
            far(4, 60, 1),
            far(5, 150, 2),
        ]);
        // A band dragged over empty space on V2 down into V1 takes what it touches.
        let from = rig.at(1, 40.0) + egui::vec2(0.0, -10.0);
        rig.drag(from, rig.at(0, 100.0));
        let mut picked = rig.state.session_editor.selection.clone();
        picked.sort_unstable();
        assert_eq!(picked, vec![2, 4]);
        assert!(rig.state.session_editor.marquee.is_none());
        // Nothing moved: a band is a selection, not an edit.
        assert_eq!((rig.clip(2).0, rig.clip(4).0), (60, 60));
        assert!(rig.state.session_editor.undo.is_empty());
        // Track select: the clicked clip and everything after it on its track.
        rig.state.session_editor.tool = TimelineTool::TrackSelect;
        rig.click(rig.at(0, 75.0));
        assert_eq!(rig.state.session_editor.selection, vec![2, 3]);
        // Dragging with the tool moves that whole run and leaves the rest.
        rig.drag(rig.at(0, 75.0), rig.at(0, 105.0));
        assert_eq!((rig.clip(1).0, rig.clip(2).0, rig.clip(3).0), (0, 90, 150));
        assert_eq!(rig.clip(4).0, 60);
        // The A key picks the tool; Cmd+A still selects all.
        rig.state.session_editor.tool = TimelineTool::Selection;
        assert!(key(&mut rig.state, KeyCode::KeyA));
        assert_eq!(rig.state.session_editor.tool, TimelineTool::TrackSelect);
        assert!(rig.state.session_key(KeyCode::KeyA, ModifiersState::SUPER));
        assert_eq!(rig.state.session_editor.selection.len(), 5);
    }

    #[test]
    fn media_dragged_from_the_bin_lands_where_it_is_dropped() {
        let (state, asset) = with_source(true);
        let mut rig = Rig {
            ctx: egui::Context::default(),
            state,
            events: Vec::new(),
        };
        rig.state.sequence.clips = vec![SequenceClip {
            asset,
            ..item(1, 0)
        }];
        // Sequence marks do not redirect a drop.
        rig.state.sequence.mark_in = Some(500);
        rig.frame();
        // The press happens in the bin, away from the lanes; the pointer then
        // travels to the timeline with the button held and releases there.
        let drop = |rig: &mut Rig, pos: egui::Pos2| {
            let away = egui::pos2(1590.0, 990.0);
            rig.hover(away);
            rig.button(away, true);
            rig.state.session_editor.bin_drag = Some(asset);
            rig.hover(pos);
            assert_eq!(rig.state.session_editor.bin_drag, Some(asset));
            rig.button(pos, false);
            rig.frame();
            assert_eq!(rig.state.session_editor.bin_drag, None);
        };
        // Dropped on V2 at frame 60: picture there, linked sound on A1.
        let pos = rig.at(1, 60.0);
        drop(&mut rig, pos);
        let placed = rig.state.sequence.at(1, 70).expect("picture on V2");
        assert_eq!((placed.start, placed.duration), (60, 120));
        let sound = rig
            .state
            .sequence
            .at(AUDIO_TRACK_BASE, 70)
            .expect("sound on A1");
        assert_eq!(
            rig.state.sequence.linked(placed.id),
            vec![placed.id, sound.id]
        );
        assert_eq!(rig.clip(1), (0, 30, 0));
        // Overwriting on V1 near the existing clip's end snaps to that edit.
        let pos = rig.at(0, 31.0);
        drop(&mut rig, pos);
        assert_eq!(rig.state.sequence.at(0, 40).unwrap().start, 30);
        assert_eq!(rig.clip(1), (0, 30, 0));
        // One undo removes the whole drop.
        rig.state
            .session_editor
            .run(&mut rig.state.sequence, Command::Undo);
        assert!(rig.state.sequence.at(0, 40).is_none());
        // Armed: the drop is refused and says why.
        rig.state.session_editor.armed = true;
        let before = rig.state.sequence.clone();
        let pos = rig.at(2, 10.0);
        drop(&mut rig, pos);
        assert_eq!(rig.state.sequence, before);
        assert!(!rig.state.session_editor.status.is_empty());
        // Offline media cannot be dropped either; relinked, it can again.
        rig.state.session_editor.armed = false;
        rig.state.session_editor.status.clear();
        rig.state
            .media_pool
            .relink(asset, std::path::PathBuf::new());
        let pos = rig.at(2, 10.0);
        drop(&mut rig, pos);
        assert_eq!(rig.state.sequence, before);
        assert!(rig.state.session_editor.status.contains("offline"));
        let path = std::path::PathBuf::from("/show/retake.mov");
        rig.state.media_pool.relink(asset, path.clone());
        let token = rig.state.media_pool.take_unrequested()[0].2;
        let mut movie = probed(2);
        movie.path = path.clone();
        assert!(
            rig.state
                .media_pool
                .complete(asset, &path, token, Ok(movie))
        );
        drop(&mut rig, pos);
        // The relinked file is two seconds long and has no audio: picture only.
        let placed = rig.state.sequence.at(2, 20).expect("picture on V3");
        assert_eq!((placed.start, placed.duration, placed.link), (10, 60, 0));
    }

    #[test]
    fn speed_and_reverse_apply_to_linked_clips_as_one_undo_step() {
        let (mut state, _) = with_source(true);
        place(&mut state, true);
        let (video, audio) = (state.sequence.clips[0].id, state.sequence.clips[1].id);
        state.session_editor.selection = vec![video];
        let run = |state: &mut UiState, command| {
            state.session_editor.run(&mut state.sequence, command);
        };
        run(&mut state, Command::SetSpeed(200));
        for id in [video, audio] {
            let clip = state.sequence.clip(id).unwrap();
            assert_eq!(
                (clip.speed, clip.duration, clip.source_used()),
                (200, 60, 120)
            );
        }
        run(&mut state, Command::SetSpeed(-200));
        assert!(state.sequence.clip(audio).unwrap().reversed());
        assert_eq!(state.sequence.clip(video).unwrap().source_at(0), 119);
        // Two edits, two undo steps, each restoring both clips.
        run(&mut state, Command::Undo);
        assert_eq!(state.sequence.clip(audio).unwrap().speed, 200);
        run(&mut state, Command::Undo);
        assert_eq!(state.sequence.clip(video).unwrap().duration, 120);
        // Out of range is refused with a message; nothing changes.
        run(&mut state, Command::SetSpeed(5));
        assert_eq!(state.sequence.clip(video).unwrap().speed, 100);
        assert!(!state.session_editor.status.is_empty());
        // The inspector, clip labels and markers draw for a retimed clip.
        run(&mut state, Command::SetSpeed(-50));
        state.sequence.markers.push(SequenceMarker {
            frame: 10,
            name: "Range".into(),
            duration: 40,
            color: 4,
        });
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw(ui, &mut state, &mut Vec::new());
        });
        assert!(state.sequence.validate().is_ok());
        assert_eq!(state.sequence.markers[0].duration, 40);
    }

    #[test]
    fn bin_lists_search_sort_and_file_media_without_touching_the_edit() {
        let mut state = session(Vec::new());
        for (path, seconds, bin) in [
            ("/show/Crowd wide.mov", 12, "B-roll"),
            ("/show/interview A.mov", 90, "Interviews"),
            ("/show/Title card.mov", 4, ""),
            ("/show/crowd close.mov", 30, "B-roll"),
        ] {
            let path = std::path::PathBuf::from(path);
            let id = state.media_pool.add(path.clone()).unwrap();
            let mut movie = probed(seconds);
            movie.path = path.clone();
            let token = state
                .media_pool
                .take_unrequested()
                .into_iter()
                .find(|request| request.0 == id)
                .unwrap()
                .2;
            assert!(state.media_pool.complete(id, &path, token, Ok(movie)));
            state.media_pool.get_mut(id).unwrap().bin = bin.into();
        }
        let uses = |id: u64| usize::from(id == 3) * 2;
        let names = |rows: Vec<u64>| -> Vec<String> {
            rows.iter()
                .map(|id| state.media_pool.get(*id).unwrap().name.clone())
                .collect()
        };
        let pool = &state.media_pool;
        // Name order ignores case.
        assert_eq!(
            names(media_rows(pool, "", BinSort::Name, None, &uses)),
            [
                "crowd close.mov",
                "Crowd wide.mov",
                "interview A.mov",
                "Title card.mov"
            ]
        );
        // Search matches a name or a bin, whatever the case.
        assert_eq!(
            media_rows(pool, "CROWD", BinSort::Imported, None, &uses),
            vec![1, 4]
        );
        assert_eq!(
            media_rows(pool, "interv", BinSort::Imported, None, &uses),
            vec![2]
        );
        assert_eq!(
            media_rows(pool, "b-roll", BinSort::Imported, None, &uses),
            vec![1, 4]
        );
        // Bin filter: one bin, or unfiled media only.
        assert_eq!(
            media_rows(pool, "", BinSort::Imported, Some("B-roll"), &uses),
            vec![1, 4]
        );
        assert_eq!(
            media_rows(pool, "", BinSort::Imported, Some(""), &uses),
            vec![3]
        );
        // Longest first, and most used first.
        assert_eq!(
            media_rows(pool, "", BinSort::Duration, None, &uses),
            vec![2, 4, 1, 3]
        );
        assert_eq!(media_rows(pool, "", BinSort::Usage, None, &uses)[0], 3);
        // The panel draws with a search, a bin filter and no matches.
        let bank = ClipBank::default();
        let ctx = egui::Context::default();
        for (search, filter) in [
            ("", None),
            ("crowd", Some("B-roll")),
            ("zzz", None),
            ("", Some("Gone")),
        ] {
            state.session_editor.bin_search = search.into();
            state.session_editor.bin_filter = filter.map(String::from);
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                draw_bin(ui, &mut state, &bank, &mut Vec::new());
            });
        }
        // A filter on a bin that does not exist falls back to All.
        assert_eq!(state.session_editor.bin_filter, None);
        // Bins are saved with the project media.
        let saved = state.media_pool.to_project();
        assert_eq!(saved[1].bin, "Interviews");
        let reloaded = crate::pool::MediaPool::from_project(&saved);
        assert_eq!(reloaded.get(4).unwrap().bin, "B-roll");
    }

    #[test]
    fn audio_only_media_goes_to_the_audio_target_and_audio_controls_draw() {
        let (mut state, id) = with_source(true);
        // Sound with no picture.
        let movie = state
            .media_pool
            .get_mut(id)
            .unwrap()
            .movie
            .as_mut()
            .unwrap();
        movie.visible_extent = [0, 0];
        assert!(state.media_pool.get(id).unwrap().audio_only());
        // It lands on the targeted audio track, alone and unlinked.
        state.session_editor.audio_target = Some(AUDIO_TRACK_BASE + 1);
        place(&mut state, false);
        assert_eq!(state.sequence.clips.len(), 1);
        let clip = state.sequence.clips[0].clone();
        assert_eq!(
            (clip.track, clip.link, clip.duration),
            (AUDIO_TRACK_BASE + 1, 0, 120)
        );
        // With no audio track targeted there is nowhere to put it.
        state.session_editor.audio_target = None;
        let refused = source_clips(&state.sequence, 0, 0, None, &state.media_pool);
        assert!(refused.unwrap_err().contains("audio only"));
        // It has no picture to audition in the Source monitor.
        assert!(
            crate::audition::SourceAudition::playable(state.media_pool.get(id).unwrap()).is_none()
        );
        // Gain, fades, solo, track gain, a waveform and the meters all draw,
        // and what they show is what the mixer will play.
        state.sequence.clips[0].gain_cb = -60;
        state.sequence.clips[0].fade_in = 15;
        state.sequence.audio_tracks[1].solo = true;
        state.sequence.audio_tracks[1].gain_cb = 30;
        assert!(state.media_pool.set_peaks(
            id,
            std::path::Path::new("/show/take.mov"),
            (0..200).map(|index| index as u8).collect(),
        ));
        state.audio_monitor.enabled = true;
        state.audio_monitor.left = 1.4;
        state.audio_monitor.clipped = true;
        state.audio_monitor.device = "Test output · 48000 Hz · 2 ch".into();
        state.session_editor.selection = vec![clip.id];
        let ctx = egui::Context::default();
        let bank = ClipBank::default();
        for _ in 0..2 {
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                super::super::monitors::draw_session(ui, &mut state);
                draw_bin(ui, &mut state, &bank, &mut Vec::new());
                draw(ui, &mut state, &mut Vec::new());
            });
        }
        assert!(state.sequence.validate().is_ok());
        // Drawing changed nothing in the edit; the meter fell back.
        assert_eq!(state.sequence.clips[0].gain_cb, -60);
        assert!(state.audio_monitor.left < 1.4 && state.audio_monitor.enabled);
        let voices = virtual_core::sequence_audio::voices(&state.sequence, 48_000);
        assert_eq!(voices.len(), 1);
        assert!((voices[0].gain - 10.0_f32.powf(-0.15)).abs() < 1e-4);
        assert_eq!(voices[0].fade_in, 24_000);
        // A retimed audio clip is silent and the mixer leaves it out.
        state
            .session_editor
            .run(&mut state.sequence, Command::SetSpeed(50));
        assert!(virtual_core::sequence_audio::voices(&state.sequence, 48_000).is_empty());
        // Razor keeps the outer fade on each piece and none at the cut.
        state.session_editor.run(&mut state.sequence, Command::Undo);
        state.sequence.clips[0].fade_out = 10;
        state.session_editor.frame = 60;
        state
            .session_editor
            .run(&mut state.sequence, Command::Split);
        let fades: Vec<_> = state
            .sequence
            .clips
            .iter()
            .map(|clip| (clip.start, clip.fade_in, clip.fade_out))
            .collect();
        assert_eq!(fades, vec![(0, 15, 0), (60, 0, 10)]);
    }

    #[test]
    fn program_monitor_and_toolbar_draw_preview_export_progress_and_errors() {
        let (mut state, _) = with_source(true);
        place(&mut state, true);
        let ctx = egui::Context::default();
        let draw_all = |state: &mut UiState| {
            let mut actions = Vec::new();
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                super::super::monitors::draw_session(ui, state);
                draw(ui, state, &mut actions);
            });
            actions
        };
        // No preview yet, a preview error, an export in progress, and armed.
        assert!(draw_all(&mut state).is_empty());
        state.sequence_preview.error = Some("V1 · take.mov: media is offline; relink it".into());
        state.movie_progress = Some((12, 45));
        assert!(draw_all(&mut state).is_empty());
        state.session_editor.armed = true;
        state.movie_preset = virtual_media::MoviePreset::Lossless;
        assert!(draw_all(&mut state).is_empty());
        // Drawing never changes the edit or the chosen preset.
        assert_eq!(state.sequence.clips.len(), 2);
        assert_eq!(state.movie_preset, virtual_media::MoviePreset::Lossless);
        // Every preset this machine cannot write says why.
        for preset in virtual_media::MoviePreset::ALL {
            if let Err(reason) = preset.available() {
                assert!(reason.contains("FFmpeg"), "{reason}");
            }
        }
    }

    #[test]
    fn stop_motion_builds_ordered_single_frames_atomically() {
        let mut state = session(Vec::new());
        for path in ["/show/frame-002.png", "/show/frame-001.png"] {
            state.media_pool.add(path.into());
        }
        let requests = state.media_pool.take_unrequested();
        for (id, path, token) in requests {
            let mut movie = probed(1);
            movie.path = path.clone();
            movie.container = "png_pipe".into();
            assert!(state.media_pool.complete(id, &path, token, Ok(movie)));
        }
        let next = assemble_stop_motion(&state.sequence, &state.media_pool, 12, 1).unwrap();
        assert_eq!(
            next.clips
                .iter()
                .map(|clip| (
                    clip.name.as_str(),
                    clip.start,
                    clip.duration,
                    clip.source_in
                ))
                .collect::<Vec<_>>(),
            vec![("frame-001.png", 12, 1, 0), ("frame-002.png", 13, 1, 0)]
        );
        assert!(state.session_editor.commit(&mut state.sequence, next));
        state.session_editor.run(&mut state.sequence, Command::Undo);
        assert!(state.sequence.clips.is_empty());
        state.sequence.tracks[1].locked = true;
        assert!(assemble_stop_motion(&state.sequence, &state.media_pool, 12, 1).is_err());
        state.sequence.tracks[1].locked = false;
        state.sequence.clips.push(SequenceClip {
            track: 1,
            start: 12,
            ..item(9, 12)
        });
        let before = state.sequence.clone();
        assert!(assemble_stop_motion(&state.sequence, &state.media_pool, 12, 1).is_err());
        assert_eq!(state.sequence, before);
    }

    #[test]
    fn bin_and_source_monitor_draw_every_media_state_and_guard_used_assets() {
        let mut state = session(vec![item(1, 0)]);
        for path in ["/show/used.mov", "/show/loading.mov", "/show/bad.mov"] {
            state.media_pool.add(path.into());
        }
        let requests = state.media_pool.take_unrequested();
        state.media_pool.complete(
            1,
            std::path::Path::new("/show/used.mov"),
            requests[0].2,
            Ok(probed(4)),
        );
        state.media_pool.complete(
            3,
            std::path::Path::new("/show/bad.mov"),
            requests[2].2,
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
        assert_eq!(state.media_pool.get(1).unwrap().range(), (0.0, Some(4.0)));
    }

    #[test]
    fn snapping_prefers_the_nearest_target_within_reach() {
        assert_eq!(snap_delta(7, &[30, 60], &[40, 100], 4), 10);
        assert_eq!(snap_delta(7, &[30, 60], &[45, 69], 4), 9);
        assert_eq!(snap_delta(7, &[30], &[45], 4), 7);
        assert_eq!(snap_delta(-3, &[30], &[26], 4), -4);
        assert_eq!(ruler_step(70.0), 2);
        assert_eq!(ruler_step(2.0), 60);
        assert_eq!(
            signed_timecode(-31, ShowSequence::default().rate()),
            "−00:00:01:01"
        );
    }
}
