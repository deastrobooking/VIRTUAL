//! Source monitor audition: an isolated decoder that plays, steps and scrubs
//! project media. It never launches, seeks or otherwise alters a live deck, so
//! a source can be auditioned while the timeline is armed or a show is running.
//!
//! The UI owns the clock and asks for "the frame on screen at time T". A single
//! background thread answers the newest request only, so a slow decoder drops
//! frames instead of queueing work.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Instant;

use virtual_core::MediaTime;
use virtual_media::{
    DecodedRgbaFrame, FfmpegVideoDecoder, MovieMetadata, RgbaFrame, scale_rgba_to_fit,
};

use crate::pool::PoolAsset;

/// Preview frames are scaled down off the UI thread; the monitor is small.
pub(crate) const PREVIEW_EXTENT: [u32; 2] = [640, 360];
/// Stepping forward further than this reopens at a keyframe instead of decoding through.
const FORWARD_SECONDS: f64 = 2.0;
/// Slack when matching a requested time against decoded timestamps.
const TOLERANCE: f64 = 0.001;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AuditionRequest {
    pub path: PathBuf,
    pub time: MediaTime,
    /// Where to seek when the decoder cannot continue forward from where it is.
    pub seek_to: MediaTime,
    pub token: u64,
}

pub(crate) struct AuditionFrame {
    pub token: u64,
    pub time: MediaTime,
    pub result: Result<RgbaFrame, String>,
}

#[derive(Default)]
struct Slot {
    request: Option<AuditionRequest>,
    closed: bool,
}

/// One decoder thread. The request slot holds only the newest request.
pub(crate) struct AuditionWorker {
    slot: Arc<(Mutex<Slot>, Condvar)>,
    results: Receiver<AuditionFrame>,
}

struct Open {
    path: PathBuf,
    decoder: FfmpegVideoDecoder,
    /// The frame on screen, and the one after it once it has been decoded.
    held: Option<DecodedRgbaFrame>,
    ahead: Option<DecodedRgbaFrame>,
}

/// Decode the last frame that starts at or before the requested time.
fn serve(open: &mut Option<Open>, request: &AuditionRequest) -> Result<RgbaFrame, String> {
    let time = request.time.as_seconds();
    let reuse = open.as_ref().is_some_and(|open| {
        open.path == request.path
            && open.held.as_ref().is_some_and(|held| {
                let pts = held.pts.as_seconds();
                pts <= time + TOLERANCE && time - pts <= FORWARD_SECONDS
            })
    });
    if !reuse {
        // Close the previous file before opening another (or the same one).
        *open = None;
        let decoder = FfmpegVideoDecoder::open_for_preview(&request.path, Some(request.seek_to))
            .map_err(|error| error.to_string())?;
        *open = Some(Open {
            path: request.path.clone(),
            decoder,
            held: None,
            ahead: None,
        });
    }
    let open = open.as_mut().expect("decoder was opened above");
    loop {
        if open.ahead.is_none() {
            open.ahead = open
                .decoder
                .next_frame()
                .map_err(|error| error.to_string())?;
        }
        match &open.ahead {
            Some(ahead) if ahead.pts.as_seconds() <= time + TOLERANCE => {
                open.held = open.ahead.take();
            }
            // Either the next frame is later than the request or the file ended.
            _ => break,
        }
    }
    // A source whose first frame is later than the request shows that frame.
    let frame = open
        .held
        .as_ref()
        .or(open.ahead.as_ref())
        .ok_or("The source has no frame at this position")?;
    Ok(scale_rgba_to_fit(&frame.pixels, PREVIEW_EXTENT))
}

impl AuditionWorker {
    pub fn new() -> Self {
        let slot = Arc::new((Mutex::new(Slot::default()), Condvar::new()));
        let (outgoing, results) = mpsc::sync_channel(2);
        let shared = Arc::clone(&slot);
        std::thread::Builder::new()
            .name("virtual-source-audition".to_owned())
            .spawn(move || {
                let mut open = None;
                loop {
                    let request = {
                        let (lock, wake) = &*shared;
                        let mut slot = lock.lock().unwrap_or_else(PoisonError::into_inner);
                        loop {
                            if slot.closed {
                                return;
                            }
                            if let Some(request) = slot.request.take() {
                                break request;
                            }
                            slot = wake.wait(slot).unwrap_or_else(PoisonError::into_inner);
                        }
                    };
                    let result = serve(&mut open, &request);
                    if result.is_err() {
                        open = None;
                    }
                    let frame = AuditionFrame {
                        token: request.token,
                        time: request.time,
                        result,
                    };
                    if outgoing.send(frame).is_err() {
                        return;
                    }
                }
            })
            .expect("spawn source audition worker");
        Self { slot, results }
    }

