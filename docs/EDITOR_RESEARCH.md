# Editing and performance workspace research

Research date: 2026-11-10. This is a workflow comparison, not a claim of feature parity.

## References and decisions

| Workflow | Reference behavior | VIRTUAL decision |
|---|---|---|
| Source vs program | Premiere's Source Monitor prepares individual clips; Program Monitor shows the assembled sequence | Separate A/B source preparation from the actual GPU Program monitor; the Session Source monitor plays pool media on its own decoder, so auditioning never touches a deck; the Performance A/B cards remain posters |
| Timeline tools | Premiere exposes selection, ripple/rolling trim, razor, slip, slide and pen tools | Selection, ripple, roll, razor, slip and slide tools edit by dragging with a live preview; every gesture is validated against the same overlap and source invariants and is one undo step. No pen tool until keyframes exist |
| Three-point editing | Premiere places a source range with Insert or Overwrite, positioned by sequence In/Out | Insert and Overwrite place the selected source at the playhead or sequence In; In+Out caps its length. Lift and Extract remove the marked range |
| Live mixing | Resolume composites layers into A/B buses before crossfading | Retain the existing A/B engine and controls in the Performance workspace; do not reinterpret a bus as an independent clip |
| Recording | Resolume records composition/layer/group/crossfader or advanced output without stopping mixing | Treat live recording as a separate capture job from offline sequence rendering |
| Export | Premiere exposes codec-dependent resolution, frame-rate and other video settings | Keep source-edit interchange separate from movie rendering; never imply an edit export includes WGSL effects |
| Media pool | Premiere's Project panel holds media by identity; sequences reference it, and offline media can be relinked | The timeline edits with a project media pool. A clip names an asset id, so any track plays any media, clips move between tracks, and relinking never disturbs the edit. The deck clip grid stays the separate live-performance surface |
| Planned show | Standard nonlinear editors use sequence time, source In, duration, tracks and markers | Store integer frames and an explicit rate in project v7; insert source ranges, reject same-track overlap and preserve source continuity at a split |

Primary sources:

