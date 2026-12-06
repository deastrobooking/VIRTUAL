//! Audible timeline audio. A mixer thread decodes and mixes the sequence's
//! audio clips a fraction of a second ahead into a bounded buffer; the
//! output device drains it. Nothing here touches the live decks or the
//! audio-analysis input.
//!
//! Clock policy. While audio is running (forward play at normal speed with
//! the monitor on), the **device is the master clock**: the timeline position
//! is the sample the device has consumed, so picture follows sound and the
//! two cannot drift apart. In every other state (monitor off, no device,
//! shuttle faster or slower than 1×, reverse) the wall clock drives the
//! timeline as before and audio is silent.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use virtual_core::sequence::ShowSequence;
use virtual_core::sequence_audio::{
    MIX_CHANNELS, Peaks, SequenceMixer, frame_to_sample, limit, sample_to_frame,
};
use virtual_media::FileAudioSources;

/// Frames rendered per mixer step.
const BLOCK: usize = 1024;

/// What to play: a snapshot of the sequence, its media, and where to start.
pub(crate) struct Plan {
    pub sequence: ShowSequence,
    /// Pool asset id to file.
    pub paths: Vec<(u64, PathBuf)>,
    /// First timeline sample to play.
    pub start: i64,
}

#[derive(Default)]
struct Ring {
    samples: VecDeque<f32>,
    /// Which start request the buffered audio belongs to.
    generation: u64,
    /// Frames the device has taken since that start.
    played: u64,
    /// Whether a plan is playing: an empty buffer then counts as an underrun.
    active: bool,
    peaks: Peaks,
}

struct Shared {
    sample_rate: u32,
    ring: Mutex<Ring>,
    /// Wakes the mixer when the device makes room or a command arrives.
    wake: Condvar,
    /// The newest start (`Some`) or stop (`None`) not yet picked up.
    command: Mutex<Option<(u64, Option<Plan>)>>,
    generation: AtomicU64,
    underruns: AtomicU64,
    closed: AtomicBool,
    error: Mutex<Option<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// The device callback: hand over buffered audio, silence when short.
    fn fill(&self, out: &mut [f32]) {
        let mut ring = lock(&self.ring);
        let take = out.len().min(ring.samples.len()) / MIX_CHANNELS * MIX_CHANNELS;
        for (slot, sample) in out.iter_mut().zip(ring.samples.drain(..take)) {
            *slot = sample;
        }
        out[take..].fill(0.0);
        ring.played += (take / MIX_CHANNELS) as u64;
        if take < out.len() && ring.active {
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }
        drop(ring);
        self.wake.notify_one();
    }
}

/// The mixer thread and the buffer it shares with the output device.
pub(crate) struct AudioEngine {
    shared: Arc<Shared>,
}

impl AudioEngine {
    pub fn new(sample_rate: u32) -> Self {
        let shared = Arc::new(Shared {
            sample_rate: sample_rate.max(1),
            ring: Mutex::default(),
            wake: Condvar::new(),
            command: Mutex::new(None),
            generation: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            error: Mutex::new(None),
        });
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("virtual-session-audio".to_owned())
            .spawn(move || mix(&worker))
            .expect("spawn session audio mixer");
        Self { shared }
    }

    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate
    }

    /// The function the output device calls to fill a stereo block.
    pub fn filler(&self) -> impl FnMut(&mut [f32]) + Send + 'static {
        let shared = Arc::clone(&self.shared);
        move |out| shared.fill(out)
    }

    /// Start (or restart) playback. Audio from an earlier start is discarded
    /// at once, so nothing stale is heard after a seek.
    pub fn start(&self, plan: Plan) {
        self.command(Some(plan));
    }

    pub fn stop(&self) {
        self.command(None);
    }

    fn command(&self, plan: Option<Plan>) {
        let generation = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut ring = lock(&self.shared.ring);
            ring.samples.clear();
            ring.generation = generation;
            ring.played = 0;
            ring.active = plan.is_some();
        }
        *lock(&self.shared.command) = Some((generation, plan));
        self.shared.wake.notify_one();
    }

    /// Frames the device has consumed since the last start.
    pub fn played(&self) -> u64 {
        lock(&self.shared.ring).played
    }

    /// Frames mixed and waiting for the device.
    #[cfg(test)]
    pub fn buffered(&self) -> usize {
        lock(&self.shared.ring).samples.len() / MIX_CHANNELS
    }

    /// Peak levels since the last call, before limiting.
    pub fn take_peaks(&self) -> Peaks {
        std::mem::take(&mut lock(&self.shared.ring).peaks)
    }

    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }

    pub fn take_error(&self) -> Option<String> {
        lock(&self.shared.error).take()
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.shared.wake.notify_one();
    }
}