    /// Replace any request the worker has not started yet.
    pub fn submit(&self, request: AuditionRequest) {
        let (lock, wake) = &*self.slot;
        lock.lock().unwrap_or_else(PoisonError::into_inner).request = Some(request);
        wake.notify_one();
    }

    pub fn try_recv(&self) -> Result<AuditionFrame, TryRecvError> {
        self.results.try_recv()
    }
}

impl Drop for AuditionWorker {
    fn drop(&mut self) {
        let (lock, wake) = &*self.slot;
        lock.lock().unwrap_or_else(PoisonError::into_inner).closed = true;
        wake.notify_one();
    }
}

/// Source frames per second as a fraction; falls back to the sequence rate.
fn rate(movie: &MovieMetadata, fps: u32) -> (i64, i64) {
    match movie.frame_rate {
        Some(rate) if rate.numerator > 0 && rate.denominator > 0 => {
            (i64::from(rate.numerator), i64::from(rate.denominator))
        }
        _ => (i64::from(fps.max(1)), 1),
    }
}

/// The Source monitor's transport. Positions are source seconds.
pub(crate) struct SourceAudition {
    source: Option<(u64, PathBuf)>,
    pub position: f64,
    pub playing: bool,
    /// Signed playback rate: J/K/L shuttle.
    pub rate: f64,
    /// Whether transport keys go to the Source monitor instead of the timeline.
    pub focused: bool,
    last_tick: Option<Instant>,
    next_token: u64,
    /// Results with an older token belong to a previous source.
    first_token: u64,
    requested: Option<MediaTime>,
    shown: Option<MediaTime>,
    pub texture: Option<egui::TextureHandle>,
    pub error: Option<String>,
}

impl Default for SourceAudition {
    fn default() -> Self {
        Self {
            source: None,
            position: 0.0,
            playing: false,
            rate: 1.0,
            focused: false,
            last_tick: None,
            next_token: 1,
            first_token: 1,
            requested: None,
            shown: None,
            texture: None,
            error: None,
        }
    }
}

impl SourceAudition {
    /// Media that can be auditioned: probed, readable moving pictures.
    pub fn playable(asset: &PoolAsset) -> Option<&MovieMetadata> {
        asset
            .movie
            .as_ref()
            .filter(|movie| asset.problem().is_none() && !virtual_media::is_single_image(movie))
    }

    /// Follow the selected asset. A different asset or file starts at its In.
    pub fn sync(&mut self, asset: Option<&PoolAsset>) {
        let source = asset
            .filter(|asset| Self::playable(asset).is_some())
            .map(|asset| (asset.id, asset.path.clone()));
        if source == self.source {
            return;
        }
        self.source = source;
        self.position = asset.map_or(0.0, |asset| asset.range().0);
        self.playing = false;
        self.rate = 1.0;
        self.last_tick = None;
        self.first_token = self.next_token;
        self.requested = None;
        self.shown = None;
        self.texture = None;
        self.error = None;
    }

    pub fn active(&self) -> bool {
        self.source.is_some()
    }

    fn index(&self, movie: &MovieMetadata, fps: u32) -> i64 {
        let (numerator, denominator) = rate(movie, fps);
        (self.position * numerator as f64 / denominator as f64 + 1e-6).floor() as i64
    }

    fn seconds(index: i64, movie: &MovieMetadata, fps: u32) -> f64 {
        let (numerator, denominator) = rate(movie, fps);
        index as f64 * denominator as f64 / numerator as f64
    }

