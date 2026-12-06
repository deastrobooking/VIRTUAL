//! Frame-based planned-show edits. Independent of UI, media decoding and wall time.
use serde::{Deserialize, Serialize};

/// Video and audio clips together.
pub const MAX_SEQUENCE_CLIPS: usize = 1024;
pub const MAX_SEQUENCE_MARKERS: usize = 128;
pub const MAX_VIDEO_TRACKS: usize = 16;
pub const MAX_AUDIO_TRACKS: usize = 16;
/// Live decks a video track can be routed to for playback.
pub const DECK_COUNT: u8 = 4;
/// Clip track numbers from here up are audio tracks: 128 is A1.
pub const AUDIO_TRACK_BASE: u8 = 128;

pub fn is_audio(track: u8) -> bool {
    track >= AUDIO_TRACK_BASE
}

/// "V1", "A2": how a track is named everywhere it is shown.
pub fn track_label(track: u8) -> String {
    if is_audio(track) {
        format!("A{}", track - AUDIO_TRACK_BASE + 1)
    } else {
        format!("V{}", track + 1)
    }
}

/// An exact sequence frame rate. Frame `n` starts at `n * denominator /
/// numerator` seconds; all time conversion goes through this type so that
/// 23.976, 29.97 and 59.94 never accumulate floating-point drift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SequenceRate {
    pub numerator: u32,
    pub denominator: u32,
}

impl SequenceRate {
    /// Selectable rates as (timebase, denominator): 23.976, 24, 25, 29.97, 30, 50, 59.94, 60.
    pub const SUPPORTED: [(u32, u32); 8] = [
        (24, 1001),
        (24, 1),
        (25, 1),
        (30, 1001),
        (30, 1),
        (50, 1),
        (60, 1001),
        (60, 1),
    ];

    pub fn fps(self) -> f64 {
        f64::from(self.numerator) / f64::from(self.denominator.max(1))
    }

    /// Start of a frame in seconds.
    pub fn seconds(self, frames: u64) -> f64 {
        frames as f64 * f64::from(self.denominator) / f64::from(self.numerator.max(1))
    }

    /// Exact start of a frame as a media timestamp.
    pub fn time(self, frames: u64) -> Result<crate::MediaTime, crate::MediaTimeError> {
        let ticks = frames
            .checked_mul(u64::from(self.denominator))
            .and_then(|ticks| i64::try_from(ticks).ok())
            .ok_or(crate::MediaTimeError::Overflow)?;
        crate::MediaTime::new(ticks, i64::from(self.numerator))
    }

    /// Nearest frame boundary to a time: how marks in seconds become frames.
    pub fn frames_round(self, seconds: f64) -> u64 {
        (seconds.max(0.0) * self.fps()).round() as u64
    }

    /// Whole frames that fit in a duration: how media length becomes a limit.
    pub fn frames_floor(self, seconds: f64) -> u64 {
        (seconds.max(0.0) * self.fps() + 1e-6).floor() as u64
    }

    /// The frame of another rate on screen when this rate's frame starts.
    /// Mixed-rate media is conformed by time, never retimed: a 23.976 source
    /// in a 29.97 sequence repeats frames, it does not play faster.
    pub fn convert(self, frames: u64, to: SequenceRate) -> u64 {
        let numerator =
            u128::from(frames) * u128::from(self.denominator) * u128::from(to.numerator);
        let denominator = u128::from(self.numerator.max(1)) * u128::from(to.denominator.max(1));
        (numerator / denominator) as u64
    }

    /// 29.97 and 59.94 display drop-frame timecode; 23.976 has no such standard.
    pub fn drop_frame(self) -> bool {
        self.denominator == 1001 && matches!(self.numerator, 30_000 | 60_000)
    }

    /// Frames counted per timecode second: 24, 25, 30, 50 or 60.
    pub fn timebase(self) -> u32 {
        self.fps().round() as u32
    }

    /// Timecode for a frame. Drop-frame rates use `;` before the frame field
    /// and skip frame numbers, not frames, so the label tracks wall time.
    pub fn timecode(self, frame: u64) -> String {
        let base = u64::from(self.timebase().max(1));
        if !self.drop_frame() {
            return timecode(frame, base as u32);
        }
        let dropped = base / 15;
        let per_minute = base * 60 - dropped;
        let per_ten = base * 600 - 9 * dropped;
        let (tens, rest) = (frame / per_ten, frame % per_ten);
        let mut number = frame + 9 * dropped * tens;
        if rest > dropped {
            number += dropped * ((rest - dropped) / per_minute);
        }
        format!(
            "{:02}:{:02}:{:02};{:02}",
            number / base / 3600,
            number / base / 60 % 60,
            number / base % 60,
            number % base
        )
    }
}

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
    /// Clips sharing a non-zero link are edited together: a video clip and
    /// the audio clip cut from the same source, typically.
    #[serde(default)]
    pub link: u64,
    /// Projects before audio tracks flagged audio on the video clip. Read so
    /// the loader can create the audio clip; never written.
    #[serde(default, rename = "linked_audio", skip_serializing)]
    pub legacy_linked_audio: bool,
    /// Disabled clips keep their place in the edit but are skipped by playback.
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// Playback speed in percent; negative plays the source backwards. The
    /// clip uses `duration × |speed| / 100` source frames starting at
    /// `source_in`, which is always the lowest source frame it shows.
    #[serde(default = "normal_speed")]
    pub speed: i32,
    /// Audio gain in tenths of a decibel (centibels); 0 is unity.
    #[serde(default)]
    pub gain_cb: i16,
    /// Audio fade lengths in sequence frames, from each end of the clip.
    #[serde(default)]
    pub fade_in: u64,
    #[serde(default)]
    pub fade_out: u64,
}

/// Gain limits in centibels: −60 dB to +24 dB.
pub const MIN_GAIN_CB: i16 = -600;
pub const MAX_GAIN_CB: i16 = 240;

fn normal_speed() -> i32 {
    100
}

pub const MIN_SPEED: i32 = 10;
pub const MAX_SPEED: i32 = 1000;

fn enabled_by_default() -> bool {
    true
}

impl SequenceClip {
    pub fn end(&self) -> u64 {
        self.start.saturating_add(self.duration)
    }

    pub fn reversed(&self) -> bool {
        self.speed < 0
    }

    /// Whole source frames passed after this many timeline frames.
    fn scale(&self, frames: u64) -> u64 {
        frames.saturating_mul(u64::from(self.speed.unsigned_abs())) / 100
    }

    /// Timeline frames this many source frames can cover.
    fn unscale(&self, source: u64) -> u64 {
        source.saturating_mul(100) / u64::from(self.speed.unsigned_abs().max(1))
    }

