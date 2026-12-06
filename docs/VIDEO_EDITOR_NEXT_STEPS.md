# Video editor review and next steps

Review date: 2026-12-06. This is a roadmap toward Premiere-style workflows,
not a claim of Adobe Premiere Pro compatibility or feature parity. The review
covers the current working tree, including uncommitted editor and media changes.
Keep VIRTUAL's live-performance workflow and safety controls independent of the
editor; do not make a show depend on an offline rendering job.

## What exists today

- [Sequence model](../crates/virtual-core/src/sequence.rs): up to 32
  frame-based sequences per project, each with 1–16 video and 0–16 audio
  tracks, a 1024-clip limit, markers, exact rates (23.976, 24, 25, 29.97, 30,
  50, 59.94, 60) with drop-frame timecode, non-overlapping clips and
  half-open ranges. Video tracks are routed to the four live decks rather
  than being decks. Audio clips are first-class and link to their picture. Selection, trim, ripple, roll, slip, slide, razor, insert, overwrite,
  lift and extract are implemented.
- [Session UI](../crates/virtual-app/src/ui/session.rs) has snapping, shortcuts,
  track locks/mutes and 64 arrangement undo steps. The
  [media pool](../crates/virtual-app/src/pool.rs) gives files stable project
  identities and relinking. Source marks are stored in seconds.
- [Source and Program monitors](../crates/virtual-app/src/ui/monitors.rs):
  Source is an [isolated audition player](../crates/virtual-app/src/audition.rs)
  with play, shuttle, frame step, scrub and frame-aligned In/Out; it uses its
  own decoder thread and never touches a deck. It is silent and scaled down.
  Program is the live composite; the timeline must be armed to drive it.
- [Sequence playback](../crates/virtual-app/src/sequence.rs) uses the existing
  deck workers and a real-time planning clock. It is not certified
  frame-accurate, reverse is stepped, and editing is disabled while armed or
  playing. Current mixer, bus and effects settings affect the live image.
- [Project persistence](../crates/virtual-io/src/project.rs) currently uses
  version 10 and migrates older arrangements. The
  [OTIO exporter](../crates/virtual-io/src/sequence_export.rs) writes source
  edits on every video and audio track, not a rendered movie or baked
  VIRTUAL effects. Timeline audio plays through its own
  [engine](../crates/virtual-app/src/session_audio.rs) when switched on, and
  a sequence's mix exports as a WAV.