    /// Start of the last whole frame, when the length is known.
    fn last(movie: &MovieMetadata, fps: u32) -> Option<f64> {
        let (numerator, denominator) = rate(movie, fps);
        movie.duration.map(|duration| {
            (duration.as_seconds() - denominator as f64 / numerator as f64).max(0.0)
        })
    }

    /// Source frame under the playhead, for display.
    pub fn frame(&self, movie: &MovieMetadata, fps: u32) -> u64 {
        self.index(movie, fps).max(0) as u64
    }

    pub fn seek(&mut self, seconds: f64, movie: &MovieMetadata, fps: u32) {
        self.position = seconds.clamp(0.0, Self::last(movie, fps).unwrap_or(f64::MAX));
    }

    pub fn step(&mut self, frames: i64, movie: &MovieMetadata, fps: u32) {
        self.playing = false;
        self.rate = 1.0;
        let index = self.index(movie, fps).saturating_add(frames).max(0);
        self.seek(Self::seconds(index, movie, fps), movie, fps);
    }

    pub fn toggle(&mut self, movie: &MovieMetadata, fps: u32) {
        self.rate = 1.0;
        if !self.playing && Self::last(movie, fps).is_some_and(|last| self.position >= last) {
            self.position = 0.0;
        }
        self.playing = !self.playing;
        self.last_tick = None;
    }

    pub fn stop(&mut self) {
        self.playing = false;
        self.rate = 1.0;
    }

    /// J/L: start in a direction, or double the speed when already going that way.
    pub fn shuttle(&mut self, direction: f64, movie: &MovieMetadata, fps: u32) {
        self.rate = if self.playing && self.rate.signum() == direction {
            (self.rate * 2.0).clamp(-4.0, 4.0)
        } else {
            direction
        };
        if direction > 0.0 && Self::last(movie, fps).is_some_and(|last| self.position >= last) {
            self.position = 0.0;
        }
        self.playing = true;
        self.last_tick = None;
    }

    /// Advance the audition clock; it stops at either end of the source.
    pub fn advance(&mut self, now: Instant, movie: &MovieMetadata, fps: u32) {
        let elapsed = self.last_tick.replace(now).map_or(0.0, |last| {
            now.saturating_duration_since(last).as_secs_f64()
        });
        if !self.playing {
            return;
        }
        let target = self.position + elapsed * self.rate;
        let last = Self::last(movie, fps);
        if target <= 0.0 && self.rate < 0.0 {
            self.position = 0.0;
            self.stop();
        } else if let Some(last) = last.filter(|last| target >= *last && self.rate > 0.0) {
            self.position = last;
            self.stop();
        } else {
            self.position = target.max(0.0);
        }
    }

    /// The decode request for the frame under the playhead, if it is not
    /// already on screen or on its way.
    pub fn request(&mut self, movie: &MovieMetadata, fps: u32) -> Option<AuditionRequest> {
        let (_, path) = self.source.as_ref()?;
        let (numerator, denominator) = rate(movie, fps);
        let ticks = self.index(movie, fps).max(0).checked_mul(denominator)?;
        let time = MediaTime::new(ticks, numerator).ok()?;
        if self.shown == Some(time) || self.requested == Some(time) {
            return None;
        }
        self.requested = Some(time);
        let token = self.next_token;
        self.next_token += 1;
        Some(AuditionRequest {
            path: path.clone(),
            time,
            // Seeking backward from the frame itself lands on its keyframe
            // when the probe built no index.
            seek_to: movie.keyframes.nearest_preceding(time).unwrap_or(time),
            token,
        })
    }

    /// Record a finished decode. Returns the pixels to show, if still wanted.
    pub fn accept(&mut self, frame: AuditionFrame) -> Option<RgbaFrame> {
        if frame.token < self.first_token || self.source.is_none() {
            return None;
        }
        if self.requested == Some(frame.time) {
            self.requested = None;
        }
        self.shown = Some(frame.time);
        match frame.result {
            Ok(pixels) => {
                self.error = None;
                Some(pixels)
            }
            Err(error) => {
                self.error = Some(error);
                self.playing = false;
                None
            }
        }
    }

    /// The worker died: forget what was in flight and say so.
    pub fn worker_failed(&mut self) {
        self.requested = None;
        self.shown = None;
        self.playing = false;
        self.error = Some("Source preview stopped; select the media again to retry.".into());
        self.first_token = self.next_token;
    }