/// The mixer thread: keep about a fifth of a second mixed ahead of the device.
fn mix(shared: &Shared) {
    let target = shared.sample_rate as usize / 5;
    let mut playing: Option<(u64, SequenceMixer, FileAudioSources)> = None;
    let mut block = vec![0.0_f32; BLOCK * MIX_CHANNELS];
    loop {
        if shared.closed.load(Ordering::SeqCst) {
            return;
        }
        if let Some((generation, plan)) = lock(&shared.command).take() {
            playing = plan.map(|plan| {
                (
                    generation,
                    SequenceMixer::new(&plan.sequence, shared.sample_rate, plan.start),
                    FileAudioSources::new(shared.sample_rate, plan.paths),
                )
            });
        }
        let full = {
            let ring = lock(&shared.ring);
            let full = match &playing {
                Some((generation, ..)) => {
                    ring.generation != *generation || ring.samples.len() / MIX_CHANNELS >= target
                }
                None => true,
            };
            if full {
                // Nothing to do until the device drains or a command arrives.
                let _ = shared
                    .wake
                    .wait_timeout(ring, Duration::from_millis(10))
                    .unwrap_or_else(PoisonError::into_inner);
            }
            full
        };
        let Some((generation, mixer, files)) = playing.as_mut().filter(|_| !full) else {
            continue;
        };
        // Decoders for clips that will not sound in the next two seconds are closed.
        let keep: Vec<u64> = mixer
            .upcoming(i64::from(shared.sample_rate) * 2)
            .map(|voice| voice.clip)
            .collect();
        files.retain(&keep);
        mixer.render(&mut block, files);
        let peaks = limit(&mut block);
        if let Some(error) = files.last_error.take() {
            *lock(&shared.error) = Some(error);
        }
        let mut ring = lock(&shared.ring);
        // A newer start or a stop arrived while this block was being mixed.
        if ring.generation == *generation {
            ring.samples.extend(block.iter().copied());
            ring.peaks.left = ring.peaks.left.max(peaks.left);
            ring.peaks.right = ring.peaks.right.max(peaks.right);
            ring.peaks.clipped |= peaks.clipped;
        }
    }
}

/// Timeline audio as the toolbar shows it.
#[derive(Default)]
pub(crate) struct AudioMonitor {
    /// The operator's switch. Off by default: a timeline never makes sound
    /// on a show machine unless asked to.
    pub enabled: bool,
    pub device: String,
    pub left: f32,
    pub right: f32,
    /// Latched until clicked.
    pub clipped: bool,
    pub status: String,
    pub underruns: u64,
}

/// The device, the engine and where the current playback started.
#[derive(Default)]
pub(crate) struct SessionAudio {
    output: Option<virtual_io::AudioOutput>,
    engine: Option<AudioEngine>,
    /// First timeline sample of the running playback, and whether the device
    /// has begun to consume it.
    running: Option<(i64, bool)>,
}

/// What the timeline clock should do this frame.
#[derive(Debug, PartialEq)]
pub(crate) enum ClockStep {
    /// Audio is not the master: the wall clock advances the timeline.
    Wall,
    /// Start (or restart) audio at the playhead and hold the timeline there.
    Start,
    /// Follow the device: the timeline is on this frame.
    Follow(u64),
}

