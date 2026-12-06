//! Frame-based planned-show edits. Independent of UI, media decoding and wall time.
use serde::{Deserialize, Serialize};

pub const MAX_SEQUENCE_CLIPS: usize = 512;
pub const MAX_SEQUENCE_MARKERS: usize = 128;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SequenceClip {
    pub id: u64,
    pub track: u8,
    /// Media-pool asset this clip plays. Any track can play any asset.
    #[serde(default)]
    pub asset: u64,
    /// Projects before the media pool named a slot on the track's deck. Read
    /// so the loader can migrate it to an asset; never written.
    #[serde(default, rename = "slot", skip_serializing)]
    pub legacy_slot: Option<u8>,
    pub name: String,
    pub start: u64,
    pub duration: u64,
    pub source_in: u64,
    /// Include the source's audio as a linked track in interchange exports.
    #[serde(default)]
    pub linked_audio: bool,
    /// Disabled clips keep their place in the edit but are skipped by playback.
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

impl SequenceClip {
    pub fn end(&self) -> u64 {
        self.start.saturating_add(self.duration)
    }
}

/// Per-track editing and output state. Track index equals deck index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceTrack {
    /// Locked tracks reject every edit, including ripples from other tracks.
    #[serde(default)]
    pub locked: bool,
    /// Muted tracks keep their clips but contribute nothing to playback.
    #[serde(default)]
    pub muted: bool,
}

/// Looks up how many source frames a clip's media holds, when known.
/// Edits that reveal more source stop at this length.
pub type SourceLen<'a> = &'a dyn Fn(&SequenceClip) -> Option<u64>;