    /// Whether a frame is still being decoded.
    pub fn pending(&self) -> bool {
        self.requested.is_some()
    }
}

impl crate::ui::UiState {
    /// Advance the Source monitor and return the frame it needs decoded.
    pub(crate) fn audition_tick(&mut self, now: Instant) -> Option<AuditionRequest> {
        let asset = self
            .session_active()
            .then(|| self.media_pool.selected_asset())
            .flatten();
        self.audition.sync(asset);
        let movie = asset.and_then(SourceAudition::playable)?;
        self.audition.advance(now, movie, self.sequence.fps);
        self.audition.request(movie, self.sequence.fps)
    }

    /// Transport and marking keys while the Source monitor has focus. Keys it
    /// does not use (Insert, Overwrite, undo, …) still reach the timeline.
    pub(crate) fn source_key(
        &mut self,
        code: winit::keyboard::KeyCode,
        modifiers: winit::keyboard::ModifiersState,
    ) -> bool {
        use winit::keyboard::KeyCode;
        if !self.audition.focused || !self.audition.active() {
            return false;
        }
        let fps = self.sequence.fps;
        let Some(id) = self.media_pool.selected else {
            return false;
        };
        let Some(movie) = self
            .media_pool
            .get(id)
            .and_then(SourceAudition::playable)
            .cloned()
        else {
            return false;
        };
        if modifiers.control_key() || modifiers.super_key() || modifiers.alt_key() {
            return false;
        }
        let shift = modifiers.shift_key();
        let audition = &mut self.audition;
        let editable = !self.session_editor.armed && !self.session_editor.playing;
        match code {
            KeyCode::Space if !shift => audition.toggle(&movie, fps),
            KeyCode::KeyK if !shift => audition.stop(),
            KeyCode::KeyL if !shift => audition.shuttle(1.0, &movie, fps),
            KeyCode::KeyJ if !shift => audition.shuttle(-1.0, &movie, fps),
            KeyCode::ArrowLeft => audition.step(if shift { -5 } else { -1 }, &movie, fps),
            KeyCode::ArrowRight => audition.step(if shift { 5 } else { 1 }, &movie, fps),
            KeyCode::Home if !shift => {
                audition.stop();
                audition.seek(0.0, &movie, fps);
            }
            KeyCode::End if !shift => {
                audition.stop();
                audition.seek(f64::MAX, &movie, fps);
            }
            KeyCode::KeyI | KeyCode::KeyO if shift => {
                let (start, end) = self.media_pool.get(id).map(PoolAsset::range).unwrap();
                audition.stop();
                if code == KeyCode::KeyI {
                    audition.seek(start, &movie, fps);
                } else if let Some(end) = end {
                    // Out is exclusive: park on the last frame inside the range.
                    let last = SourceAudition::seconds(1, &movie, fps);
                    audition.seek((end - last).max(start), &movie, fps);
                }
            }
            KeyCode::KeyI | KeyCode::KeyO if !editable => {
                self.session_editor.status =
                    "Pause and release the timeline before changing source marks".into();
            }
            KeyCode::KeyI => self.mark_source(id, true),
            KeyCode::KeyO => self.mark_source(id, false),
            KeyCode::Escape => audition.focused = false,
            _ => return false,
        }
        true
    }

    /// Set the selected asset's In or Out at the Source playhead. Out is
    /// exclusive, so it lands one frame after the frame on screen.
    pub(crate) fn mark_source(&mut self, id: u64, mark_in: bool) {
        let fps = self.sequence.fps;
        let Some(asset) = self.media_pool.get_mut(id) else {
            return;
        };
        let Some(movie) = SourceAudition::playable(asset) else {
            return;
        };
        let index = self.audition.index(movie, fps).max(0);
        let start = SourceAudition::seconds(index, movie, fps);
        let end = SourceAudition::seconds(index + 1, movie, fps);
        if mark_in {
            asset.mark_in = start;
            // Keep the range non-empty when In passes Out.
            if asset.mark_out.is_some_and(|out| out <= start) {
                asset.mark_out = None;
            }
        } else {
            asset.mark_out = Some(end);
            if asset.mark_in >= end {
                asset.mark_in = 0.0;
            }
        }
    }
}