/// Decide the clock for one frame. `running` is the start sample of the
/// playback in progress; `played` the frames the device has taken since.
pub(crate) fn clock_step(
    wanted: bool,
    seek: bool,
    running: Option<i64>,
    played: u64,
    sequence: &ShowSequence,
    sample_rate: u32,
) -> ClockStep {
    match running {
        _ if !wanted => ClockStep::Wall,
        Some(start) if !seek => ClockStep::Follow(sample_to_frame(
            sequence.rate(),
            start + played as i64,
            sample_rate,
        )),
        _ => ClockStep::Start,
    }
}

impl crate::State {
    /// Open or close the device to match the monitor switch, then let audio
    /// drive the timeline clock when it can. Call before `process_sequence`.
    pub(crate) fn process_session_audio(&mut self) {
        let active = self.ui.session_active();
        let audio = &mut self.session_audio;
        let monitor = &mut self.ui.audio_monitor;
        if audio.output.as_ref().is_some_and(|output| output.failed()) {
            *audio = SessionAudio::default();
            monitor.enabled = false;
            monitor.status =
                "Audio device lost. The timeline continues silently; turn Audio on to retry."
                    .into();
        }
        if monitor.enabled && audio.output.is_none() {
            let mut engine = None;
            match virtual_io::open_default_output(|rate| {
                let created = AudioEngine::new(rate);
                let fill = created.filler();
                engine = Some(created);
                Box::new(fill)
            }) {
                Ok(output) => {
                    monitor.device = format!(
                        "{} · {} Hz · {} ch",
                        output.device, output.sample_rate, output.channels
                    );
                    monitor.status.clear();
                    audio.output = Some(output);
                    audio.engine = engine;
                }
                Err(error) => {
                    monitor.enabled = false;
                    monitor.status = format!("Audio output unavailable: {error}");
                }
            }
        } else if !monitor.enabled && audio.output.is_some() {
            *audio = SessionAudio::default();
            monitor.device.clear();
        }
        let editor = &mut self.ui.session_editor;
        editor.audio_frame = None;
        let Some(engine) = &audio.engine else {
            return;
        };
        // Audio plays forward at normal speed only; anything else is silent
        // and on the wall clock.
        let wanted = active && editor.playing && editor.shuttle == 1.0;
        let seek = editor.seek_requested;
        if !editor.armed {
            // Unarmed, nothing else consumes the request.
            editor.seek_requested = false;
        }
        let step = clock_step(
            wanted,
            seek,
            audio.running.map(|(start, _)| start),
            engine.played(),
            &self.ui.sequence,
            engine.sample_rate(),
        );
        match step {
            ClockStep::Wall => {
                if audio.running.take().is_some() {
                    engine.stop();
                }
            }
            ClockStep::Start => {
                let start =
                    frame_to_sample(self.ui.sequence.rate(), editor.frame, engine.sample_rate());
                engine.start(Plan {
                    sequence: self.ui.sequence.clone(),
                    paths: self
                        .ui
                        .media_pool
                        .assets()
                        .iter()
                        .map(|asset| (asset.id, asset.path.clone()))
                        .collect(),
                    start,
                });
                audio.running = Some((start, false));
                editor.audio_frame = Some(editor.frame);
            }
            ClockStep::Follow(frame) => {
                // The moment sound starts, decks re-seek so picture lines up
                // with it instead of with when Play was pressed.
                if let Some((_, started)) = &mut audio.running
                    && !*started
                    && engine.played() > 0
                {
                    *started = true;
                    editor.seek_requested |= editor.armed;
                }
                editor.audio_frame = Some(frame.max(editor.frame));
            }
        }
        let peaks = engine.take_peaks();
        monitor.left = monitor.left.max(peaks.left);
        monitor.right = monitor.right.max(peaks.right);
        monitor.clipped |= peaks.clipped;
        monitor.underruns = engine.underruns();
        if let Some(error) = engine.take_error() {
            monitor.status = format!("Audio: {error}");
        }
        if wanted {
            self.window.request_redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use virtual_core::sequence::{AUDIO_TRACK_BASE, SequenceClip};

    fn ramp(name: &str, seconds: u32) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("virtual-engine-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ramp.wav");
        // Left climbs 0→1 once a second: a sample's value is its source time.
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
            .arg(format!(
                "aevalsrc=exprs=mod(t\\,1)|0.25:sample_rate=48000:duration={seconds}"
            ))
            .args(["-c:a", "pcm_f32le"])
            .arg(&path)
            .status()
            .expect("FFmpeg CLI is a build prerequisite");
        assert!(status.success());
        (dir, path)
    }

    fn audio(id: u64, start: u64, duration: u64, source_in: u64) -> SequenceClip {
        SequenceClip {
            id,
            track: AUDIO_TRACK_BASE,
            asset: 1,
            legacy_slot: None,
            name: "take".into(),
            start,
            duration,
            source_in,
            link: 0,
            legacy_linked_audio: false,
            enabled: true,
            speed: 100,
            gain_cb: 0,
            fade_in: 0,
            fade_out: 0,
        }
    }

    /// Act as the output device: wait for the mixer, then take a block.
    fn pull(engine: &AudioEngine, frames: usize) -> Vec<f32> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while engine.buffered() < frames {
            assert!(Instant::now() < deadline, "mixer did not keep up");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut block = vec![9.0; frames * 2];
        let mut fill = engine.filler();
        fill(&mut block);
        block
    }

    fn expected(source: i64) -> f32 {
        source.rem_euclid(48_000) as f32 / 48_000.0
    }

    #[test]
    fn device_clock_and_delivered_samples_stay_locked_through_cuts_and_seeks() {
        let (dir, file) = ramp("locked", 6);
        // A cut every half second, each to a different place in the source.
        let ins = [45_u64, 7, 100, 60, 0, 130, 20, 75, 110, 33];
        let sequence = ShowSequence {
            clips: ins
                .iter()
                .enumerate()
                .map(|(index, source)| audio(index as u64 + 1, index as u64 * 15, 15, *source))
                .collect(),
            ..Default::default()
        };
        let source_at = |sample: i64| {
            let clip = (sample / 24_000) as usize;
            ins[clip] as i64 * 1600 + sample % 24_000
        };
        let engine = AudioEngine::new(48_000);
        let plan = |start| Plan {
            sequence: sequence.clone(),
            paths: vec![(1, file.clone())],
            start,
        };
        engine.start(plan(0));
        // Five seconds through ten clips in device-sized blocks: every
        // delivered sample is the one the edit calls for, and the clock is
        // exactly the count of samples delivered. No drift is possible.
        let mut delivered = 0_i64;
        for size in [256, 441, 512, 1024, 333].into_iter().cycle() {
            if delivered + size as i64 > 240_000 {
                break;
            }
            let block = pull(&engine, size);
            for (index, frame) in block.chunks_exact(2).enumerate() {
                let sample = delivered + index as i64;
                // Skip the sample at each source wrap, where the ramp drops.
                let want = expected(source_at(sample));
                assert!(
                    (frame[0] - want).abs() < 1e-4,
                    "timeline sample {sample} carried {} not {want}",
                    frame[0]
                );
            }
            delivered += size as i64;
            assert_eq!(engine.played(), delivered as u64);
            assert_eq!(
                clock_step(true, false, Some(0), engine.played(), &sequence, 48_000),
                ClockStep::Follow(sample_to_frame(sequence.rate(), delivered, 48_000))
            );
        }
        assert_eq!(engine.underruns(), 0);
        // A seek: the first sample out is the new position's, with nothing
        // left over from before, and the clock restarts from the seek.
        let seek = frame_to_sample(sequence.rate(), 100, 48_000);
        engine.start(plan(seek));
        assert_eq!(engine.played(), 0);
        let block = pull(&engine, 512);
        for (index, frame) in block.chunks_exact(2).enumerate() {
            let want = expected(source_at(seek + index as i64));
            assert!(
                (frame[0] - want).abs() < 1e-4,
                "after seek: {} not {want}",
                frame[0]
            );
        }
        assert_eq!(engine.played(), 512);
        // Stop: silence at once, the clock holds, and no underrun is counted.
        engine.stop();
        let mut fill = engine.filler();
        let mut block = vec![9.0; 256];
        fill(&mut block);
        assert!(block.iter().all(|sample| *sample == 0.0));
        assert_eq!((engine.played(), engine.underruns()), (0, 0));
        // Past the end of the audio the engine keeps time with silence.
        engine.start(plan(240_000));
        assert!(pull(&engine, 512).iter().all(|sample| *sample == 0.0));
        assert_eq!(engine.played(), 512);
        let peaks = engine.take_peaks();
        assert!(peaks.left <= 1.0 && !peaks.clipped);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_starved_device_gets_silence_and_the_clock_waits_for_it() {
        let (dir, file) = ramp("starved", 1);
        let sequence = ShowSequence {
            clips: vec![audio(1, 0, 30, 0)],
            ..Default::default()
        };
        let engine = AudioEngine::new(48_000);
        engine.start(Plan {
            sequence: sequence.clone(),
            paths: vec![(1, file), (2, dir.join("gone.wav"))],
            start: 0,
        });
        // Ask for far more than the mixer keeps ahead: the shortfall is
        // silence, counted as an underrun, and only real audio moves the clock.
        let _ = pull(&engine, 64);
        let mut fill = engine.filler();
        let mut block = vec![9.0; 48_000 * 2];
        fill(&mut block);
        let played = engine.played();
        assert!(played > 64 && played < 48_000);
        assert_eq!(block[block.len() - 1], 0.0);
        assert!(engine.underruns() >= 1);
        // The mix overloads: it is limited to full scale and flagged.
        let mut loud = sequence.clone();
        loud.clips[0].gain_cb = 240;
        engine.start(Plan {
            sequence: loud,
            paths: vec![(1, dir.join("ramp.wav"))],
            start: 24_000,
        });
        let block = pull(&engine, 256);
        assert!(block.iter().all(|sample| sample.abs() <= 1.0));
        assert!(engine.take_peaks().clipped);
        // A clip whose file is missing is silent and reported, not fatal.
        let mut missing = sequence.clone();
        missing.clips[0].asset = 2;
        engine.start(Plan {
            sequence: missing,
            paths: vec![(2, dir.join("gone.wav"))],
            start: 0,
        });
        assert!(pull(&engine, 256).iter().all(|sample| *sample == 0.0));
        assert!(engine.take_error().is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_clock_follows_audio_only_when_audio_can_be_master() {
        let sequence = ShowSequence {
            fps_denominator: 1001,
            ..Default::default()
        };
        let step = |wanted, seek, running, played| {
            clock_step(wanted, seek, running, played, &sequence, 48_000)
        };
        // Monitor off, paused, shuttling or reversing: the wall clock.
        assert_eq!(step(false, false, Some(0), 99), ClockStep::Wall);
        // Play pressed: start, then follow the device sample for sample.
        assert_eq!(step(true, false, None, 0), ClockStep::Start);
        assert_eq!(step(true, false, Some(0), 0), ClockStep::Follow(0));
        // 29.97: 8008 samples are exactly five frames.
        assert_eq!(step(true, false, Some(0), 8007), ClockStep::Follow(4));
        assert_eq!(step(true, false, Some(0), 8008), ClockStep::Follow(5));
        assert_eq!(step(true, false, Some(8008), 8008), ClockStep::Follow(10));
        // An hour in, still exact.
        assert_eq!(
            step(true, false, Some(0), 172_800_000),
            ClockStep::Follow(107_892)
        );
        // A seek or a mute change while playing restarts at the playhead.
        assert_eq!(step(true, true, Some(0), 5000), ClockStep::Start);
    }
}