/// Which end of a clip an edge edit grabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Head,
    Tail,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SequenceMarker {
    pub frame: u64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShowSequence {
    pub name: String,
    pub fps: u32,
    pub clips: Vec<SequenceClip>,
    pub markers: Vec<SequenceMarker>,
    #[serde(default)]
    pub tracks: [SequenceTrack; 4],
    /// Sequence In/Out marks. Out is exclusive, like a clip end.
    #[serde(default)]
    pub mark_in: Option<u64>,
    #[serde(default)]
    pub mark_out: Option<u64>,
}

impl Default for ShowSequence {
    fn default() -> Self {
        Self {
            name: "Main show".into(),
            fps: 30,
            clips: Vec::new(),
            markers: Vec::new(),
            tracks: Default::default(),
            mark_in: None,
            mark_out: None,
        }
    }
}

impl ShowSequence {
    pub fn duration(&self) -> u64 {
        self.clips.iter().map(SequenceClip::end).max().unwrap_or(0)
    }

    pub fn at(&self, track: u8, frame: u64) -> Option<&SequenceClip> {
        self.clips
            .iter()
            .find(|c| c.track == track && c.start <= frame && frame < c.end())
    }

    /// The clip playback should show: skips muted tracks and disabled clips.
    pub fn playable_at(&self, track: u8, frame: u64) -> Option<&SequenceClip> {
        if self.tracks.get(usize::from(track)).is_none_or(|t| t.muted) {
            return None;
        }
        self.at(track, frame).filter(|clip| clip.enabled)
    }

    pub fn clip(&self, id: u64) -> Option<&SequenceClip> {
        self.clips.iter().find(|c| c.id == id)
    }

    pub fn locked(&self, track: u8) -> bool {
        self.tracks.get(usize::from(track)).is_none_or(|t| t.locked)
    }

    fn editable(&self, id: u64) -> Option<usize> {
        let index = self.clips.iter().position(|c| c.id == id)?;
        (!self.locked(self.clips[index].track)).then_some(index)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if ![24, 25, 30, 50, 60].contains(&self.fps) || self.name.len() > 128 {
            return Err("Invalid sequence name or frame rate");
        }
        if self.clips.len() > MAX_SEQUENCE_CLIPS || self.markers.len() > MAX_SEQUENCE_MARKERS {
            return Err("Sequence capacity exceeded");
        }
        let limit = u64::from(self.fps) * 21_600;
        for (i, clip) in self.clips.iter().enumerate() {
            if clip.id == 0
                || clip.track >= 4
                || clip.asset == 0
                || clip.name.len() > 128
                || clip.duration == 0
                || clip.end() > limit
                || clip.source_in.saturating_add(clip.duration) > limit
            {
                return Err("Invalid sequence clip");
            }
            for other in &self.clips[..i] {
                if clip.id == other.id {
                    return Err("Duplicate sequence clip identity");
                }
                if clip.track == other.track && clip.start < other.end() && other.start < clip.end()
                {
                    return Err("Clips overlap on the same track");
                }
            }
        }
        if self
            .markers
            .iter()
            .any(|m| m.frame > limit || m.name.len() > 128)
        {
            return Err("Invalid sequence marker");
        }
        if self.mark_in.is_some_and(|frame| frame > limit)
            || self.mark_out.is_some_and(|frame| frame > limit)
            || matches!((self.mark_in, self.mark_out), (Some(a), Some(b)) if a >= b)
        {
            return Err("Invalid sequence In/Out range");
        }
        Ok(())
    }

    pub fn next_id(&self) -> u64 {
        (1..)
            .find(|id| self.clips.iter().all(|c| c.id != *id))
            .unwrap_or(1)
    }

    /// Trim within a clip, preserving the source frame under the playhead.
    pub fn trim_at(&mut self, id: u64, frame: u64, trim_start: bool) -> bool {
        let Some(index) = self.editable(id) else {
            return false;
        };
        let clip = &mut self.clips[index];
        if frame <= clip.start || frame >= clip.end() {
            return false;
        }
        if trim_start {
            let removed = frame - clip.start;
            clip.start = frame;
            clip.source_in += removed;
            clip.duration -= removed;
        } else {
            clip.duration = frame - clip.start;
        }
        true
    }

    /// Delete a clip and move later clips left by its duration. `sync` ripples
    /// every unlocked track; otherwise only the clip's own track moves.
    pub fn ripple_delete(&mut self, id: u64, sync: bool) -> bool {
        let Some(index) = self.editable(id) else {
            return false;
        };
        let removed = self.clips.remove(index);
        self.shift_from(
            (!sync).then_some(removed.track),
            removed.end(),
            -(removed.duration as i64),
        );
        true
    }

    /// Move every clip starting at or after `from` by `delta` frames, on one
    /// track or on all unlocked tracks. Collisions are left for `validate`.
    pub fn shift_from(&mut self, track: Option<u8>, from: u64, delta: i64) {
        let locked = self.tracks;
        for clip in &mut self.clips {
            if clip.start >= from
                && track.is_none_or(|t| t == clip.track)
                && !locked[usize::from(clip.track.min(3))].locked
            {
                clip.start = clip.start.saturating_add_signed(delta);
            }
        }
    }

    fn neighbor(&self, index: usize, edge: Edge) -> Option<usize> {
        let clip = &self.clips[index];
        self.clips.iter().position(|other| {
            other.track == clip.track
                && match edge {
                    Edge::Head => other.end() == clip.start,
                    Edge::Tail => other.start == clip.end(),
                }
        })
    }

    /// Frames the edge may move: (most negative, most positive) signed delta that
    /// keeps the clip at least one frame long and inside its source.
    fn edge_limits(clip: &SequenceClip, edge: Edge, source_len: SourceLen) -> (i64, i64) {
        let shrink = clip.duration as i64 - 1;
        match edge {
            Edge::Head => (-(clip.source_in.min(clip.start) as i64), shrink),
            Edge::Tail => (-shrink, Self::tail_room(clip, source_len)),
        }
    }

    fn tail_room(clip: &SequenceClip, source_len: SourceLen) -> i64 {
        source_len(clip).map_or(i64::MAX / 4, |len| {
            len.saturating_sub(clip.source_in + clip.duration) as i64
        })
    }

    fn move_edge(clip: &mut SequenceClip, edge: Edge, delta: i64) {
        match edge {
            Edge::Head => {
                clip.start = clip.start.saturating_add_signed(delta);
                clip.source_in = clip.source_in.saturating_add_signed(delta);
                clip.duration = clip.duration.saturating_add_signed(-delta);
            }
            Edge::Tail => clip.duration = clip.duration.saturating_add_signed(delta),
        }
    }

    /// Regular trim: drag one edge, leaving a gap or filling one. The edge
    /// stops at neighbouring clips. Returns the delta actually applied.
    pub fn trim_edge(&mut self, id: u64, edge: Edge, delta: i64, source_len: SourceLen) -> i64 {
        let Some(index) = self.editable(id) else {
            return 0;
        };
        let clip = &self.clips[index];
        let (mut low, mut high) = Self::edge_limits(clip, edge, source_len);
        let others = self
            .clips
            .iter()
            .filter(|other| other.track == clip.track && other.id != id);
        match edge {
            Edge::Head => {
                let wall = others
                    .filter(|other| other.end() <= clip.start)
                    .map(SequenceClip::end)
                    .max()
                    .unwrap_or(0);
                low = low.max(-((clip.start - wall) as i64));
            }
            Edge::Tail => {
                if let Some(wall) = others
                    .filter(|other| other.start >= clip.end())
                    .map(|other| other.start)
                    .min()
                {
                    high = high.min((wall - clip.end()) as i64);
                }
            }
        }
        let delta = delta.clamp(low, high);
        Self::move_edge(&mut self.clips[index], edge, delta);
        delta
    }

    /// Ripple trim: the edge changes the clip's length and everything after
    /// it follows, so no gap opens. A head ripple keeps the clip's start.
    pub fn ripple_trim(
        &mut self,
        id: u64,
        edge: Edge,
        delta: i64,
        source_len: SourceLen,
        sync: bool,
    ) -> i64 {
        let Some(index) = self.editable(id) else {
            return 0;
        };
        let clip = &self.clips[index];
        let (track, old_end) = (clip.track, clip.end());
        let (low, high) = match edge {
            // The head keeps its timeline position, so only source bounds apply.
            Edge::Head => (-(clip.source_in as i64), clip.duration as i64 - 1),
            Edge::Tail => Self::edge_limits(clip, edge, source_len),
        };
        let delta = delta.clamp(low, high);
        let clip = &mut self.clips[index];
        let growth = match edge {
            Edge::Head => {
                clip.source_in = clip.source_in.saturating_add_signed(delta);
                -delta
            }
            Edge::Tail => delta,
        };
        clip.duration = clip.duration.saturating_add_signed(growth);
        // Shift from the old end; the trimmed clip itself starts before it.
        self.shift_from((!sync).then_some(track), old_end, growth);
        delta
    }

    /// Rolling edit: move the cut between a clip and its abutting neighbour.
    /// Total length is unchanged. Falls back to a regular trim at a gap.
    pub fn roll(&mut self, id: u64, edge: Edge, delta: i64, source_len: SourceLen) -> i64 {
        let Some(index) = self.editable(id) else {
            return 0;
        };
        let Some(other) = self.neighbor(index, edge) else {
            return self.trim_edge(id, edge, delta, source_len);
        };
        let other_edge = match edge {
            Edge::Head => Edge::Tail,
            Edge::Tail => Edge::Head,
        };
        let own = Self::edge_limits(&self.clips[index], edge, source_len);
        let theirs = Self::edge_limits(&self.clips[other], other_edge, source_len);
        let delta = delta.clamp(own.0.max(theirs.0), own.1.min(theirs.1));
        Self::move_edge(&mut self.clips[index], edge, delta);
        Self::move_edge(&mut self.clips[other], other_edge, delta);
        delta
    }

    /// Slip: change which source frames a clip shows without moving it.
    /// Positive delta shows later source material.
    pub fn slip(&mut self, id: u64, delta: i64, source_len: SourceLen) -> i64 {
        let Some(index) = self.editable(id) else {
            return 0;
        };
        let clip = &mut self.clips[index];
        let delta = delta.clamp(-(clip.source_in as i64), Self::tail_room(clip, source_len));
        clip.source_in = clip.source_in.saturating_add_signed(delta);
        delta
    }

    /// Slide: move a clip between its neighbours, trimming the neighbour it
    /// moves into and extending the one it leaves. Gaps simply open or close.
    pub fn slide(&mut self, id: u64, delta: i64, source_len: SourceLen) -> i64 {
        let Some(index) = self.editable(id) else {
            return 0;
        };
        let before = self.neighbor(index, Edge::Head);
        let after = self.neighbor(index, Edge::Tail);
        let clip = &self.clips[index];
        let (mut low, mut high) = (-(clip.start as i64), i64::MAX / 4);
        let others = || {
            self.clips
                .iter()
                .filter(|other| other.track == clip.track && other.id != id)
        };
        match before {
            Some(b) => {
                let limits = Self::edge_limits(&self.clips[b], Edge::Tail, source_len);
                low = low.max(limits.0);
                high = high.min(limits.1);
            }
            None => {
                let wall = others()
                    .filter(|other| other.end() <= clip.start)
                    .map(SequenceClip::end)
                    .max()
                    .unwrap_or(0);
                low = low.max(-((clip.start - wall) as i64));
            }
        }
        match after {
            Some(a) => {
                let limits = Self::edge_limits(&self.clips[a], Edge::Head, source_len);
                low = low.max(limits.0);
                high = high.min(limits.1);
            }
            None => {
                if let Some(wall) = others()
                    .filter(|other| other.start >= clip.end())
                    .map(|other| other.start)
                    .min()
                {
                    high = high.min((wall - clip.end()) as i64);
                }
            }
        }
        if low > high {
            return 0;
        }
        let delta = delta.clamp(low, high);
        if let Some(b) = before {
            Self::move_edge(&mut self.clips[b], Edge::Tail, delta);
        }
        if let Some(a) = after {
            Self::move_edge(&mut self.clips[a], Edge::Head, delta);
        }
        let clip = &mut self.clips[index];
        clip.start = clip.start.saturating_add_signed(delta);
        delta
    }

    /// Move a group of clips together in time and across tracks. The time
    /// delta is limited so no clip passes the sequence start, and the track
    /// delta so the group stays on tracks 0–3 and off locked ones. Overlaps
    /// are left for `validate`. Returns the deltas actually applied.
    pub fn move_clips(&mut self, ids: &[u64], delta: i64, tracks: i8) -> (i64, i8) {
        let locked = self.tracks;
        let is_locked = |track: i16| locked[track.clamp(0, 3) as usize].locked;
        let moving =
            |clip: &SequenceClip| ids.contains(&clip.id) && !is_locked(i16::from(clip.track));
        let group = || self.clips.iter().filter(|c| moving(c));
        let Some(first) = group().map(|c| c.start).min() else {
            return (0, 0);
        };
        let lowest = group().map(|c| i16::from(c.track)).min().unwrap_or(0);
        let highest = group().map(|c| i16::from(c.track)).max().unwrap_or(0);
        let mut tracks = i16::from(tracks).clamp(-lowest, 3 - highest);
        // Step back toward home until no clip would land on a locked track.
        while tracks != 0 && group().any(|c| is_locked(i16::from(c.track) + tracks)) {
            tracks -= tracks.signum();
        }
        let delta = delta.max(-(first as i64));
        for clip in self.clips.iter_mut().filter(|c| moving(c)) {
            clip.start = clip.start.saturating_add_signed(delta);
            clip.track = (i16::from(clip.track) + tracks) as u8;
        }
        (delta, tracks as i8)
    }

    /// Split whatever clip crosses `frame` on a track. No-op at a boundary.
    pub fn split_track_at(&mut self, track: u8, frame: u64) -> bool {
        if self.locked(track) {
            return false;
        }
        match self.at(track, frame).map(|clip| clip.id) {
            Some(id) => self.split(id, frame),
            None => false,
        }
    }

    /// Remove everything in `[start, end)` on one track, leaving a gap.
    /// Clips crossing a boundary are trimmed; a clip spanning both is split.
    pub fn clear_range(&mut self, track: u8, start: u64, end: u64) -> bool {
        if self.locked(track) || start >= end {
            return false;
        }
        let before = self.clips.clone();
        self.split_track_at(track, start);
        self.split_track_at(track, end);
        self.clips
            .retain(|c| c.track != track || c.end() <= start || c.start >= end);
        // A failed split (capacity) leaves a crossing clip; trim it instead.
        for clip in &mut self.clips {
            if clip.track != track || clip.end() <= start || clip.start >= end {
                continue;
            }
            if clip.start < start {
                clip.duration = start - clip.start;
            } else {
                let removed = end - clip.start;
                clip.start = end;
                clip.source_in += removed;
                clip.duration -= removed;
            }
        }
        // Splits alone renumber a piece; only removed material counts as a change.
        let material = |clips: &[SequenceClip]| -> u64 {
            clips
                .iter()
                .filter(|c| c.track == track)
                .map(|c| c.duration)
                .sum()
        };
        let changed = material(&self.clips) != material(&before);
        if !changed {
            self.clips = before;
        }
        changed
    }

    /// Lift: clear a range on every unlocked track, keeping the gap.
    pub fn lift(&mut self, start: u64, end: u64) -> bool {
        let mut changed = false;
        for track in 0..4 {
            changed |= self.clear_range(track, start, end);
        }
        changed
    }

    /// Extract: clear a range on every unlocked track and close the gap.
    pub fn extract(&mut self, start: u64, end: u64) -> bool {
        if start >= end {
            return false;
        }
        let before = self.clips.clone();
        self.lift(start, end);
        self.shift_from(None, end, -((end - start) as i64));
        self.clips != before
    }

    /// Insert edit: open room at the clip's start and place it there. A clip
    /// crossing the insert point is split. `sync` pushes all unlocked tracks.
    /// The placed clip gets a fresh identity, which is returned.
    pub fn insert_edit(&mut self, mut clip: SequenceClip, sync: bool) -> Option<u64> {
        if self.locked(clip.track) || self.clips.len() >= MAX_SEQUENCE_CLIPS {
            return None;
        }
        for track in 0..4 {
            if sync || track == clip.track {
                self.split_track_at(track, clip.start);
            }
        }
        self.shift_from(
            (!sync).then_some(clip.track),
            clip.start,
            clip.duration as i64,
        );
        // Identity is chosen after the splits, which mint ids of their own.
        clip.id = self.next_id();
        self.clips.push(clip);
        self.clips.last().map(|clip| clip.id)
    }

    /// Overwrite edit: replace whatever occupies the clip's range on its track.
    /// The placed clip gets a fresh identity, which is returned.
    pub fn overwrite_edit(&mut self, mut clip: SequenceClip) -> Option<u64> {
        if self.locked(clip.track) {
            return None;
        }
        self.clear_range(clip.track, clip.start, clip.end());
        if self.clips.len() >= MAX_SEQUENCE_CLIPS {
            return None;
        }
        clip.id = self.next_id();
        self.clips.push(clip);
        self.clips.last().map(|clip| clip.id)
    }

    /// The empty span around `frame` on a track, if a later clip bounds it.
    pub fn gap_at(&self, track: u8, frame: u64) -> Option<(u64, u64)> {
        if self.at(track, frame).is_some() {
            return None;
        }
        let on_track = || self.clips.iter().filter(|c| c.track == track);
        let end = on_track()
            .filter(|c| c.start > frame)
            .map(|c| c.start)
            .min()?;
        let start = on_track()
            .filter(|c| c.end() <= frame)
            .map(SequenceClip::end)
            .max()
            .unwrap_or(0);
        Some((start, end))
    }

    /// Ripple-delete the gap under `frame` on a track.
    pub fn close_gap(&mut self, track: u8, frame: u64) -> bool {
        if self.locked(track) {
            return false;
        }
        let Some((start, end)) = self.gap_at(track, frame) else {
            return false;
        };
        self.shift_from(Some(track), end, -((end - start) as i64));
        true
    }

    /// Nearest marker strictly before or after a frame.
    pub fn marker_point(&self, frame: u64, forward: bool) -> Option<u64> {
        let points = self.markers.iter().map(|marker| marker.frame);
        if forward {
            points.filter(|point| *point > frame).min()
        } else {
            points.filter(|point| *point < frame).max()
        }
    }

    /// The marked In/Out range, with missing marks falling back to the
    /// sequence start and end. `None` when the result would be empty.
    pub fn marked_range(&self) -> Option<(u64, u64)> {
        if self.mark_in.is_none() && self.mark_out.is_none() {
            return None;
        }
        let start = self.mark_in.unwrap_or(0);
        let end = self.mark_out.unwrap_or_else(|| self.duration());
        (start < end).then_some((start, end))
    }

    /// Find the nearest clip boundary strictly before or after a frame.
    pub fn edit_point(&self, frame: u64, forward: bool) -> Option<u64> {
        let points = self.clips.iter().flat_map(|clip| [clip.start, clip.end()]);
        if forward {
            points.filter(|point| *point > frame).min()
        } else {
            points.filter(|point| *point < frame).max()
        }
    }

    /// Non-ripple split: both pieces retain source continuity and the original end.
    pub fn split(&mut self, id: u64, frame: u64) -> bool {
        if self.clips.len() >= MAX_SEQUENCE_CLIPS {
            return false;
        }
        let next = self.next_id();
        let Some(index) = self.editable(id) else {
            return false;
        };
        let clip = &mut self.clips[index];
        if frame <= clip.start || frame >= clip.end() {
            return false;
        }
        let offset = frame - clip.start;
        let mut right = clip.clone();
        right.id = next;
        right.start = frame;
        right.source_in += offset;
        right.duration -= offset;
        clip.duration = offset;
        self.clips.push(right);
        true
    }
}

pub fn timecode(frame: u64, fps: u32) -> String {
    let fps = u64::from(fps.max(1));
    format!(
        "{:02}:{:02}:{:02}:{:02}",
        frame / fps / 3600,
        frame / fps / 60 % 60,
        frame / fps % 60,
        frame % fps
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn clip(id: u64, start: u64, duration: u64) -> SequenceClip {
        SequenceClip {
            id,
            track: 0,
            asset: 1,
            legacy_slot: None,
            name: "clip".into(),
            start,
            duration,
            source_in: 12,
            linked_audio: false,
            enabled: true,
        }
    }
    fn on(track: u8, id: u64, start: u64, duration: u64) -> SequenceClip {
        SequenceClip {
            track,
            ..clip(id, start, duration)
        }
    }
    fn seq(clips: Vec<SequenceClip>) -> ShowSequence {
        ShowSequence {
            clips,
            ..Default::default()
        }
    }
    fn get(s: &ShowSequence, id: u64) -> (u64, u64, u64) {
        let c = s.clip(id).unwrap();
        (c.start, c.duration, c.source_in)
    }
    #[test]
    fn split_preserves_source_continuity_and_half_open_boundaries() {
        let mut s = ShowSequence::default();
        s.clips.push(clip(1, 30, 90));
        s.clips[0].linked_audio = true;
        assert!(s.split(1, 60));
        assert_eq!(s.at(0, 59).unwrap().id, 1);
        assert_eq!(s.at(0, 60).unwrap().source_in, 42);
        assert!(s.clips.iter().all(|clip| clip.linked_audio));
        assert!(s.at(0, 120).is_none());
        assert_eq!(s.duration(), 120);
        assert!(s.validate().is_ok());
        assert!(!s.split(1, 30));
    }
    #[test]
    fn rejects_overlap_duplicate_identity_overflow_and_invalid_track() {
        for other in [
            clip(2, 29, 10),
            clip(1, 30, 10),
            clip(2, u64::MAX, 10),
            SequenceClip {
                track: 4,
                ..clip(2, 30, 10)
            },
        ] {
            let s = ShowSequence {
                clips: vec![clip(1, 0, 30), other],
                ..ShowSequence::default()
            };
            assert!(s.validate().is_err());
        }
    }
    #[test]
    fn gaps_and_frame_timecode_are_exact() {
        let s = ShowSequence {
            clips: vec![clip(1, 30, 30)],
            ..ShowSequence::default()
        };
        assert!(s.at(0, 29).is_none());
        assert_eq!(timecode(108_031, 30), "01:00:01:01");
        assert!(s.validate().is_ok());
    }

    #[test]
    fn trims_keep_source_continuity_and_reject_boundaries() {
        let mut s = ShowSequence {
            clips: vec![clip(1, 30, 90)],
            ..Default::default()
        };
        assert!(!s.trim_at(1, 30, true));
        assert!(!s.trim_at(1, 120, false));
        assert!(s.trim_at(1, 60, true));
        assert_eq!(
            (s.clips[0].start, s.clips[0].source_in, s.clips[0].duration),
            (60, 42, 60)
        );
        assert!(s.trim_at(1, 100, false));
        assert_eq!((s.clips[0].end(), s.clips[0].source_in), (100, 42));
        assert!(s.validate().is_ok());
    }

    #[test]
    fn ripple_delete_is_track_local_and_preserves_later_gaps() {
        let mut s = ShowSequence {
            clips: vec![
                clip(1, 0, 30),
                clip(2, 40, 20),
                SequenceClip {
                    track: 1,
                    ..clip(3, 40, 20)
                },
            ],
            ..Default::default()
        };
        assert!(s.ripple_delete(1, false));
        assert_eq!(s.clips.iter().find(|c| c.id == 2).unwrap().start, 10);
        assert_eq!(s.clips.iter().find(|c| c.id == 3).unwrap().start, 40);
        assert!(!s.ripple_delete(1, false));
        assert!(s.validate().is_ok());
        assert_eq!(s.edit_point(10, true), Some(30));
        assert_eq!(s.edit_point(40, false), Some(30));
        assert_eq!(s.edit_point(60, true), None);
    }

    #[test]
    fn regular_trim_stops_at_neighbours_source_start_and_one_frame() {
        let mut s = seq(vec![clip(1, 0, 30), clip(2, 40, 30)]);
        // Tail may only fill the 10-frame gap.
        assert_eq!(s.trim_edge(1, Edge::Tail, 50, &|_| None), 10);
        // Head of clip 2 abuts now; it cannot move left at all.
        assert_eq!(s.trim_edge(2, Edge::Head, -5, &|_| None), 0);
        assert_eq!(s.trim_edge(2, Edge::Head, 100, &|_| None), 29);
        assert_eq!(get(&s, 2), (69, 1, 41));
        // Source length caps tail growth: 12 + 40 + 3 == 55.
        let mut s = seq(vec![clip(1, 0, 40)]);
        assert_eq!(s.trim_edge(1, Edge::Tail, 9, &|_| Some(55)), 3);
        // Head cannot reveal source before frame zero.
        let mut s = seq(vec![clip(1, 100, 40)]);
        assert_eq!(s.trim_edge(1, Edge::Head, -50, &|_| None), -12);
        assert_eq!(get(&s, 1), (88, 52, 0));
        assert!(s.validate().is_ok());
    }

    #[test]
    fn ripple_trim_moves_later_clips_and_keeps_head_position() {
        let mut s = seq(vec![clip(1, 0, 30), clip(2, 30, 30), on(1, 3, 30, 30)]);
        assert_eq!(s.ripple_trim(1, Edge::Tail, -10, &|_| None, false), -10);
        assert_eq!(get(&s, 1), (0, 20, 12));
        assert_eq!(get(&s, 2).0, 20);
        assert_eq!(get(&s, 3).0, 30);
        assert_eq!(s.ripple_trim(2, Edge::Head, 5, &|_| None, true), 5);
        assert_eq!(get(&s, 2), (20, 25, 17));
        // Sync ripple moved the other track from the old end (50) onward: none there.
        assert_eq!(get(&s, 3).0, 30);
        assert_eq!(s.ripple_trim(1, Edge::Tail, 10, &|_| None, true), 10);
        assert_eq!((get(&s, 2).0, get(&s, 3).0), (30, 40));
        assert!(s.validate().is_ok());
    }

    #[test]
    fn roll_keeps_total_length_and_source_continuity() {
        let mut s = seq(vec![clip(1, 0, 30), clip(2, 30, 30)]);
        assert_eq!(s.roll(1, Edge::Tail, 10, &|_| None), 10);
        assert_eq!(get(&s, 1), (0, 40, 12));
        assert_eq!(get(&s, 2), (40, 20, 22));
        // Same cut addressed from the other clip; limited by clip 2's source start.
        assert_eq!(s.roll(2, Edge::Head, -100, &|_| None), -22);
        assert_eq!(get(&s, 1), (0, 18, 12));
        assert_eq!(get(&s, 2), (18, 42, 0));
        assert_eq!(s.duration(), 60);
        assert!(s.validate().is_ok());
    }

    #[test]
    fn slip_and_slide_respect_source_and_neighbours() {
        let mut s = seq(vec![clip(1, 0, 30), clip(2, 30, 30), clip(3, 60, 30)]);
        assert_eq!(s.slip(2, -20, &|_| Some(100)), -12);
        assert_eq!(get(&s, 2), (30, 30, 0));
        assert_eq!(s.slip(2, 500, &|_| Some(100)), 70);
        assert_eq!(s.slide(2, 10, &|_| None), 10);
        assert_eq!(get(&s, 1), (0, 40, 12));
        assert_eq!(get(&s, 2).0, 40);
        assert_eq!(get(&s, 3), (70, 20, 22));
        // Clip 3's head can only give back the 22 source frames before it.
        assert_eq!(s.slide(2, -100, &|_| None), -22);
        assert_eq!(s.duration(), 90);
        assert!(s.validate().is_ok());
    }

    #[test]
    fn insert_splits_and_pushes_while_overwrite_replaces() {
        let mut s = seq(vec![clip(1, 0, 60), on(1, 2, 0, 60)]);
        // The caller's id is ignored: the split already took the next free one.
        let placed = s.insert_edit(clip(2, 30, 20), false).unwrap();
        assert_eq!(s.at(0, 29).unwrap().id, 1);
        assert_eq!(s.at(0, 30).unwrap().id, placed);
        let right = s.at(0, 50).unwrap();
        assert_eq!((right.start, right.duration, right.source_in), (50, 30, 42));
        assert_eq!(get(&s, 2), (0, 60, 12));
        assert!(s.validate().is_ok());

        let mut s = seq(vec![clip(1, 0, 60), on(1, 2, 0, 60)]);
        assert!(s.insert_edit(clip(9, 30, 20), true).is_some());
        assert_eq!(s.at(1, 40), None);
        assert_eq!(s.at(1, 50).unwrap().source_in, 42);
        assert!(s.validate().is_ok());

        let mut s = seq(vec![clip(1, 0, 60), clip(2, 60, 10)]);
        assert!(s.overwrite_edit(clip(3, 50, 15)).is_some());
        assert_eq!(get(&s, 1), (0, 50, 12));
        let rest = s.at(0, 65).unwrap();
        assert_eq!((rest.duration, rest.source_in), (5, 17));
        assert_eq!(s.duration(), 70);
        assert!(s.validate().is_ok());
    }

    #[test]
    fn lift_leaves_a_gap_and_extract_closes_it() {
        let base = seq(vec![clip(1, 0, 60), clip(2, 60, 30), on(2, 3, 20, 100)]);
        let mut s = base.clone();
        assert!(s.lift(30, 70));
        assert_eq!(get(&s, 1), (0, 30, 12));
        let rest = s.at(0, 70).unwrap();
        assert_eq!((rest.duration, rest.source_in), (20, 22));
        assert!(s.at(0, 69).is_none());
        assert!(s.at(2, 30).is_none() && s.at(2, 70).unwrap().source_in == 62);
        assert_eq!(s.duration(), 120);
        assert!(s.validate().is_ok());

        let mut s = base.clone();
        assert!(s.extract(30, 70));
        let rest = s.at(0, 30).unwrap();
        assert_eq!((rest.duration, rest.source_in), (20, 22));
        assert_eq!(s.at(2, 30).unwrap().source_in, 62);
        assert_eq!(s.duration(), 80);
        assert!(s.validate().is_ok());
        assert!(!s.extract(500, 600));
        assert!(!s.lift(70, 30));
    }

    #[test]
    fn locked_tracks_reject_edits_and_ignore_sync_ripples() {
        let mut s = seq(vec![clip(1, 0, 30), clip(2, 30, 30), on(1, 3, 30, 30)]);
        s.tracks[1].locked = true;
        let before = s.clone();
        assert!(!s.split(3, 40));
        assert!(!s.trim_at(3, 40, true));
        assert!(!s.ripple_delete(3, true));
        assert_eq!(s.slip(3, 5, &|_| None), 0);
        assert_eq!(s.move_clips(&[3], 10, 0), (0, 0));
        assert!(s.overwrite_edit(on(1, 9, 0, 10)).is_none());
        assert_eq!(s, before);
        assert!(s.ripple_delete(1, true));
        assert_eq!((get(&s, 2).0, get(&s, 3).0), (0, 30));
        assert!(s.lift(0, 100));
        assert_eq!(s.clips.len(), 1);
    }

    #[test]
    fn clips_move_between_tracks_as_a_group_and_avoid_locked_ones() {
        let mut s = seq(vec![clip(1, 0, 30), on(1, 2, 0, 30), on(3, 3, 0, 30)]);
        // The pair spans tracks 0–1, so it can rise two tracks at most.
        assert_eq!(s.move_clips(&[1, 2], 40, 5), (40, 2));
        assert_eq!((s.clip(1).unwrap().track, s.clip(2).unwrap().track), (2, 3));
        assert_eq!(s.clip(3).unwrap().track, 3);
        assert!(s.validate().is_ok());
        assert_eq!(s.move_clips(&[1, 2], 0, -9), (0, -2));
        // A locked destination stops the group one track short of it.
        s.tracks[2].locked = true;
        assert_eq!(s.move_clips(&[1], 0, 2), (0, 1));
        assert_eq!(s.clip(1).unwrap().track, 1);
        // A clip without a pool asset is not a valid edit.
        s.clips[0].asset = 0;
        assert!(s.validate().is_err());
    }

    #[test]
    fn muted_tracks_and_disabled_clips_do_not_play() {
        let mut s = seq(vec![clip(1, 0, 30), on(1, 2, 0, 30)]);
        s.clips[0].enabled = false;
        s.tracks[1].muted = true;
        assert!(s.at(0, 10).is_some() && s.playable_at(0, 10).is_none());
        assert!(s.at(1, 10).is_some() && s.playable_at(1, 10).is_none());
        s.clips[0].enabled = true;
        assert_eq!(s.playable_at(0, 10).unwrap().id, 1);
    }

    #[test]
    fn gaps_close_markers_navigate_and_marks_validate() {
        let mut s = seq(vec![clip(1, 10, 20), clip(2, 50, 10)]);
        assert_eq!(s.gap_at(0, 0), Some((0, 10)));
        assert_eq!(s.gap_at(0, 35), Some((30, 50)));
        assert_eq!(s.gap_at(0, 15), None);
        assert_eq!(s.gap_at(0, 70), None);
        assert!(s.close_gap(0, 35));
        assert_eq!(get(&s, 2).0, 30);
        assert!(!s.close_gap(0, 35));
        assert_eq!(s.move_clips(&[1, 2], -50, 0), (-10, 0));
        assert_eq!((get(&s, 1).0, get(&s, 2).0), (0, 20));
        for frame in [5, 25] {
            s.markers.push(SequenceMarker {
                frame,
                name: "m".into(),
            });
        }
        assert_eq!(s.marker_point(5, true), Some(25));
        assert_eq!(s.marker_point(5, false), None);
        assert_eq!(s.marked_range(), None);
        s.mark_out = Some(20);
        assert_eq!(s.marked_range(), Some((0, 20)));
        s.mark_in = Some(20);
        assert!(s.validate().is_err());
        s.mark_in = Some(10);
        assert!(s.validate().is_ok());
    }
}