    /// Source frames the clip spans: its duration at 100%.
    pub fn source_used(&self) -> u64 {
        (self
            .duration
            .saturating_mul(u64::from(self.speed.unsigned_abs()))
            .saturating_add(99)
            / 100)
            .max(1)
    }

    /// One past the highest source frame the clip shows.
    pub fn source_end(&self) -> u64 {
        self.source_in.saturating_add(self.source_used())
    }

    /// The source frame on screen `offset` timeline frames into the clip.
    pub fn source_at(&self, offset: u64) -> u64 {
        let used = self.source_used();
        let passed = self.scale(offset).min(used - 1);
        if self.reversed() {
            self.source_in + used - 1 - passed
        } else {
            self.source_in + passed
        }
    }

    /// Move one edge by `delta` timeline frames (positive is later) without
    /// moving the clip's start, keeping the picture under every frame that
    /// remains. On a reversed clip the head edge reveals later source.
    fn resize(&mut self, edge: Edge, delta: i64) {
        let top = self.source_end() - 1;
        let shift = self.scale(delta.unsigned_abs());
        let first = match (edge, self.reversed()) {
            (Edge::Head, false) if delta >= 0 => self.source_in + shift,
            (Edge::Head, false) => self.source_in.saturating_sub(shift),
            (Edge::Head, true) if delta >= 0 => top.saturating_sub(shift),
            (Edge::Head, true) => top + shift,
            (Edge::Tail, false) => self.source_in,
            (Edge::Tail, true) => top,
        };
        self.duration = match edge {
            Edge::Head => self.duration.saturating_add_signed(-delta),
            Edge::Tail => self.duration.saturating_add_signed(delta),
        };
        self.source_in = if self.reversed() {
            (first + 1).saturating_sub(self.source_used())
        } else {
            first
        };
    }
}

/// Per-track editing and output state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceTrack {
    /// The live deck a video track plays through, if any. Several tracks may
    /// share a deck; the highest one with a clip wins. Unused on audio tracks.
    #[serde(default)]
    pub deck: Option<u8>,
    /// Locked tracks reject every edit, including ripples from other tracks.
    #[serde(default)]
    pub locked: bool,
    /// Muted tracks keep their clips but contribute nothing to playback.
    #[serde(default)]
    pub muted: bool,
    /// Audio track gain in centibels; 0 is unity.
    #[serde(default)]
    pub gain_cb: i16,
    /// When any audio track is soloed, only soloed audio tracks are heard.
    #[serde(default)]
    pub solo: bool,
}