See [editor research](EDITOR_RESEARCH.md) for operator instructions and the
current interchange contract. Premiere's [feature overview](https://www.adobe.com/products/premiere/features.html)
and [editing tools](https://helpx.adobe.com/premiere/desktop/get-started/tour-the-workspace/tools-panel-and-options-panel.html)
are workflow references, not implementation specifications.

## Review findings to address first

1. **Playback is not yet a trustworthy editing preview.** The planning clock
   advances independently of decoder readiness, and Program is the live mixer
   output, not an isolated sequence render. A worker-level real-file seek test
   exists, but it does not exercise armed timeline playback end to end. Build
   an application-level harness for cuts, gaps, nonzero source In, relinks,
   seeking, decoder failure, reverse and release/re-arm; compare visible frames
   against known fixtures before promising frame accuracy.
2. **Media loading can fail without an actionable result.**
   [PoolWorker::submit](../crates/virtual-app/src/pool.rs) ignores send errors,
   leaving an asset loading if its worker has stopped; its request channel is
   unbounded. [Folder import](../crates/virtual-app/src/sequence.rs) also turns
   directory read errors into an empty list. Surface failures, bound queued work
   and test worker termination, unreadable folders, relinks and stale results.
3. **Unknown duration is treated as a ten-second source range.**
   [PoolAsset::range](../crates/virtual-app/src/pool.rs) falls back to ten
   seconds when neither duration nor Out is known. Make this explicitly
   provisional or require an explicit Out; verify actual source boundaries
   before rendering rather than silently presenting a guessed duration as fact.
4. **Timing and track identity constrained the design.** Addressed by
   milestone 1 below, except that source marks are still floating-point
   seconds and Program still shows at most four layers at once.
5. **Interchange is not a finished program.** OTIO does not bake effects or
   guarantee
   that a target editor respects VIRTUAL metadata. Keep interchange and movie
   render separate in the UI and test supported adapters explicitly.

## Delivery order

Each milestone should preserve existing show behavior, save/reload projects
without losing edits, expose errors and include focused automated tests. No
dates or full-parity claim are implied.

### 0. Stabilize the current editor

- Close the five findings above. Add fixtures for HAP and conventional video,
  nonzero timestamps, variable frame rate, missing/offline and short media.
  Exercise project reopen and live-output safety as well as decoder workers.
- Give probe, poster and playback failures distinct states and retry controls;
  limit worker queues and reject stale results after relink or project switch.
- Inspect the editor visually at small and large window sizes, including
  scrolling and keyboard focus; document results separately from unit tests.

**Exit:** A fixture sequence can be edited, saved, reopened and auditioned across
cuts without unexpected deck/output changes; failures are visible and
recoverable. Record measured preview limitations rather than claiming exact
timing without evidence.

### 1. Establish an NLE time and project foundation

- Specify rational sequence and source rates, frame/sample time conversion,
  rounding, half-open ranges, variable-frame-rate selection and drop-frame
  display separately from actual timing. Define behavior for mixed rates,
  offsets and long timelines.
- Decouple sequence tracks and clip instances from the four live decks. Define
  stacking, routing and a bounded resource budget; retain a clearly labeled
  four-deck performance bridge.
- Design independent video/audio tracks, source references, clip links and
  multiple sequences; migrate v1–v8 projects explicitly. Reject unsupported
  future versions instead of discarding data. Extend undo/redo atomically
  across linked edits.

**Exit:** Golden legacy and new-version projects round-trip; tests cover
24000/1001 and 30000/1001, timecode boundaries, mixed-rate cuts, long-duration
drift, linked edits and backward-version rejection.

**Status: implemented in project version 9.** What was decided:

- *Time.* A sequence rate is an exact ratio; frame `n` starts at
  `n × denominator / numerator` seconds. Marks in seconds round to the
  nearest frame, media length floors to whole frames, ranges are half-open.
  Drop-frame is display only (29.97 and 59.94; 23.976 counts every frame).
  Other-rate and variable-rate media is conformed by time: the frame shown is
  the last source frame at or before the sequence frame's start. Clip source
  positions are stored in sequence frames.
- *Tracks and decks.* Tracks are a list per sequence. Each video track has an
  optional route to deck A–D; that route is the four-deck bridge and the
  resource budget (four decoders). Tracks sharing a deck show the highest
  one with a clip. Unrouted tracks are editable and exported but not shown.
- *Audio and links.* Audio clips live on audio tracks and share a link id
  with their picture. Linked edits apply the same amount to every partner or
  not at all, in one undo step.
- *Sequences.* The project stores every sequence and which is open; each
  keeps its own undo history while the project is open.
- *Versions.* v1–v8 migrate on load; a newer version is refused.

Not done, and deliberately left for later milestones: sample-accurate audio
time (there is no audio decode yet), showing more than four layers at once
(needs the render graph of milestone 4), nested sequences, and source marks
stored as frames. Removing a track clears that sequence's undo history, and
undo history is not saved with the project.

### 2. Source audition and everyday editing

- **Done:** an isolated source decoder with playback, frame stepping, scrub
  and source-frame In/Out, without launching or altering a live deck; loading,
  offline and decode errors are shown. Remaining: source audio, a full-size
  or detachable monitor, and smooth reverse (it reopens per frame today).
  Keep Program's live/output status explicit until an isolated sequence
  preview exists.
- Add bins, search, sortable metadata, thumbnails and drag-to-timeline with
  visible insert/overwrite behavior. Add track targeting, marquee/track select,
  configurable shortcuts and scalable panel layouts.
- Add trim feedback, marker ranges/colors, speed/duration and reverse with
  defined linked-audio behavior. Preserve existing locks, snapping and undo
  semantics.

**Exit:** An editor can import, audition, mark, drag, trim, rearrange and undo a
  multi-source sequence without arming live output; source and sequence
  monitors remain independent. Test pointer, keyboard, offline and relink
  paths plus project reload.

**Status: implemented except three items.** Done: flat named bins, search,
sort by name/duration/use/import order, list thumbnails, drag from the bin to
a lane with an overwrite/insert ghost, track targeting, rubber-band and
track-select-forward selection, trim and slip feedback at the pointer, marker
colours and ranges, and per-clip speed and reverse (percent of normal, source
range preserved, applied to linked clips together, exported as an OTIO
`LinearTimeWarp`). Linked-audio behaviour for speed is defined as "same speed
as its picture"; pitch is undefined until audio plays. Tests drive the real
widgets with a simulated pointer and keys, including offline and relinked
media, and the v9 golden file round-trips a reversed clip, a ranged marker
and a bin.

Not done: **configurable shortcuts**, **scalable or dockable panels**, and
nested bins. The exit's "without arming live output" holds for importing,
auditioning, marking and editing; the isolated sequence preview from
milestone 4 now shows the cut at the playhead without arming, though smooth
playback of the sequence still needs the timeline armed. Armed
playback of retimed clips outside 25–400% and of reversed clips is stepped
seeking, not smooth motion.

### 3. Audible, editable audio

- Build bounded file audio decode, resampling, timeline scheduling and device
  output, separate from the existing live audio-analysis input. Define channel
  layouts, sample rate, gain, mute/solo, clipping and device loss behavior.
- Add independent audio clips/tracks, linked and unlinked A/V edits, waveform
  caches, fades, clip/track gain and meters. Support audio-only imports and
  preserve stream identity when a container has multiple streams.
- Choose and document an A/V master clock and drift correction policy for
  play, seek, pause and shuttle; make unsupported reverse/rate behavior clear.

**Exit:** Known-tone fixtures stay synchronized at cuts and after seeks over a
  sustained playback; tests measure sample positions and drift against an
  explicit project tolerance, verify linked/unlinked undo and test device
  disconnect. Exported audio must match the edit, not merely reference a file.

**Status: implemented in project version 10**, with the gaps listed below.

- *Time.* Sequence frame `f` starts at sample
  `round(f × denominator × rate / numerator)`; clip starts, ends and source
  positions all use that conversion, so cuts land on one sample with no gap
  or overlap ([sequence_audio.rs](../crates/virtual-core/src/sequence_audio.rs)).
- *Decode.* [audio_decode.rs](../crates/virtual-media/src/audio_decode.rs)
  reads a file's best audio stream as stereo `f32` at the mix rate by sample
  position, seeking with a 100 ms run-in. One decoder per sounding clip;
  decoders for clips more than two seconds away are closed.
- *Engine.* [session_audio.rs](../crates/virtual-app/src/session_audio.rs)
  mixes about 200 ms ahead on its own thread into a bounded buffer the device
  drains. A seek discards buffered audio immediately.
- *Clock policy.* The output device is master while audio plays (forward,
  1×); the timeline position is the count of samples consumed. Wall clock
  otherwise. There is no drift correction because there is nothing to
  correct: one clock at a time. Decks free-run between cuts as before and
  re-seek when sound starts and at cuts.
- *Tolerances measured by tests.* Lossless audio: the exact sample, across
  ten cuts and a seek, for five seconds through the threaded engine, with the
  clock equal to samples delivered. Resampled (44.1→48 kHz) and AAC audio:
  within 4 ms on a ramp fixture. Exported WAV: the exact 16-bit value at each
  cut and gap edge.
- *Levels.* Clip and track gain in tenths of a dB, linear fades, mute, solo,
  hard clip at full scale with an indicator, peak meters.
- *Device.* Default output device at its own rate; mono, stereo and wider
  layouts. A device error turns Audio off and returns the timeline to the
  wall clock. The channel mapping and the engine's behaviour when starved are
  tested; an actual unplug is not. Opening the real device was checked once
  by hand with silence on the development Mac.

Not done: sound in the Source monitor; scrub, shuttle, reverse and retimed
audio (all silent by design, and labelled); choosing an output device or
compensating its latency; choosing among several audio streams in one file;
anything but stereo; equal-power fades; a waveform cache on disk (waveforms
are rescanned each session); and audio in an exported movie, which is
milestone 4. Nobody has yet listened to it.

### 4. Deterministic preview and movie export

- Define a sequence render graph that uses the same composition and effect
  semantics for preview and export, without seizing live decks. Provide a
  fixed frame clock, decoder readiness, exact source mapping and explicit
  missing-media errors. Specify temporal-effect reset, warm-up, random seeds
  and treatment of live inputs/modulation.
- Add an offline job with progress, cancel, bounded GPU/CPU queues, disk and
  encoder errors, and safe temporary-file finalization. Render and mux audio.
  Start with a tested codec/container preset; add H.264, ProRes and HAP only
  where encoder availability and distribution licensing are verified.
- Treat live Program recording as a separate real-time capture path; it cannot
  substitute for offline sequence export.

**Exit:** A known A/V fixture exports the requested frame and sample ranges
  with correct duration and sync. Compare decoded output at cuts and effects
  against known preview frames within documented codec/color tolerances; test
  cancel, unavailable encoder, disk failure and repeatability.

**Status: implemented**, with the limits below.

- *Render graph.* [sequence_render.rs](../crates/virtual-app/src/sequence_render.rs)
  takes a detached scene (sequence, media, look) and a frame number and
  returns the picture: each deck's clip is found through the same track
  routing as live playback, its source frame is read by exact timestamp
  ([frame_reader.rs](../crates/virtual-media/src/frame_reader.rs)), and the
  four layers go through the same `FourDeckCompositor` as the live mix, on a
  private GPU device. Preview and export are the same function, so they
  cannot disagree.
- *Determinism.* Effect time is the frame's own time. Nothing carries from
  one frame to the next but decoder position, and the reader's answer does
  not depend on what was read before. LFO and audio-reactive modulation,
  master effects (including feedback and other temporal effects), output
  mapping, blackout and freeze are not rendered, which is how the temporal
  questions are settled for now: there is no history to reset or warm up.
  Live inputs (cameras, streams, generators) are not pool media and cannot
  be in a sequence.
- *Job.* One frame at a time on its own thread: at most one decoded frame
  per deck and one rendered frame in memory, no queues. Progress, cancel,
  preflight of every clip, explicit errors, and a temporary file renamed on
  success ([movie_export.rs](../crates/virtual-media/src/movie_export.rs)).
- *Presets.* FFV1/MKV, H.264/MOV and ProRes 422 HQ/MOV, each with PCM audio,
  offered only when the linked FFmpeg has the encoder. Availability was
  checked on the development Mac; **distribution licensing was not
  reviewed**, which the roadmap asked for before shipping H.264 or ProRes.
- *Measured.* Lossless export equals the preview on every pixel of every
  frame of a 45-frame fixture with cuts, a second track, a reversed clip and
  a double-speed clip; audio lands on the exact sample at the cut and at a
  sub-range start; duration matches; two exports are byte-identical. H.264
  and ProRes store BT.709 limited-range values within 3 code values of the
  ideal on flat colours, checked with the FFmpeg CLI. Cancel, an empty
  range, a missing folder, an odd size and missing media all fail without
  leaving a file.

Not done or not verified: a real disk-full failure mid-write (only a
missing folder is tested); an encoder that is genuinely absent (every
preset exists on the test machine, so only the message path is covered);
playback of the exported files in QuickTime, Premiere or Resolve; export
speed and GPU contention with a running show; and the isolated preview's
frame rate during playback. The app's decoders convert Y'CbCr to RGB with
swscale's default matrix regardless of a file's BT.709 tag, live and
offline alike, so HD sources are slightly off in colour before they reach
the mixer. That predates this work and export reproduces it faithfully.

### 5. Effects, transitions and finishing

- Persist per-clip effect instances and ordering; add parameter keyframes,
  interpolation and a timeline curve editor using stable parameter IDs.
  Distinguish clip, track and master effects from live modulation.
- Add transitions with handle validation and sensible failure feedback, then
  titles, masks, compositing controls and nested sequences. Define effect and
  transition behavior at boundaries and in offline rendering.
- Extend grading with scopes, curves and color-management metadata; explicitly
  define SDR/HDR conversion rather than assuming all sources share a space.

**Exit:** Animated effects, a transition and a nested edit survive undo and
  save/reload and render consistently at tested frames, including insufficient
  handles and temporal-effect boundaries.

### 6. Professional workflows and ecosystem

- Add proxies and relinking with original/proxy identity, cache invalidation
  and predictable switching; benchmark large projects and long-GOP media.
- Add multicamera synchronization/editing, captions and subtitle import/export,
  then transcription/text-based workflows if a suitable local or opt-in
  service is chosen. Do not send user media to a service without consent.
- Expand interchange only for mapped features and tested target adapters;
  report unsupported tracks/effects rather than silently losing them. Consider
  collaboration, plugin APIs and advanced AI separately after core editing,
  privacy, licensing and performance requirements are established.

**Exit:** Each shipped workflow has a documented format/feature support matrix,
  realistic project-size benchmarks, accessibility and platform checks, and
  reproducible round-trip or export tests.

## Verification from this review

Subsequent stabilization work bounded the media worker queues, added retry and
separate poster errors, and requires an explicit Out when duration is unknown.
Playback decision, clock and release/re-arm tests now run without live output;
a generated-file test connects those decisions to decoder workers and checks
decoded frames. This is still not an end-to-end armed Program-monitor test or
a measurement of real-time frame accuracy.
Session and CLI export now perform fresh media probes before writing, checking
audio-stream presence and source video duration. Single-image holds are
accepted from source frame zero. They do not validate audio duration or every
decoded frame, or establish whether a receiving adapter supports still holds.

A later pass added the isolated Source monitor player and made still images
hold from source frame zero through razor, head trims and slips, with a
default five-second hold. The Source decoder thread is tested against a
generated file (forward, backward, cross-keyframe, past the end, unreadable
file); playback smoothness and the on-screen layout were not measured.

The milestone 4 pass was verified with virtual-media (76, including the
movie writer against generated files), virtual-app (153, including GPU
render, export and preview tests that ran on the development Mac's GPU and
skip themselves where there is none) and strict Clippy.

The milestone 3 pass was verified with virtual-core (105), virtual-io (42
unit, 9 golden-file), virtual-media (73, including audio decode and WAV
export against generated files), virtual-app (149) and strict Clippy.

The milestone 2 pass was verified with virtual-core (100), virtual-io (41
unit, 9 golden-file), virtual-app (143) and strict Clippy. Speed and reverse
are tested as source-frame mapping and deck-mode decisions; no retimed clip
has been played through a real decoder or opened in another editor. The bin,
drop ghost and rubber band were exercised headlessly, not seen on screen.

The milestone 1 pass was verified with the suites of virtual-core (97),
virtual-io (41 unit, 9 golden-file), virtual-media, virtual-app (138) and
virtual-render, plus strict Clippy on core, io and app. Mixed-rate behaviour
is tested as a frame-mapping rule, not by decoding mixed-rate files; no
variable-frame-rate fixture exists yet. The new track headers, audio lanes
and sequence picker were exercised by headless widget tests, not seen on
screen. The counts below are from the earlier review.

- `cargo test -p virtual-core sequence::`: 15 passed.
- `cargo test -p virtual-io sequence_export::`: 2 passed.
- `PKG_CONFIG_PATH=/opt/homebrew/opt/ffmpeg@8/lib/pkgconfig cargo test -p virtual-app ui::session::`:
  17 passed.
- With the same FFmpeg 8 environment, `cargo test -p virtual-media real_files_decode_at_seeked_timestamps_across_source_changes`:
  1 passed. This exercises decoder workers, not the complete armed timeline.

The initial app test without the FFmpeg 8 path failed compiling `ffmpeg-next`
against the machine's default FFmpeg 9 headers; the documented FFmpeg 8 setup
passed. This review did not run the full workspace suite, inspect the UI on
screen, test a real display/audio device, or certify show-machine timing.