impl crate::State {
    /// Drive the Source monitor: submit the frame it wants and install results.
    pub(crate) fn poll_audition(&mut self, now: Instant) {
        if let Some(request) = self.ui.audition_tick(now) {
            self.audition_worker.submit(request);
        }
        loop {
            let frame = match self.audition_worker.try_recv() {
                Ok(frame) => frame,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.ui.audition.worker_failed();
                    self.audition_worker = AuditionWorker::new();
                    break;
                }
            };
            if let Some(pixels) = self.ui.audition.accept(frame) {
                let [width, height] = pixels.extent;
                self.ui.audition.texture = Some(self.egui_state.egui_ctx().load_texture(
                    "source-audition",
                    egui::ColorImage::from_rgba_unmultiplied(
                        [width as usize, height as usize],
                        &pixels.data,
                    ),
                    egui::TextureOptions::LINEAR,
                ));
            }
            self.window.request_redraw();
        }
        if self.ui.audition.playing || self.ui.audition.pending() {
            self.window.request_redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use winit::keyboard::{KeyCode, ModifiersState};

    fn movie(path: &str, seconds: i64, fps: i32) -> MovieMetadata {
        MovieMetadata {
            path: path.into(),
            display_name: "take".into(),
            container: "mov".into(),
            stream_index: 0,
            codec: "h264".into(),
            codec_tag: *b"avc1",
            visible_extent: [64, 64],
            frame_rate: Some(virtual_media::FrameRate {
                numerator: fps,
                denominator: 1,
            }),
            duration: Some(MediaTime::new(seconds, 1).unwrap()),
            frame_count: None,
            has_audio: false,
            alpha: virtual_media::AlphaMode::Absent,
            decode_path: virtual_media::DecodePath::FfmpegVideo,
            health: virtual_media::MediaHealth::Usable,
            health_reason: String::new(),
            keyframes: virtual_media::KeyframeIndex::default(),
        }
    }

    fn state(seconds: i64) -> (crate::ui::UiState, u64) {
        let mut state = crate::ui::UiState::default();
        state.workspace = crate::ui::Workspace::Session;
        let path = PathBuf::from("/show/take.mov");
        let id = state.media_pool.add(path.clone()).unwrap();
        let token = state.media_pool.take_unrequested()[0].2;
        assert!(state.media_pool.complete(
            id,
            &path,
            token,
            Ok(movie("/show/take.mov", seconds, 25))
        ));
        state.media_pool.selected = Some(id);
        (state, id)
    }

    fn pixels() -> RgbaFrame {
        RgbaFrame {
            extent: [1, 1],
            data: vec![0, 0, 0, 255].into(),
        }
    }

    #[test]
    fn each_frame_is_requested_once_and_stale_results_are_dropped() {
        let (mut state, id) = state(4);
        let now = Instant::now();
        let first = state.audition_tick(now).unwrap();
        assert_eq!(first.time, MediaTime::ZERO);
        // Already on its way: not asked for again.
        assert!(state.audition_tick(now).is_none());
        assert!(state.audition.pending());
        assert!(
            state
                .audition
                .accept(AuditionFrame {
                    token: first.token,
                    time: first.time,
                    result: Ok(pixels()),
                })
                .is_some()
        );
        assert!(!state.audition.pending());
        assert!(state.audition_tick(now).is_none());
        // Stepping asks for exactly the next source frame.
        let movie = movie("/show/take.mov", 4, 25);
        state.audition.step(3, &movie, 30);
        let next = state.audition_tick(now).unwrap();
        assert_eq!(next.time, MediaTime::new(3, 25).unwrap());
        assert_eq!(state.audition.frame(&movie, 30), 3);
        // Relinking is a different source: the old decode must not land on it.
        state.media_pool.relink(id, "/show/other.mov".into());
        let token = state.media_pool.take_unrequested()[0].2;
        state.media_pool.complete(
            id,
            std::path::Path::new("/show/other.mov"),
            token,
            Ok(movie.clone()),
        );
        let fresh = state.audition_tick(now).unwrap();
        assert_eq!(fresh.path, PathBuf::from("/show/other.mov"));
        assert!(
            state
                .audition
                .accept(AuditionFrame {
                    token: next.token,
                    time: next.time,
                    result: Ok(pixels()),
                })
                .is_none()
        );
        // A decode error stops playback and is reported, not hidden.
        state.audition.playing = true;
        assert!(
            state
                .audition
                .accept(AuditionFrame {
                    token: fresh.token,
                    time: fresh.time,
                    result: Err("decode failed".into()),
                })
                .is_none()
        );
        assert_eq!(state.audition.error.as_deref(), Some("decode failed"));
        assert!(!state.audition.playing);
    }

    #[test]
    fn audition_follows_selection_and_ignores_unplayable_media() {
        let (mut state, id) = state(4);
        state.media_pool.get_mut(id).unwrap().mark_in = 2.0;
        // Starts at the asset's In.
        let request = state.audition_tick(Instant::now()).unwrap();
        assert_eq!(request.time, MediaTime::new(50, 25).unwrap());
        // Offline media and other workspaces have nothing to audition.
        state.media_pool.relink(id, PathBuf::new());
        assert!(state.audition_tick(Instant::now()).is_none());
        assert!(!state.audition.active());
        assert!(!state.source_key(KeyCode::Space, ModifiersState::empty()));
        let (mut state, _) = self::state(4);
        state.workspace = crate::ui::Workspace::default();
        assert_eq!(
            state.audition_tick(Instant::now()).is_some(),
            state.session_active()
        );
    }

    #[test]
    fn clock_plays_shuttles_and_stops_at_both_ends() {
        let movie = movie("/show/take.mov", 2, 25);
        let mut audition = SourceAudition::default();
        let now = Instant::now();
        audition.toggle(&movie, 30);
        audition.advance(now, &movie, 30);
        audition.advance(now + Duration::from_millis(500), &movie, 30);
        assert!((audition.position - 0.5).abs() < 1e-9);
        // Already playing forward: L doubles the rate.
        audition.shuttle(1.0, &movie, 30);
        assert_eq!(audition.rate, 2.0);
        audition.advance(now + Duration::from_millis(600), &movie, 30);
        audition.advance(now + Duration::from_millis(700), &movie, 30);
        assert!((audition.position - 0.7).abs() < 1e-9);
        // The end is the last whole frame, and playback stops there.
        audition.advance(now + Duration::from_secs(5), &movie, 30);
        assert!((audition.position - 1.96).abs() < 1e-9);
        assert!(!audition.playing);
        assert_eq!(audition.rate, 1.0);
        // Play from the end restarts; reverse stops at zero.
        audition.toggle(&movie, 30);
        assert_eq!(audition.position, 0.0);
        audition.seek(0.2, &movie, 30);
        audition.shuttle(-1.0, &movie, 30);
        audition.advance(now + Duration::from_secs(6), &movie, 30);
        audition.advance(now + Duration::from_secs(7), &movie, 30);
        assert_eq!(audition.position, 0.0);
        assert!(!audition.playing);
        // A paused clock does not bank elapsed time.
        audition.advance(now + Duration::from_secs(60), &movie, 30);
        audition.toggle(&movie, 30);
        audition.advance(now + Duration::from_secs(61), &movie, 30);
        assert_eq!(audition.position, 0.0);
    }

    #[test]
    fn source_keys_need_focus_and_mark_whole_frames() {
        let (mut state, id) = state(4);
        let plain = ModifiersState::empty();
        state.audition_tick(Instant::now());
        // Without focus the timeline keeps its keys.
        assert!(!state.source_key(KeyCode::ArrowRight, plain));
        state.audition.focused = true;
        for _ in 0..10 {
            assert!(state.source_key(KeyCode::ArrowRight, plain));
        }
        assert!(state.source_key(KeyCode::KeyI, plain));
        assert!(state.source_key(KeyCode::ArrowRight, ModifiersState::SHIFT));
        assert!(state.source_key(KeyCode::KeyO, plain));
        let asset = state.media_pool.get(id).unwrap();
        // In on frame 10, Out after frame 15: six frames at 25 fps.
        assert!((asset.mark_in - 0.4).abs() < 1e-9);
        assert!((asset.mark_out.unwrap() - 0.64).abs() < 1e-9);
        // Shift+I / Shift+O park on the first and last frame of the range.
        assert!(state.source_key(KeyCode::KeyO, ModifiersState::SHIFT));
        assert!((state.audition.position - 0.6).abs() < 1e-9);
        assert!(state.source_key(KeyCode::KeyI, ModifiersState::SHIFT));
        assert!((state.audition.position - 0.4).abs() < 1e-9);
        // An In at or after Out clears Out instead of leaving an empty range.
        assert!(state.source_key(KeyCode::End, plain));
        assert!(state.source_key(KeyCode::KeyI, plain));
        assert_eq!(state.media_pool.get(id).unwrap().mark_out, None);
        // Space plays the source, not the timeline.
        assert!(state.source_key(KeyCode::Home, plain));
        assert!(state.source_key(KeyCode::Space, plain));
        assert!(state.audition.playing && !state.session_editor.playing);
        assert!(state.source_key(KeyCode::KeyK, plain));
        // Marks are locked while the timeline is armed; auditioning is not.
        state.session_editor.armed = true;
        let before = state.media_pool.get(id).unwrap().mark_in;
        assert!(state.source_key(KeyCode::KeyI, plain));
        assert_eq!(state.media_pool.get(id).unwrap().mark_in, before);
        assert!(!state.session_editor.status.is_empty());
        assert!(state.source_key(KeyCode::ArrowLeft, plain));
        // Editing keys fall through to the timeline; Escape returns focus.
        assert!(!state.source_key(KeyCode::Comma, plain));
        assert!(!state.source_key(KeyCode::KeyZ, ModifiersState::SUPER));
        assert!(state.source_key(KeyCode::Escape, plain));
        assert!(!state.audition.focused);
    }

    /// Real decode: a file whose red level rises with time, so each decoded
    /// frame identifies its own position.
    #[test]
    fn worker_decodes_the_requested_frame_forward_backward_and_past_the_end() {
        let dir = std::env::temp_dir().join(format!("virtual-audition-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ramp.mp4");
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
            .arg("color=c=black:size=64x64:rate=10:duration=4,geq=r='60*T':g=0:b=0")
            .args(["-an", "-c:v", "mpeg4", "-q:v", "2", "-g", "10"])
            .arg(&file)
            .status()
            .expect("FFmpeg CLI is a build prerequisite");
        assert!(status.success());
        let probed = virtual_media::probe_movie(&file).unwrap();
        let worker = AuditionWorker::new();
        let mut token = 0;
        let mut show = |tenths: i64, path: &std::path::Path| {
            token += 1;
            let time = MediaTime::new(tenths, 10).unwrap();
            worker.submit(AuditionRequest {
                path: path.to_path_buf(),
                time,
                seek_to: probed.keyframes.nearest_preceding(time).unwrap_or(time),
                token,
            });
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                assert!(Instant::now() < deadline, "audition worker timed out");
                match worker.try_recv() {
                    Ok(frame) if frame.token == token => {
                        assert_eq!(frame.time, time);
                        break frame.result;
                    }
                    Ok(_) => {}
                    Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(5)),
                    Err(TryRecvError::Disconnected) => panic!("audition worker stopped"),
                }
            }
        };
        fn level(frame: RgbaFrame) -> i64 {
            assert_eq!(frame.extent, [64, 64]);
            i64::from(frame.data[0])
        }
        // Red is 6 per tenth of a second; codec and range conversion blur it a little.
        let near = |value: i64, tenths: i64| (value - tenths * 6).abs() <= 4;
        for tenths in [0, 1, 2, 25, 26, 5, 39, 12, 11] {
            let value = level(show(tenths, &file).unwrap());
            assert!(near(value, tenths), "frame {tenths} decoded red {value}");
        }
        // Past the end holds the last frame instead of failing.
        let value = level(show(80, &file).unwrap());
        assert!(near(value, 39), "past the end decoded red {value}");
        // An unreadable file is an error, and the worker keeps serving.
        assert!(show(0, &dir.join("missing.mp4")).is_err());
        let value = level(show(20, &file).unwrap());
        assert!(near(value, 20), "after an error decoded red {value}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