/// Which tracks follow a ripple trim.
#[derive(Clone, Copy)]
enum Ripple {
    All,
    Track,
    None,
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SequenceMarker {
    pub frame: u64,
    pub name: String,
    /// A marker with a duration marks a range; zero is a single frame.
    #[serde(default)]
    pub duration: u64,
    /// Index into [`MARKER_COLORS`].
    #[serde(default)]
    pub color: u8,
}

/// Marker colour names, in the order the index refers to them.
pub const MARKER_COLORS: [&str; 8] = [
    "Cyan", "Green", "Yellow", "Orange", "Red", "Magenta", "Purple", "Blue",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShowSequence {
    pub name: String,
    /// Timecode base: 24, 25, 30, 50 or 60 frames per timecode second.
    pub fps: u32,
    /// 1 for whole rates; 1001 makes the rate `fps * 1000 / 1001` (23.976,
    /// 29.97, 59.94). See [`ShowSequence::rate`].
    #[serde(default = "one")]
    pub fps_denominator: u32,
    pub clips: Vec<SequenceClip>,
    pub markers: Vec<SequenceMarker>,
    /// Video tracks, bottom layer first. `clip.track` indexes this list.
    #[serde(default = "default_video_tracks")]
    pub tracks: Vec<SequenceTrack>,
    /// Audio tracks. `clip.track - AUDIO_TRACK_BASE` indexes this list.
    #[serde(default = "default_audio_tracks")]
    pub audio_tracks: Vec<SequenceTrack>,
    /// Sequence In/Out marks. Out is exclusive, like a clip end.
    #[serde(default)]
    pub mark_in: Option<u64>,
    #[serde(default)]
    pub mark_out: Option<u64>,
}

fn one() -> u32 {
    1
}

/// Four video tracks routed to decks A–D: the original four-deck arrangement.
pub fn default_video_tracks() -> Vec<SequenceTrack> {
    (0..DECK_COUNT)
        .map(|deck| SequenceTrack {
            deck: Some(deck),
            ..Default::default()
        })
        .collect()
}

pub fn default_audio_tracks() -> Vec<SequenceTrack> {
    vec![SequenceTrack::default(); 4]
}

impl Default for ShowSequence {
    fn default() -> Self {
        Self {
            name: "Main show".into(),
            fps: 30,
            fps_denominator: 1,
            clips: Vec::new(),
            markers: Vec::new(),
            tracks: default_video_tracks(),
            audio_tracks: default_audio_tracks(),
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

    /// The exact frame rate. `fps` alone is only the timecode base.
    pub fn rate(&self) -> SequenceRate {
        if self.fps_denominator == 1001 {
            SequenceRate {
                numerator: self.fps.saturating_mul(1000),
                denominator: 1001,
            }
        } else {
            SequenceRate {
                numerator: self.fps,
                denominator: 1,
            }
        }
    }

    pub fn timecode(&self, frame: u64) -> String {
        self.rate().timecode(frame)
    }

    pub fn track(&self, track: u8) -> Option<&SequenceTrack> {
        if is_audio(track) {
            self.audio_tracks.get(usize::from(track - AUDIO_TRACK_BASE))
        } else {
            self.tracks.get(usize::from(track))
        }
    }

    pub fn track_mut(&mut self, track: u8) -> Option<&mut SequenceTrack> {
        if is_audio(track) {
            self.audio_tracks
                .get_mut(usize::from(track - AUDIO_TRACK_BASE))
        } else {
            self.tracks.get_mut(usize::from(track))
        }
    }

    /// Every track number: video bottom to top, then audio.
    pub fn track_ids(&self) -> Vec<u8> {
        (0..self.tracks.len() as u8)
            .chain((0..self.audio_tracks.len() as u8).map(|index| AUDIO_TRACK_BASE + index))
            .collect()
    }

    /// Add a track above the others of its kind. New video tracks are not
    /// routed to a deck. Returns its track number.
    pub fn add_track(&mut self, audio: bool) -> Option<u8> {
        if audio {
            (self.audio_tracks.len() < MAX_AUDIO_TRACKS).then(|| {
                self.audio_tracks.push(SequenceTrack::default());
                AUDIO_TRACK_BASE + self.audio_tracks.len() as u8 - 1
            })
        } else {
            (self.tracks.len() < MAX_VIDEO_TRACKS).then(|| {
                self.tracks.push(SequenceTrack::default());
                self.tracks.len() as u8 - 1
            })
        }
    }

    /// Remove an empty, unlocked track; clips on tracks above move down one.
    /// The last video track stays.
    pub fn remove_track(&mut self, track: u8) -> bool {
        if self.locked(track) || self.clips.iter().any(|clip| clip.track == track) {
            return false;
        }
        if is_audio(track) {
            self.audio_tracks
                .remove(usize::from(track - AUDIO_TRACK_BASE));
        } else if self.tracks.len() > 1 {
            self.tracks.remove(usize::from(track));
        } else {
            return false;
        }
        for clip in &mut self.clips {
            if clip.track > track && is_audio(clip.track) == is_audio(track) {
                clip.track -= 1;
            }
        }
        true
    }

    /// The clip playback should show: skips muted tracks and disabled clips.
    pub fn playable_at(&self, track: u8, frame: u64) -> Option<&SequenceClip> {
        if self.track(track).is_none_or(|t| t.muted) {
            return None;
        }
        self.at(track, frame).filter(|clip| clip.enabled)
    }

    /// The four-deck bridge: what a live deck should show at a frame. Of the
    /// video tracks routed to the deck, the highest with a playable clip wins.
    pub fn playable_on_deck(&self, deck: u8, frame: u64) -> Option<&SequenceClip> {
        (0..self.tracks.len() as u8)
            .rev()
            .filter(|track| self.tracks[usize::from(*track)].deck == Some(deck))
            .find_map(|track| self.playable_at(track, frame))
    }

    /// A lower track routed to the same deck that is hidden at this clip's
    /// position: the bridge can only show one of them.
    pub fn deck_conflict(&self, clip: &SequenceClip) -> bool {
        let Some(deck) = self.track(clip.track).and_then(|track| track.deck) else {
            return false;
        };
        !is_audio(clip.track)
            && self.clips.iter().any(|other| {
                other.track != clip.track
                    && !is_audio(other.track)
                    && self.tracks[usize::from(other.track)].deck == Some(deck)
                    && other.start < clip.end()
                    && clip.start < other.end()
            })
    }

    pub fn clip(&self, id: u64) -> Option<&SequenceClip> {
        self.clips.iter().find(|c| c.id == id)
    }

    pub fn locked(&self, track: u8) -> bool {
        self.track(track).is_none_or(|t| t.locked)
    }

    fn editable(&self, id: u64) -> Option<usize> {
        let index = self.clips.iter().position(|c| c.id == id)?;
        (!self.locked(self.clips[index].track)).then_some(index)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if !SequenceRate::SUPPORTED.contains(&(self.fps, self.fps_denominator))
            || self.name.len() > 128
        {
            return Err("Invalid sequence name or frame rate");
        }
        if self.tracks.is_empty()
            || self.tracks.len() > MAX_VIDEO_TRACKS
            || self.audio_tracks.len() > MAX_AUDIO_TRACKS
            || self
                .tracks
                .iter()
                .any(|track| track.deck.is_some_and(|deck| deck >= DECK_COUNT))
            || self
                .audio_tracks
                .iter()
                .any(|track| !(MIN_GAIN_CB..=MAX_GAIN_CB).contains(&track.gain_cb))
        {
            return Err("Invalid sequence tracks");
        }
        if self.clips.len() > MAX_SEQUENCE_CLIPS || self.markers.len() > MAX_SEQUENCE_MARKERS {
            return Err("Sequence capacity exceeded");
        }
        let limit = u64::from(self.fps) * 21_600;
        for (i, clip) in self.clips.iter().enumerate() {
            if clip.id == 0
                || self.track(clip.track).is_none()
                || clip.asset == 0
                || clip.name.len() > 128
                || clip.duration == 0
                || clip.end() > limit
                || !(MIN_SPEED..=MAX_SPEED).contains(&clip.speed.abs())
                || !(MIN_GAIN_CB..=MAX_GAIN_CB).contains(&clip.gain_cb)
                || clip.fade_in > limit
                || clip.fade_out > limit
                || clip.source_end() > limit.saturating_mul(10)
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
        if self.markers.iter().any(|m| {
            m.frame > limit
                || m.duration > limit
                || m.name.len() > 128
                || usize::from(m.color) >= MARKER_COLORS.len()
        }) {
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
            let removed = (frame - clip.start) as i64;
            clip.start = frame;
            clip.resize(Edge::Head, removed);
        } else {
            clip.resize(Edge::Tail, -((clip.end() - frame) as i64));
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
        let locked: Vec<u8> = self
            .track_ids()
            .into_iter()
            .filter(|track| self.locked(*track))
            .collect();
        for clip in &mut self.clips {
            if clip.start >= from
                && track.is_none_or(|t| t == clip.track)
                && !locked.contains(&clip.track)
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
        let (head, tail) = Self::room(clip, source_len);
        match edge {
            Edge::Head => (-(head.min(clip.start as i64)), shrink),
            Edge::Tail => (-shrink, tail),
        }
    }

    /// Unused source frames after the clip's range, when the length is known.
    fn source_after(clip: &SequenceClip, source_len: SourceLen) -> i64 {
        source_len(clip).map_or(i64::MAX / 4, |len| {
            len.saturating_sub(clip.source_end()) as i64
        })
    }

    /// Timeline frames the head and the tail could grow before running out
    /// of source. A reversed clip's head grows into later source.
    fn room(clip: &SequenceClip, source_len: SourceLen) -> (i64, i64) {
        let before = clip.unscale(clip.source_in) as i64;
        let after = Self::source_after(clip, source_len);
        let after = if after >= i64::MAX / 8 {
            after
        } else {
            clip.unscale(after as u64) as i64
        };
        if clip.reversed() {
            (after, before)
        } else {
            (before, after)
        }
    }

    fn move_edge(clip: &mut SequenceClip, edge: Edge, delta: i64) {
        if edge == Edge::Head {
            clip.start = clip.start.saturating_add_signed(delta);
        }
        clip.resize(edge, delta);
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
        let ripple = if sync { Ripple::All } else { Ripple::Track };
        self.ripple_trim_with(id, edge, delta, source_len, ripple)
    }

    fn ripple_trim_with(
        &mut self,
        id: u64,
        edge: Edge,
        delta: i64,
        source_len: SourceLen,
        ripple: Ripple,
    ) -> i64 {
        let Some(index) = self.editable(id) else {
            return 0;
        };
        let clip = &self.clips[index];
        let (track, old_end) = (clip.track, clip.end());
        let (low, high) = match edge {
            // The head keeps its timeline position, so only source bounds apply.
            Edge::Head => (-Self::room(clip, source_len).0, clip.duration as i64 - 1),
            Edge::Tail => Self::edge_limits(clip, edge, source_len),
        };
        let delta = delta.clamp(low, high);
        let clip = &mut self.clips[index];
        let growth = match edge {
            Edge::Head => -delta,
            Edge::Tail => delta,
        };
        clip.resize(edge, delta);
        // Shift from the old end; the trimmed clip itself starts before it.
        match ripple {
            Ripple::All => self.shift_from(None, old_end, growth),
            Ripple::Track => self.shift_from(Some(track), old_end, growth),
            Ripple::None => {}
        }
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
        let delta = delta.clamp(
            -(clip.source_in as i64),
            Self::source_after(clip, source_len),
        );
        clip.source_in = clip.source_in.saturating_add_signed(delta);
        delta
    }

    /// Change a clip's speed, keeping the source range it shows: slower makes
    /// it longer, faster shorter. A longer clip stops at the next clip on its
    /// track, losing the end of what it would have played. Negative reverses.
    pub fn set_speed(&mut self, id: u64, speed: i32) -> bool {
        let Some(index) = self.editable(id) else {
            return false;
        };
        if !(MIN_SPEED..=MAX_SPEED).contains(&speed.abs()) || self.clips[index].speed == speed {
            return false;
        }
        let clip = &self.clips[index];
        let wall = self
            .clips
            .iter()
            .filter(|other| other.track == clip.track && other.start >= clip.end())
            .map(|other| other.start)
            .min()
            .unwrap_or(u64::MAX);
        let (used, low) = (clip.source_used(), clip.source_in);
        let clip = &mut self.clips[index];
        clip.speed = speed;
        clip.duration = clip.unscale(used).clamp(1, wall - clip.start);
        // Playback starts from the same picture: the range's low end going
        // forward, its high end going backward.
        clip.source_in = if clip.reversed() {
            (low + used).saturating_sub(clip.source_used())
        } else {
            low
        };
        true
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
    /// delta is limited so no clip passes the sequence start. The track delta
    /// applies to the group's video clips (or to its audio clips when it has
    /// no video), limited so they stay on existing, unlocked tracks of their
    /// kind. Overlaps are left for `validate`. Returns the deltas applied.
    pub fn move_clips(&mut self, ids: &[u64], delta: i64, tracks: i8) -> (i64, i8) {
        let locked: Vec<u8> = self
            .track_ids()
            .into_iter()
            .filter(|track| self.locked(*track))
            .collect();
        let moving = |clip: &SequenceClip| ids.contains(&clip.id) && !locked.contains(&clip.track);
        let group = || self.clips.iter().filter(|c| moving(c));
        let Some(first) = group().map(|c| c.start).min() else {
            return (0, 0);
        };
        let audio = group().all(|c| is_audio(c.track));
        let vertical = |clip: &SequenceClip| moving(clip) && is_audio(clip.track) == audio;
        let (base, count) = if audio {
            (i16::from(AUDIO_TRACK_BASE), self.audio_tracks.len() as i16)
        } else {
            (0, self.tracks.len() as i16)
        };
        let rows = || {
            self.clips
                .iter()
                .filter(|c| vertical(c))
                .map(|c| i16::from(c.track) - base)
        };
        let lowest = rows().min().unwrap_or(0);
        let highest = rows().max().unwrap_or(0);
        let mut tracks = i16::from(tracks).clamp(-lowest, (count - 1 - highest).max(0));
        // Step back toward home until no clip would land on a locked track.
        while tracks != 0 && rows().any(|row| locked.contains(&((base + row + tracks) as u8))) {
            tracks -= tracks.signum();
        }
        let delta = delta.max(-(first as i64));
        let vertical: Vec<u64> = self
            .clips
            .iter()
            .filter(|c| vertical(c))
            .map(|c| c.id)
            .collect();
        for clip in &mut self.clips {
            if !ids.contains(&clip.id) || locked.contains(&clip.track) {
                continue;
            }
            clip.start = clip.start.saturating_add_signed(delta);
            if vertical.contains(&clip.id) {
                clip.track = (i16::from(clip.track) + tracks) as u8;
            }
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
                clip.resize(Edge::Tail, -((clip.end() - start) as i64));
            } else {
                let removed = (end - clip.start) as i64;
                clip.start = end;
                clip.resize(Edge::Head, removed);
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
        for track in self.track_ids() {
            changed |= self.clear_range(track, start, end);
        }
        if changed {
            self.normalize_links();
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
    pub fn insert_edit(&mut self, clip: SequenceClip, sync: bool) -> Option<u64> {
        self.insert_edits(vec![clip], sync).first().copied()
    }

    /// Insert several clips that start together (a video clip and its audio)
    /// as one edit. They are linked to each other. Nothing changes unless
    /// every clip can be placed; the new identities are returned in order.
    pub fn insert_edits(&mut self, mut clips: Vec<SequenceClip>, sync: bool) -> Vec<u64> {
        let Some(start) = clips.first().map(|clip| clip.start) else {
            return Vec::new();
        };
        if clips
            .iter()
            .any(|clip| self.locked(clip.track) || clip.start != start)
            || self.clips.len() + clips.len() > MAX_SEQUENCE_CLIPS
        {
            return Vec::new();
        }
        let room = clips.iter().map(|clip| clip.duration).max().unwrap_or(0) as i64;
        let touched: Vec<u8> = if sync {
            self.track_ids()
        } else {
            clips.iter().map(|clip| clip.track).collect()
        };
        for track in &touched {
            self.split_track_at(*track, start);
        }
        if sync {
            self.shift_from(None, start, room);
        } else {
            for track in &touched {
                self.shift_from(Some(*track), start, room);
            }
        }
        self.place(&mut clips);
        self.normalize_links();
        clips.iter().map(|clip| clip.id).collect()
    }

    /// Overwrite edit: replace whatever occupies the clip's range on its track.
    /// The placed clip gets a fresh identity, which is returned.
    pub fn overwrite_edit(&mut self, clip: SequenceClip) -> Option<u64> {
        self.overwrite_edits(vec![clip]).first().copied()
    }

    /// Overwrite with several clips as one edit; they are linked to each other.
    pub fn overwrite_edits(&mut self, mut clips: Vec<SequenceClip>) -> Vec<u64> {
        if clips.is_empty() || clips.iter().any(|clip| self.locked(clip.track)) {
            return Vec::new();
        }
        let before = self.clips.clone();
        for clip in &clips {
            self.clear_range(clip.track, clip.start, clip.end());
        }
        if self.clips.len() + clips.len() > MAX_SEQUENCE_CLIPS {
            self.clips = before;
            return Vec::new();
        }
        self.place(&mut clips);
        self.normalize_links();
        clips.iter().map(|clip| clip.id).collect()
    }

    /// Add clips with fresh identities, linked to each other when several.
    /// Identity is chosen after any splits, which mint ids of their own.
    fn place(&mut self, clips: &mut [SequenceClip]) {
        let link = if clips.len() > 1 { self.next_link() } else { 0 };
        for clip in clips {
            clip.id = self.next_id();
            clip.link = link;
            self.clips.push(clip.clone());
        }
    }

    pub fn next_link(&self) -> u64 {
        self.clips.iter().map(|clip| clip.link).max().unwrap_or(0) + 1
    }

    /// A clip and everything linked to it, the clip itself first.
    pub fn linked(&self, id: u64) -> Vec<u64> {
        let link = self.clip(id).map_or(0, |clip| clip.link);
        std::iter::once(id)
            .chain(
                self.clips
                    .iter()
                    .filter(|clip| link != 0 && clip.link == link && clip.id != id)
                    .map(|clip| clip.id),
            )
            .collect()
    }

    /// A selection widened to include every linked partner.
    pub fn with_links(&self, ids: &[u64]) -> Vec<u64> {
        let mut all = Vec::new();
        for id in ids {
            for member in self.linked(*id) {
                if !all.contains(&member) {
                    all.push(member);
                }
            }
        }
        all
    }

    /// Link clips so they edit together. Needs two or more on unlocked tracks.
    pub fn link(&mut self, ids: &[u64]) -> bool {
        let members: Vec<usize> = ids.iter().filter_map(|id| self.editable(*id)).collect();
        if members.len() < 2 || members.len() != ids.len() {
            return false;
        }
        let link = self.next_link();
        for index in members {
            self.clips[index].link = link;
        }
        true
    }

    pub fn unlink(&mut self, ids: &[u64]) -> bool {
        let mut changed = false;
        for id in self.with_links(ids) {
            if let Some(index) = self.editable(id) {
                changed |= std::mem::take(&mut self.clips[index].link) != 0;
            }
        }
        changed
    }

    /// Keep links meaningful after splits and deletions. A link with one
    /// member is dropped. A link holding two clips from one track (a clip was
    /// cut) is divided into groups of clips that overlap in time, so the left
    /// pieces stay linked to each other and the right pieces to each other.
    pub fn normalize_links(&mut self) {
        let mut links: Vec<u64> = self.clips.iter().map(|clip| clip.link).collect();
        links.sort_unstable();
        links.dedup();
        for link in links.into_iter().filter(|link| *link != 0) {
            let members: Vec<usize> = (0..self.clips.len())
                .filter(|index| self.clips[*index].link == link)
                .collect();
            let shared_track = members.iter().enumerate().any(|(position, a)| {
                members[..position]
                    .iter()
                    .any(|b| self.clips[*a].track == self.clips[*b].track)
            });
            if members.len() > 1 && !shared_track {
                continue;
            }
            // Group members connected by overlapping in time.
            let mut group: Vec<usize> = (0..members.len()).collect();
            loop {
                let mut merged = false;
                for a in 0..members.len() {
                    for b in 0..a {
                        let (x, y) = (&self.clips[members[a]], &self.clips[members[b]]);
                        if group[a] != group[b] && x.start < y.end() && y.start < x.end() {
                            let (from, to) = (group[a], group[b]);
                            group
                                .iter_mut()
                                .filter(|g| **g == from)
                                .for_each(|g| *g = to);
                            merged = true;
                        }
                    }
                }
                if !merged {
                    break;
                }
            }
            let mut fresh = self.next_link();
            let mut assigned: Vec<(usize, u64)> = Vec::new();
            for (position, index) in members.iter().enumerate() {
                let size = group.iter().filter(|g| **g == group[position]).count();
                self.clips[*index].link = if size < 2 {
                    0
                } else if let Some((_, link)) = assigned.iter().find(|(g, _)| *g == group[position])
                {
                    *link
                } else {
                    // The first group keeps the original link.
                    let link = if assigned.is_empty() { link } else { fresh };
                    if !assigned.is_empty() {
                        fresh += 1;
                    }
                    assigned.push((group[position], link));
                    link
                };
            }
        }
    }

    /// Apply a one-clip edge or slip edit to a clip and its linked partners
    /// by the same amount: the largest that every one of them accepts.
    pub fn edit_linked(
        &mut self,
        id: u64,
        delta: i64,
        op: &dyn Fn(&mut ShowSequence, u64, i64) -> i64,
    ) -> i64 {
        let ids = self.linked(id);
        let mut delta = delta;
        // Each retry strictly shrinks the delta, so this ends.
        loop {
            let mut trial = self.clone();
            let applied: Vec<i64> = ids.iter().map(|id| op(&mut trial, *id, delta)).collect();
            let least = applied.iter().copied().min_by_key(|a| a.abs()).unwrap_or(0);
            if applied.iter().all(|a| *a == delta) {
                *self = trial;
                return delta;
            }
            if least == 0 || least.abs() >= delta.abs() {
                return 0;
            }
            delta = least;
        }
    }

    /// Ripple trim a clip and its linked partners together. Each partner's
    /// own track ripples; with `sync` every unlocked track ripples once.
    pub fn ripple_trim_linked(
        &mut self,
        id: u64,
        edge: Edge,
        delta: i64,
        source_len: SourceLen,
        sync: bool,
    ) -> i64 {
        let ids = self.linked(id);
        let mut delta = delta;
        loop {
            let mut trial = self.clone();
            let applied: Vec<i64> = ids
                .iter()
                .enumerate()
                .map(|(position, id)| {
                    let ripple = match (sync, position) {
                        (true, 0) => Ripple::All,
                        (true, _) => Ripple::None,
                        (false, _) => Ripple::Track,
                    };
                    trial.ripple_trim_with(*id, edge, delta, source_len, ripple)
                })
                .collect();
            let least = applied.iter().copied().min_by_key(|a| a.abs()).unwrap_or(0);
            if applied.iter().all(|a| *a == delta) {
                *self = trial;
                return delta;
            }
            if least == 0 || least.abs() >= delta.abs() {
                return 0;
            }
            delta = least;
        }
    }

    /// Razor a clip and its linked partners at one frame.
    pub fn split_linked(&mut self, id: u64, frame: u64) -> bool {
        let ids = self.linked(id);
        if ids.iter().any(|id| self.editable(*id).is_none()) {
            return false;
        }
        let mut changed = false;
        for id in ids {
            changed |= self.split(id, frame);
        }
        self.normalize_links();
        changed
    }

    /// Ripple-delete a clip and its linked partners as one edit.
    pub fn ripple_delete_linked(&mut self, id: u64, sync: bool) -> bool {
        let ids = self.linked(id);
        if ids.iter().any(|id| self.editable(*id).is_none()) {
            return false;
        }
        let removed: Vec<SequenceClip> = self
            .clips
            .iter()
            .filter(|clip| ids.contains(&clip.id))
            .cloned()
            .collect();
        self.clips.retain(|clip| !ids.contains(&clip.id));
        if sync {
            if let Some(first) = removed.first() {
                self.shift_from(None, first.end(), -(first.duration as i64));
            }
        } else {
            for clip in &removed {
                self.shift_from(Some(clip.track), clip.end(), -(clip.duration as i64));
            }
        }
        true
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
        right.resize(Edge::Head, offset as i64);
        clip.resize(Edge::Tail, -((clip.duration - offset) as i64));
        // A cut is not a fade: each piece keeps only its outer fade.
        right.fade_in = 0;
        clip.fade_out = 0;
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
            link: 0,
            legacy_linked_audio: false,
            speed: 100,
            gain_cb: 0,
            fade_in: 0,
            fade_out: 0,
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
    fn rate(fps: u32, denominator: u32) -> SequenceRate {
        ShowSequence {
            fps,
            fps_denominator: denominator,
            ..Default::default()
        }
        .rate()
    }

    #[test]
    fn fractional_rates_are_exact_and_do_not_drift_over_six_hours() {
        let ntsc = rate(30, 1001);
        assert_eq!((ntsc.numerator, ntsc.denominator), (30_000, 1001));
        assert!((ntsc.fps() - 29.970_029_97).abs() < 1e-6);
        // 630,000 frames of 29.97 are exactly 21,021 seconds: no rounding at all.
        assert_eq!(ntsc.time(630_000).unwrap().as_seconds(), 21_021.0);
        assert_eq!(
            ntsc.time(1).unwrap(),
            crate::MediaTime::new(1001, 30_000).unwrap()
        );
        // Seconds and frames round-trip at every boundary, far into the timeline.
        for frame in [0, 1, 2, 29, 30, 1799, 1800, 17_982, 647_351, 647_352] {
            for rate in [rate(24, 1001), ntsc, rate(60, 1001), rate(25, 1)] {
                assert_eq!(rate.frames_round(rate.seconds(frame)), frame);
                assert_eq!(rate.frames_floor(rate.seconds(frame)), frame);
            }
        }
        // A whole rate keeps its plain meaning.
        assert_eq!(rate(25, 1).seconds(250), 10.0);
        assert_eq!(rate(24, 1001).timebase(), 24);
    }

    #[test]
    fn mixed_rate_media_is_conformed_by_time_not_retimed() {
        let (film, ntsc, pal) = (rate(24, 1001), rate(30, 1001), rate(25, 1));
        // 23.976 in 29.97: five sequence frames show four source frames (2:3).
        let shown: Vec<u64> = (0..10).map(|frame| ntsc.convert(frame, film)).collect();
        assert_eq!(shown, vec![0, 0, 1, 2, 3, 4, 4, 5, 6, 7]);
        // The same second lands on the same picture at any pair of rates.
        assert_eq!(ntsc.convert(30_000, film), 24_000);
        assert_eq!(pal.convert(25 * 3600, rate(60, 1)), 60 * 3600);
        // 25 fps against 29.97 after an hour: no accumulated error.
        assert_eq!(pal.convert(90_000, ntsc), 107_892);
        assert_eq!(ntsc.convert(107_892, pal), 89_999);
        assert_eq!(ntsc.convert(107_893, pal), 90_000);
    }

    #[test]
    fn drop_frame_timecode_skips_numbers_at_minute_boundaries_only() {
        let ntsc = rate(30, 1001);
        assert!(ntsc.drop_frame() && rate(60, 1001).drop_frame());
        assert!(!rate(24, 1001).drop_frame() && !rate(30, 1).drop_frame());
        assert_eq!(ntsc.timecode(0), "00:00:00;00");
        assert_eq!(ntsc.timecode(1799), "00:00:59;29");
        // Frame numbers 00 and 01 are skipped at the start of minute one…
        assert_eq!(ntsc.timecode(1800), "00:01:00;02");
        // …but not at each tenth minute.
        assert_eq!(ntsc.timecode(17_981), "00:09:59;29");
        assert_eq!(ntsc.timecode(17_982), "00:10:00;00");
        // One hour of wall time reads one hour.
        assert_eq!(ntsc.timecode(107_892), "01:00:00;00");
        assert_eq!(rate(60, 1001).timecode(3600), "00:01:00;04");
        assert_eq!(rate(60, 1001).timecode(215_784), "01:00:00;00");
        // 23.976 and whole rates count every frame.
        assert_eq!(rate(24, 1001).timecode(1440), "00:01:00:00");
        assert_eq!(rate(30, 1).timecode(1800), "00:01:00:00");
        let mut s = ShowSequence {
            fps_denominator: 1001,
            ..Default::default()
        };
        assert_eq!(s.timecode(1800), "00:01:00;02");
        assert!(s.validate().is_ok());
        s.fps = 25;
        assert!(s.validate().is_err(), "25/1.001 is not a broadcast rate");
    }

    #[test]
    fn tracks_grow_shrink_and_route_to_decks() {
        let mut s = seq(vec![on(0, 1, 0, 30), on(3, 2, 0, 30)]);
        assert_eq!(s.track_ids(), vec![0, 1, 2, 3, 128, 129, 130, 131]);
        assert_eq!(
            (track_label(4), track_label(129)),
            ("V5".into(), "A2".into())
        );
        // Default routing is the original arrangement: V1–V4 on decks A–D.
        assert_eq!(s.playable_on_deck(0, 10).unwrap().id, 1);
        assert_eq!(s.playable_on_deck(3, 10).unwrap().id, 2);
        // A new track plays nowhere until it is routed.
        let top = s.add_track(false).unwrap();
        assert_eq!(top, 4);
        s.clips.push(on(top, 3, 10, 30));
        assert!(s.validate().is_ok());
        assert!((0..4).all(|deck| s.playable_on_deck(deck, 20).map(|c| c.id) != Some(3)));
        // Routed to deck A, the higher track wins where both have a clip.
        s.tracks[4].deck = Some(0);
        assert_eq!(s.playable_on_deck(0, 5).unwrap().id, 1);
        assert_eq!(s.playable_on_deck(0, 20).unwrap().id, 3);
        assert_eq!(s.playable_on_deck(0, 35).unwrap().id, 3);
        assert!(s.deck_conflict(s.clip(1).unwrap()) && !s.deck_conflict(s.clip(2).unwrap()));
        // Muting or disabling the winner lets the lower track through.
        s.tracks[4].muted = true;
        assert_eq!(s.playable_on_deck(0, 20).unwrap().id, 1);
        s.tracks[4].muted = false;
        // Only empty tracks can be removed; clips above move down with theirs.
        assert!(!s.remove_track(3));
        assert!(s.remove_track(1));
        assert_eq!(s.tracks.len(), 4);
        assert_eq!((s.clip(2).unwrap().track, s.clip(3).unwrap().track), (2, 3));
        assert_eq!(s.tracks[3].deck, Some(0));
        assert!(s.validate().is_ok());
        // Limits: sixteen of each kind, a valid deck, at least one video track.
        while s.add_track(true).is_some() {}
        assert_eq!(s.audio_tracks.len(), MAX_AUDIO_TRACKS);
        s.tracks[0].deck = Some(4);
        assert!(s.validate().is_err());
        let mut one = ShowSequence::default();
        one.tracks.truncate(1);
        assert!(!one.remove_track(0));
    }

    fn pair() -> ShowSequence {
        // Video on V1 and its audio on A1, then a second pair right after.
        let mut s = seq(vec![
            on(0, 1, 0, 60),
            on(AUDIO_TRACK_BASE, 2, 0, 60),
            on(0, 3, 60, 60),
            on(AUDIO_TRACK_BASE, 4, 60, 60),
        ]);
        for (id, link) in [(1, 1), (2, 1), (3, 2), (4, 2)] {
            s.clips.iter_mut().find(|c| c.id == id).unwrap().link = link;
        }
        s
    }

    #[test]
    fn linked_clips_trim_split_and_delete_together() {
        let mut s = pair();
        assert_eq!(s.linked(1), vec![1, 2]);
        assert_eq!(s.with_links(&[2, 3]), vec![2, 1, 3, 4]);
        // Razor cuts both; the left pieces and the right pieces pair up.
        assert!(s.split_linked(1, 20));
        let (left_v, left_a) = (s.at(0, 10).unwrap(), s.at(AUDIO_TRACK_BASE, 10).unwrap());
        let (right_v, right_a) = (s.at(0, 30).unwrap(), s.at(AUDIO_TRACK_BASE, 30).unwrap());
        assert_eq!(left_v.link, left_a.link);
        assert_eq!(right_v.link, right_a.link);
        assert_ne!(left_v.link, right_v.link);
        assert_ne!(right_v.link, s.clip(3).unwrap().link);
        assert!(s.validate().is_ok());
        // Ripple trim shortens both and each track closes up, staying in sync.
        let id = right_v.id;
        assert_eq!(
            s.ripple_trim_linked(id, Edge::Tail, -10, &|_| None, false),
            -10
        );
        assert_eq!(get(&s, 3), (50, 60, 12));
        assert_eq!(get(&s, 4), (50, 60, 12));
        // With sync the other tracks ripple once, not once per linked clip.
        let mut synced = pair();
        synced.clips.push(on(1, 9, 100, 10));
        assert_eq!(
            synced.ripple_trim_linked(1, Edge::Tail, -10, &|_| None, true),
            -10
        );
        assert_eq!(get(&synced, 3).0, 50);
        assert_eq!(get(&synced, 4).0, 50);
        assert_eq!(get(&synced, 9).0, 90);
        // Ripple delete removes the pair and closes both tracks.
        assert!(synced.ripple_delete_linked(2, false));
        assert_eq!(synced.clips.len(), 3);
        assert_eq!((get(&synced, 3).0, get(&synced, 4).0), (0, 0));
        assert!(synced.validate().is_ok());
    }

    #[test]
    fn linked_edge_edits_stop_where_any_partner_stops() {
        let mut s = pair();
        // The audio has only 5 more source frames; the video has plenty.
        let len = |clip: &SequenceClip| is_audio(clip.track).then_some(77);
        // Roll the cut between the pairs: every clip moves by the same amount.
        assert_eq!(
            s.edit_linked(1, 30, &|s, id, d| s.roll(id, Edge::Tail, d, &len)),
            5
        );
        assert_eq!((get(&s, 1), get(&s, 2)), ((0, 65, 12), (0, 65, 12)));
        assert_eq!((get(&s, 3), get(&s, 4)), ((65, 55, 17), (65, 55, 17)));
        // A locked partner blocks the edit entirely rather than desyncing.
        s.audio_tracks[0].locked = true;
        let before = s.clone();
        assert_eq!(
            s.edit_linked(1, -10, &|s, id, d| s
                .trim_edge(id, Edge::Tail, d, &|_| None)),
            0
        );
        assert!(!s.split_linked(1, 20) && !s.ripple_delete_linked(1, false));
        assert_eq!(s, before);
        // Slip moves both sources together.
        s.audio_tracks[0].locked = false;
        assert_eq!(
            s.edit_linked(3, -7, &|s, id, d| s.slip(id, d, &|_| None)),
            -7
        );
        assert_eq!((get(&s, 3).2, get(&s, 4).2), (10, 10));
    }

    #[test]
    fn links_are_made_broken_and_repaired() {
        let mut s = pair();
        assert!(s.unlink(&[1]));
        assert_eq!(s.linked(1), vec![1]);
        assert_eq!(s.clip(2).unwrap().link, 0);
        assert!(!s.link(&[1]));
        assert!(s.link(&[1, 2]));
        assert_eq!(s.linked(2), vec![2, 1]);
        // A lone survivor of a deleted pair is no longer linked.
        s.clips.retain(|c| c.id != 4);
        s.normalize_links();
        assert_eq!(s.clip(3).unwrap().link, 0);
        // An out-of-sync pair on different tracks stays linked.
        s.move_clips(&[2], 500, 0);
        s.normalize_links();
        assert_eq!(s.linked(1), vec![1, 2]);
        // Insert and overwrite place a linked pair as one edit.
        let mut s = seq(vec![on(0, 1, 0, 60), on(1, 2, 0, 60)]);
        let ids = s.insert_edits(
            vec![on(0, 0, 30, 20), on(AUDIO_TRACK_BASE, 0, 30, 20)],
            true,
        );
        assert_eq!(ids.len(), 2);
        assert_eq!(s.linked(ids[0]), ids);
        // Sync insert split and pushed V2 as well.
        assert_eq!(s.at(1, 55).unwrap().start, 50);
        assert!(s.validate().is_ok());
        let ids = s.overwrite_edits(vec![on(0, 0, 0, 10), on(AUDIO_TRACK_BASE, 0, 0, 10)]);
        assert_eq!(s.linked(ids[1]), vec![ids[1], ids[0]]);
        assert!(s.validate().is_ok());
        // A locked audio track refuses the whole edit.
        s.audio_tracks[0].locked = true;
        let before = s.clone();
        assert!(
            s.insert_edits(vec![on(0, 0, 0, 5), on(AUDIO_TRACK_BASE, 0, 0, 5)], false)
                .is_empty()
        );
        assert_eq!(s, before);
    }

    #[test]
    fn vertical_moves_stay_within_a_track_kind() {
        let mut s = pair();
        // A linked pair moved up: the video changes track, the audio stays.
        assert_eq!(s.move_clips(&[1, 2], 0, 2), (0, 2));
        assert_eq!(
            (s.clip(1).unwrap().track, s.clip(2).unwrap().track),
            (2, 128)
        );
        // Audio alone moves among audio tracks and stops at the last one.
        assert_eq!(s.move_clips(&[2], 0, 9), (0, 3));
        assert_eq!(s.clip(2).unwrap().track, 131);
        assert_eq!(s.move_clips(&[1], 0, 9), (0, 1));
        assert!(s.validate().is_ok());
    }

    #[test]
    fn speed_keeps_the_source_range_and_scales_every_edit() {
        // Faster: the same 60 source frames in half the time.
        let mut s = seq(vec![clip(1, 0, 60)]);
        assert!(s.set_speed(1, 200));
        assert_eq!(get(&s, 1), (0, 30, 12));
        let fast = s.clip(1).unwrap();
        assert_eq!((fast.source_used(), fast.source_end()), (60, 72));
        assert_eq!(
            (fast.source_at(0), fast.source_at(1), fast.source_at(29)),
            (12, 14, 70)
        );
        // A razor keeps the picture continuous across the cut.
        assert!(s.split(1, 10));
        let right = s.at(0, 10).unwrap().id;
        assert_eq!((get(&s, 1), get(&s, right)), ((0, 10, 12), (10, 20, 32)));
        // A head trim of 5 timeline frames skips 10 source frames.
        assert_eq!(s.trim_edge(right, Edge::Head, 5, &|_| None), 5);
        assert_eq!(get(&s, right), (15, 15, 42));
        // 8 source frames are left: the tail can grow 4 timeline frames.
        assert_eq!(s.trim_edge(right, Edge::Tail, 99, &|_| Some(80)), 4);
        assert_eq!(s.clip(right).unwrap().source_end(), 80);
        assert!(s.validate().is_ok());
        // Slower: longer, but it stops at the next clip instead of overlapping.
        let mut s = seq(vec![clip(1, 0, 60), clip(2, 100, 30)]);
        assert!(s.set_speed(1, 50));
        assert_eq!(get(&s, 1), (0, 100, 12));
        assert_eq!(s.clip(1).unwrap().source_used(), 50);
        assert_eq!(s.clip(1).unwrap().source_at(99), 61);
        assert!(s.validate().is_ok());
        // Out-of-range speeds, no-op changes and locked tracks are refused.
        assert!(!s.set_speed(1, 0) && !s.set_speed(1, 5) && !s.set_speed(1, 2000));
        assert!(!s.set_speed(1, 50));
        s.tracks[0].locked = true;
        assert!(!s.set_speed(1, 100));
        s.clips[0].speed = 0;
        assert!(s.validate().is_err());
    }

    #[test]
    fn reversed_clips_play_their_range_backwards_through_every_edit() {
        let mut s = seq(vec![clip(1, 0, 60)]);
        assert!(s.set_speed(1, -100));
        // Same range, same length; the first frame shows the range's last picture.
        assert_eq!(get(&s, 1), (0, 60, 12));
        let reversed = s.clip(1).unwrap();
        assert!(reversed.reversed());
        assert_eq!((reversed.source_at(0), reversed.source_at(59)), (71, 12));
        // Razor: the left piece holds the later source, the right the earlier.
        assert!(s.split(1, 20));
        let right = s.at(0, 20).unwrap().id;
        assert_eq!((get(&s, 1), get(&s, right)), ((0, 20, 52), (20, 40, 12)));
        assert_eq!(s.clip(1).unwrap().source_at(19), 52);
        assert_eq!(s.clip(right).unwrap().source_at(0), 51);
        // Trimming the head drops the latest source; the picture under the
        // frames that remain does not change.
        assert_eq!(s.trim_edge(1, Edge::Head, 5, &|_| None), 5);
        assert_eq!(get(&s, 1), (5, 15, 52));
        assert_eq!(s.clip(1).unwrap().source_at(0), 66);
        // Trimming the tail drops the earliest source.
        assert_eq!(s.trim_edge(right, Edge::Tail, -10, &|_| None), -10);
        assert_eq!(get(&s, right), (20, 30, 22));
        // Growing the tail reveals earlier source and stops at its start.
        assert_eq!(s.trim_edge(right, Edge::Tail, 99, &|_| None), 22);
        assert_eq!(get(&s, right), (20, 52, 0));
        // Growing the head reveals later source and stops at its end.
        let mut s = seq(vec![clip(1, 50, 20)]);
        assert!(s.set_speed(1, -100));
        assert_eq!(s.trim_edge(1, Edge::Head, -99, &|_| Some(40)), -8);
        assert_eq!(get(&s, 1), (42, 28, 12));
        assert_eq!(s.clip(1).unwrap().source_at(0), 39);
        // Reverse at half speed: 20 frames show 10 pictures, each twice.
        let mut s = seq(vec![clip(1, 0, 10)]);
        assert!(s.set_speed(1, -50));
        let slow = s.clip(1).unwrap();
        assert_eq!((slow.duration, slow.source_used()), (20, 10));
        assert_eq!(
            (slow.source_at(0), slow.source_at(1), slow.source_at(19)),
            (21, 21, 12)
        );
        assert!(s.validate().is_ok());
    }

    #[test]
    fn markers_carry_a_range_and_a_colour() {
        let mut s = ShowSequence::default();
        s.markers.push(SequenceMarker {
            frame: 30,
            name: "Chorus".into(),
            duration: 90,
            color: 4,
        });
        assert!(s.validate().is_ok());
        assert_eq!(MARKER_COLORS[usize::from(s.markers[0].color)], "Red");
        s.markers[0].color = 8;
        assert!(s.validate().is_err());
    }

    #[test]
    fn split_preserves_source_continuity_and_half_open_boundaries() {
        let mut s = ShowSequence::default();
        s.clips.push(clip(1, 30, 90));
        s.clips[0].link = 7;
        assert!(s.split(1, 60));
        assert_eq!(s.at(0, 59).unwrap().id, 1);
        assert_eq!(s.at(0, 60).unwrap().source_in, 42);
        assert!(s.clips.iter().all(|clip| clip.link == 7));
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
                ..Default::default()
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