- [Adobe: Source and Program Monitor](https://helpx.adobe.com/premiere/desktop/get-started/source-and-program-monitor-adjustments/about-source-monitor-and-program-monitor.html)
- [Adobe: editing tools](https://helpx.adobe.com/premiere/desktop/get-started/tour-the-workspace/tools-panel-and-options-panel.html)
- [Adobe: basic video export settings](https://helpx.adobe.com/premiere/desktop/render-and-export/export-files/basic-video-settings.html)
- [Resolume: composition and crossfader](https://resolume.com/support/en/composition)
- [Resolume: recording](https://resolume.com/support/en/recording)
- [OpenTimelineIO: file format](https://opentimelineio.readthedocs.io/en/v0.15/tutorials/otio-file-format-specification.html)
- [OpenTimelineIO: serialized schemas](https://opentimelineio.readthedocs.io/en/v0.18.0/tutorials/otio-serialized-schema.html)

## Implemented workspace pass

The application now fills its operator window rather than placing its editor
in a floating window over the output. Performance retains the clip-launch grid
and deck inspectors. Session / Edit presents A/B source preparation, a live
Program monitor, frame timecode, four video lanes, a ruler/playhead, source bin,
clip inspector, zoom, edit-point snapping, markers, six edit tools, track
lock/mute, sequence In/Out marks, a clip clipboard and 64-step arrangement
undo/redo. Project media is a pool separate from the deck clip grid; selecting
in it never launches anything.

A/B preparation cards show the selected clip poster for a layer on each bus,
source In/Out, explicit launch and layer transport, and Cut to A/B. The Program
monitor samples the finished composition on the GPU with an unorm view of its
sRGB storage, preserving egui's gamma convention. Output mapping and calibration
cards are presentation-only and do not appear in this composition monitor.

## Planned-show operation

1. Switch to Session / Edit and fill **Project · Media**: **Import…**, drop
   files or a folder on the workspace, or **Add deck clips** to take every file
   already loaded in the Performance grid. Each file becomes one asset with a
   stable id, however many times it is used. Up to 512 assets; live sources
   (cameras, streams, generators) are not pool media.
2. Pick or create a sequence in the **SEQUENCE** row above the timeline
   (New, Duplicate, Delete; up to 32). Each sequence keeps its own undo
   history and playhead; switching is disabled while armed or playing.
   Choose an empty sequence's frame rate: 23.976, 24, 25, 29.97, 30, 50, 59.94
   or 60. The rate is fixed after insertion so an edit cannot silently be
   retimed. Fractional rates are exact ratios (30000/1001, not 29.97), and
   29.97 and 59.94 show drop-frame timecode (`00:01:00;02`). Media at another
   rate is conformed by time, never retimed: a 23.976 source in a 29.97
   sequence repeats frames, it does not play faster.
3. Select media in the Project panel and set its source In/Out in the Source
   panel; the marks are saved with the asset. Click a video track's header
   button (**V1**, **V2**, …) to target it, set the ruler playhead, and
   insert. When the source has an audio stream and an audio track is targeted
   (click **A1**, **A2**, …; click the lit one again for picture only), the
   edit also places the sound as an audio clip linked to the picture. A
   sequence starts with four video and four audio tracks; **+ Video track**
   and **+ Audio track** add more (16 of each at most), and right-clicking an
   empty track's lane removes it, which clears that sequence's undo history
   because tracks above are renumbered. The Source monitor
   plays the selected asset on its own decoder: Play/Pause, frame step, a
   scrub bar, **Mark In** and **Mark Out** at the frame on screen. Click the
   monitor to send it the transport keys (Space, J/K/L, Left/Right, Home/End,
   I/O, Shift+I/O); Esc or a click on the timeline hands them back. It does
   not launch, seek or unbypass a deck, so it stays available while the
   timeline is armed, although marks can only change while released. The
   preview is scaled down, silent, drops frames when the decoder is slower
   than real time, and reverse reopens the file per frame, so it is stepped on
   long-GOP media. While the timeline is not armed, **Program shows an
   isolated preview of the sequence** at the playhead: the frame the tracks
   make through the mixer's current look, rendered on its own GPU device with
   its own decoders, so scrubbing and editing show the cut without touching a
   deck. It follows the playhead and drops frames during unarmed playback.
   It applies levels, buses, crossfader, layer order, transforms, blend modes
   and deck effects as they are set, but not master effects, LFO or
   audio-reactive modulation, output mapping, blackout or freeze, and it
   does not refresh when only a mixer control changes (move the playhead).
   A clip that cannot be shown is reported under the monitor instead of
   drawn black. Arm the timeline and Program is the live mix again. Media that is still loading, unreadable or offline cannot be
   inserted, and clips using it are outlined and labelled on the timeline.
   **Relink…** points an asset at another file and every clip follows.
   If a probe fails, select the asset to see the error and use **Retry**.
   A poster failure is reported separately and does not prevent editing with a
   successfully probed file. Retry and relink require a paused, released timeline.
   When a file's duration is unknown, set an explicit source Out before
   inserting it; this range is provisional and is not a verified media end.
   A PNG/JPEG still has no source timeline: the Source panel shows **Hold (s)**
   (5 s by default) for the length Insert and Overwrite place, and its tail
   trims without limit.
   **Remove** is only offered for media that no clip, undo step or copied
   clip still needs, in any sequence.
   The media list shows a poster and length per file. Type in **Search** to
   filter by name or bin, and sort by name, duration, most used or import
   order. To file media in a bin, select it and type a bin name in **Bin**;
   bins appear as filter buttons above the list and are saved with the
   project. Drag a file from the list onto a video lane to place it there at
   the frame under the pointer: it overwrites by default and inserts with
   Cmd/Ctrl held, and a ghost with a label shows which before you release.
   The drop snaps to edit points, markers and the playhead (Shift disables
   snapping), ignores sequence In/Out, and is one undo step.
4. Edit on the timeline. Track headers stay fixed while the lanes scroll.
   - **Insert (,)** places the selected source at the playhead and pushes later
     clips right, splitting a clip it lands inside. **Overwrite (.)** replaces
     whatever is there. With a sequence In set the source goes there instead;
     with In and Out its length is capped to the range. The playhead moves to
     the end of the new clip.
   - **Selection (V)**: drag a clip to move it in time and onto another track
     (the lane under the pointer; locked tracks are skipped), drag an edge to
     trim. Video clips move among video tracks and audio clips among audio
     tracks. A video track plays through the live deck its header routes it
     to (**→ Deck A**; click to step through A–D and none), so moving a clip
     to a track on another deck changes which layer, level and effects it
     plays through. V1–V4 start on decks A–D and added tracks start unrouted:
     their clips are labelled "no deck" and do not appear in Program. Several
     tracks may share a deck; where they overlap the highest track with a
     clip is shown and the others are labelled "shares its deck". A trim
     stops at the neighbouring clip, at the start of the source and, when the
     media length is known, at its end. Shift- or Cmd/Ctrl-click adds to the
     selection; a move carries every selected clip.
   - **Ripple (R)**: drag an edge; later clips follow so no gap opens.
     **Roll (N)**: drag a cut; one clip grows as its neighbour shrinks.
     **Slip (Y)**: drag a clip to change its source frames in place.
     **Slide (U)**: drag a clip between neighbours, which trim to make room.
     **Razor (C)**: click to cut; Shift-click cuts every unlocked track.
   - Drags preview live and show the frame offset. A drop that would overlap
     another clip is refused. **Snap (S)** pulls dragged clips and edges onto
     edit points, markers, In/Out and the playhead; hold Shift to suspend it.
     Shift while scrubbing the ruler snaps the playhead.
   - **Mark In (I) / Out (O)** set a sequence range; Out is exclusive, so
     marking Out on an edit point ends the range exactly at that cut.
     **Lift (;)** clears the range on unlocked tracks and leaves the gap;
     **Extract (')** also closes it on all of them. Marks may be set during
     playback.
   - **Add edit (Cmd/Ctrl+K)** cuts selected clips at the playhead, or every
     unlocked track when none is under it. **Q / W** ripple-trim from the
     previous edit to the playhead, or from the playhead to the next edit;
     with Shift they leave the gap. Delete lifts the selection, Shift+Delete
     ripple-deletes it. Right-click a gap for **Ripple delete gap**.
   - **Ripple all tracks** makes ripple trims, insert, ripple delete and paste
     insert shift every unlocked track together, splitting clips that cross an
     insert point. Off (default), only the edited track moves. Cue markers
     never ripple.
   - **Lock** stops all edits to a track, including ripples from other tracks.
     **Mute** keeps a track's clips but drops it from playback. A disabled clip
     (Shift+E) likewise holds its place without playing. Lock and mute are not
     undo steps.
   - Cmd/Ctrl+C/X/V copy, cut and paste clips onto their own tracks at the
     playhead, overwriting; Cmd/Ctrl+Shift+V paste-inserts. Alt+Left/Right
     nudges the selection one frame (five with Shift); Alt+Up/Down moves it a
     track.
   - **Track select (A)**: click a clip to select it and everything after it
     on its track (Shift: on every unlocked track); drag to move the run.
     With any tool but Razor, dragging from empty lane space rubber-band
     selects every clip the band touches.
   - While an edge is dragged the pointer shows the change and the length the
     clip will have; a slip shows the new source range.
   - **Speed** in the clip inspector (10–1000%, presets, **Reverse**) keeps
     the clip's source range: slower makes it longer, faster shorter. A clip
     that would run into the next one stops there and loses the end of what
     it would have played. Linked clips change together. Edits on a retimed
     clip keep the picture under every remaining frame, to within one source
     frame at speeds that do not divide evenly. On a reversed clip the head
     holds the later source. Armed playback runs a clip forward on its deck
     between 25% and 400% (shuttle included); slower, faster or reversed
     clips are stepped with a seek about every 80 ms, so they are a preview,
     not smooth motion. There is no frame blending or pitch handling.
   - Markers are listed under the timeline, where they can be renamed, moved,
     coloured, given a length (a ranged marker draws as a band in the ruler)
     and deleted. M adds one, also during playback.
5. Audio clips are real clips on audio tracks: they are selected, moved,
   trimmed, razored and deleted like video clips. A picture and the sound
   placed with it are **linked** (shown with ⛓). With **Linked selection**
   on, selecting or editing one carries the other by the same amount, as one
   undo step; an edit stops where either clip must stop, and a locked partner
   blocks the edit rather than letting the pair drift. Hold Alt while
   clicking or dragging, or turn Linked selection off, to edit one clip alone
   (an L- or J-cut); the pair stays linked. Cmd/Ctrl+L, the inspector or the
   clip menu links and unlinks a selection. The Source panel reports whether
   an audio stream was detected and an audio clip whose source has none is
   outlined. Detection does not imply that audio can be decoded or played.
   **Timeline audio.** Turn on **Audio** in the timeline toolbar to hear
   the sequence on the system's default output device. It is off by default
   and is not saved, so a show machine never makes sound unasked. Audio does
   not need the timeline armed: you can hear an edit without the decks.
   - It plays forward at normal speed only. During J/L shuttle at other
     speeds, and in reverse, the timeline is silent. Retimed and reversed
     audio clips are silent and labelled.
   - While audio is playing, the **output device is the timeline's clock**:
     the playhead is the sample the device has consumed, so picture follows
     sound and they cannot drift apart. When sound starts, armed decks
     re-seek once to line up with it. Otherwise the wall clock drives the
     timeline, as before. Device output latency is not compensated, so sound
     is heard later than the playhead by the device's buffer.
   - Clip **Gain** (−60 to +24 dB) and linear **Fade in/out** are in the clip
     inspector; a razor leaves no fade at the cut. Each audio track header has
     **Solo** and a track gain in dB, with Mute beside Lock. Track gain, solo
     and mute are not undo steps, like lock.
   - The toolbar meters show the mix's peaks. Sums above full scale are hard
     clipped and **CLIP** lights until clicked.
   - If the device is unplugged or fails, Audio turns itself off with a
     message and the timeline carries on silently on the wall clock; turn
     Audio on again to retry. If the mixer cannot keep up, the gap is silence
     and the playhead waits for it.
   - Audio clips draw a waveform once their file has been scanned.
   - Audio-only files (WAV, AIFF, MP3, M4A, AAC, FLAC) import into the pool
     and go on the targeted audio track. They cannot be auditioned in the
     Source monitor, which has no sound.
   - **Export audio…** mixes the open sequence to a 48 kHz 16-bit stereo WAV:
     the same cuts, gains and fades the timeline plays. An unreadable source
     fails the export rather than exporting silence.
   The mix is stereo; a file's best audio stream is used and its other
   streams are ignored. Sources at another sample rate are resampled.
   **Chroma Key** below the timeline adds a key to the targeted deck's package
   slot. Its RGB, tolerance, edge softness and spill controls affect that live
   deck in both Session and Performance; they are not per-clip edits and are
   not baked into OTIO. An occupied package slot must be cleared first.
   **Stop-motion · imported frames** assembles the Project pool's PNG/JPEG
   files in filename order at one timeline frame each on the targeted track.
   The operation refuses overlaps or a locked track and can be undone. This is
   an arrangement prototype: it does not capture camera frames or provide
   onion skinning, and real-time decoder loading may skip or black out frames.
   Still clips always play and export from source frame zero: razor, head
   trims and slips on a still leave its source In at zero.
   Save with the normal project controls. Version 10 adds clip gain and
   fades and track gain and solo to version 9, which stores every sequence
   and which one is open, exact rates, tracks with their deck routing, audio
   clips and links, the media pool, track lock/mute, disabled clips and
   In/Out marks; older app versions reject it rather than discard them, and
   this version rejects files from a newer one. Version 8 and earlier
   timelines load with V1–V4 routed to decks A–D, and each clip that was
   flagged "linked audio" gains an audio clip on the matching audio track,
   linked to it. Versions 1–6 load with an
   empty arrangement. Earlier timelines named a deck slot per clip: on load
   each such slot's file becomes a pool asset shared by the clips that used
   it, and a clip whose slot was empty keeps its place with an offline asset
   to relink. Pool paths inside the show folder are stored relative to it,
   like deck clips.
6. Play runs the planning clock. **Drive live Program** explicitly arms deck
   control; arming immediately auditions the current frame, even while paused.
   Keep external output disabled when editing away from the stage.
7. Armed playback uses existing decoder workers and seeks, drives sources at
   the shuttle rate (1×, 2× or 4× forward), bypasses track gaps, muted tracks
   and disabled clips, pauses at the end and honors the current mixer,
   effects, bus assignments and master controls. Offline, unreadable or
   too-short media is bypassed with a status message. A deck is relaunched
   only when the next clip uses different media; cuts within one asset keep
   the decoder running and seek only when the source position jumps. While
   armed, a deck no longer claims a clip-grid slot. Release timeline restores the previous
   bypass flags and pauses the layers; the last launched sources remain loaded.
   Decks cannot play backwards: reverse shuttle (J) holds them paused and
   scrubs with a seek roughly every 80 ms, so armed reverse is a stepped preview.

Session shortcuts follow Premiere where they can; the full list is under
**Keyboard shortcuts** below the timeline. Transport: Space, J/K/L shuttle,
Left/Right one frame (five with Shift, repeating while held), Up/Down edit
points, Home/End, Shift+I/O go to In/Out, Shift+M and Cmd/Ctrl+Shift+M next and
previous marker. View: =/− zoom, \ fit. Cmd/Ctrl+Z undo, Cmd/Ctrl+Shift+Z redo.

Two deliberate differences: **B stays the emergency blackout**, so the ripple
tool is on R; and plain **O marks Out** in this workspace instead of toggling
the output window, which keeps its toolbar control. Text fields retain keyboard
ownership. Structural edits are disabled while armed or playing; marks, markers,
selection and copy are not. The pinned Release timeline control stays visible
when changing workspaces or entering Show Mode.

## Export contract

**Export timeline…** writes an atomic `.otio` file on a worker for the open
sequence. It carries every video track, every audio track when the sequence
has audio clips, source media URLs, trims, gaps, clip names and cue markers.
Times are frame counts at the sequence rate; the exact ratio and whether
timecode is drop-frame are in the timeline's `metadata.virtual`. Clip links
and each track's deck routing travel as `metadata.virtual` too.
Disabled clips are written with `enabled: false`; track mute and lock travel as
`metadata.virtual` on each track, which other applications may ignore. Every
clip must reference a resolved file source. URLs escape spaces, Unicode and
reserved characters. External applications need an OTIO-compatible importer or
adapter; direct native Premiere/Final Cut project import is not claimed.

It does not bake VIRTUAL color, transforms, WGSL packages, bus fades or live
modulation. Audio clips reference source media; export does not embed
audio. Both Session and the command-line exporter probe the files before
writing, checking that every audio clip's file has an audio stream and that
each edit fits
within a known source duration. Single PNG/JPEG images may be held for an edit
of any length from source frame zero; support for that hold depends on the
receiving editor. The checks do not verify audio duration or decode every
frame. A timeline file is not a rendered movie.

**Export movie…** renders the open sequence, or its In/Out range when
marked, to a movie at the composition size with the sequence's audio mix
(48 kHz 16-bit PCM). It runs offline on its own thread and GPU device: the
live show keeps running, and no deck is used. The picture is exactly what
the isolated preview shows, frame for frame. Choose the encoding beside the
button; presets this machine's FFmpeg cannot write are greyed out.

| Preset | Container | Picture | Notes |
|---|---|---|---|
| H.264 | MOV | 4:2:0 8-bit, BT.709 limited range, tagged | libx264 at CRF 18, or VideoToolbox when libx264 is absent |
| ProRes 422 HQ | MOV | 4:2:2 10-bit, BT.709 limited range, tagged | FFmpeg's `prores_ks` |
| Lossless master | MKV | FFV1, RGB, exact | large; identical exports are identical files |

H.264 and ProRes need an even width and height, so an odd composition size
is rounded down by one pixel. Progress and **Cancel export** are in the
toolbar; a cancelled or failed export removes its partial file and leaves
any existing movie of that name untouched. Every clip in the range is
checked before the first frame is written: offline, unreadable, audio-only
or too-short media stops the export with the clip's name. The look is
captured when the export starts; later changes to the mixer do not affect a
running export. The encoders come from the FFmpeg library the app is built
against; their licensing for redistribution has not been reviewed.
Source edits are independent of a particular live mix's output image.

Sequence clips reference pool assets by id; changing the deck clip grid no
longer affects the arrangement. Playback is real-time and decoder
availability-dependent; it is not certified frame-accurate or a master-clock
replacement for SMPTE/MIDI synchronization. Structural timeline edits use project
save/autosave, rather than journal undo/replay.

## Next stages toward a full editor

1. Source audio in the Source monitor and an isolated sequence preview
   (Program is still the live mix); independent live A/B bus monitors; nested bins and a thumbnail grid in
   the project panel; dockable, resizable panels; configurable shortcuts.
2. More than four layers visible at once (Program still shows at most one
   track per deck), a rate-stretch tool, speed ramps and frame blending,
   sequence-level ripple of markers, nested sequences.
3. Audio still to do: sound in the Source monitor, scrub and shuttle
   audio, retimed audio, output device choice and latency compensation,
   per-stream selection, surround, and audio in the `.otio` export's
   companion media.
   Movie export still to do: master effects and modulation in the render,
   more than four layers at once, alpha output, HDR, AAC audio, and a
   render queue.
4. Per-instance effects and keyframes, crossfader/parameter automation tracks,
   transitions, nested sequences and explicit Blender cue tracks.
5. Offline renderer with a fixed frame clock, deterministic decoder readiness,
   temporal-effect warm-up, audio mux, progress/cancel and H.264/ProRes/HAP
   presets. Reuse the exact composition engine rather than approximating WGSL
   output in an external FFmpeg filter chain.
6. Program recording as its own bounded real-time worker. Test recorded and
   offline exports against the live Program at known frames before declaring
   export parity or show-machine certification.

## Validation and command-line export

The export can also be produced without the GUI:

```sh
cargo run -p virtual-io --example export_sequence -- show.virtual show.otio
```

Validation for this pass includes the workspace test suite (including headless
GPU readback), strict Clippy, formatting, sequence-boundary and edit-history
checks, v1–v9 project fixtures (v8 exercises the track-routing and
linked-audio migration; v9 round-trips two sequences, a 29.97 rate, a fifth
track, shared deck routing and an L-cut pair, and a file marked as a newer
version is refused), and parsing an exported three-clip/four-track
arrangement with the official OpenTimelineIO 0.18.1 Python library. The parser
check verifies source trims, gaps, duration and markers.

The OpenTimelineIO parser check predates audio tracks, variable track counts
and fractional rates; the current exporter's output for those is covered by
unit tests of the document it builds, not yet by a third-party parser.

The edit model is covered by unit tests for each operation and its limits,
including exact time at 23.976/29.97/59.94 over six hours, drop-frame
boundaries, mixed-rate frame mapping, deck routing and linked edits.
Timeline mouse interaction is covered by headless tests that drive the real
widget with simulated pointer events for every tool, including moves between
tracks. The pool's probe worker is tested against a generated movie file, and
the pre-pool migration against the v7 fixture. The Source monitor's decoder
thread is tested against a generated file whose colour encodes time: forward
and backward steps, jumps across keyframes, past the end, and recovery after
an unreadable file. Its clock, key routing and monitor focus are unit and
headless-widget tests. Timeline playback decisions are tested and connected
to real decoder workers, but not through the armed Program monitor. The drawn
layout itself has not been inspected on screen, and neither Source playback
smoothness nor armed playback has been measured against real time. Automated checks do
not replace a show-machine rehearsal or certify exact cue timing.
