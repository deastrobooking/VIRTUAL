# Editing and performance workspace research

Research date: 2026-11-10. This is a workflow comparison, not a claim of feature parity.

## References and decisions

| Workflow | Reference behavior | VIRTUAL decision |
|---|---|---|
| Source vs program | Premiere's Source Monitor prepares individual clips; Program Monitor shows the assembled sequence | Separate A/B source preparation from the actual GPU Program monitor; label source posters honestly until independent preview decoders exist |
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
2. Choose an empty sequence's frame rate (24, 25, 30, 50 or 60). The rate is fixed
   after insertion so an edit cannot silently be retimed.
3. Select media in the Project panel and set its source In/Out in the Source
   panel; the marks are saved with the asset. Click a track's **V1–V4** button
   to target it, set the ruler playhead, and insert. The Source image is a
   poster; Program shows the live composition, and the timeline must be armed
   to drive it. Media that is still loading, unreadable or offline cannot be
   inserted, and clips using it are outlined and labelled on the timeline.
   **Relink…** points an asset at another file and every clip follows.
   **Remove** is only offered for media that no clip, undo step or copied
   clip still needs.
4. Edit on the timeline. Track headers stay fixed while the lanes scroll.
   - **Insert (,)** places the selected source at the playhead and pushes later
     clips right, splitting a clip it lands inside. **Overwrite (.)** replaces
     whatever is there. With a sequence In set the source goes there instead;
     with In and Out its length is capped to the range. The playhead moves to
     the end of the new clip.
   - **Selection (V)**: drag a clip to move it in time and onto another track
     (the lane under the pointer; locked tracks are skipped), drag an edge to
     trim. A track is a deck: moving a clip up or down changes which deck, and
     so which layer, level and effects, it plays through. A trim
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
   - Markers are listed under the timeline, where they can be renamed, moved
     and deleted. M adds one, also during playback.
5. Select a timeline clip and enable linked source audio in the inspector to
   include its audio in interchange export. The A1–A4 lanes show these links;
   audio follows video edits, and the source must actually contain audio.
   Session playback is silent; waveforms and audio mixing are not yet available.
   Save with the normal project controls. Version 8 stores the media pool,
   audio links, track lock/mute, disabled clips and In/Out marks; older app
   versions reject it rather than discard them. Versions 1–6 load with an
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

**Export timeline…** writes an atomic `.otio` file on a worker. It carries four
video tracks, optional linked audio tracks, source media URLs, trims, gaps, clip names and cue markers.
Disabled clips are written with `enabled: false`; track mute and lock travel as
`metadata.virtual` on each track, which other applications may ignore. Every
clip must reference a resolved file source. URLs escape spaces, Unicode and
reserved characters. External applications need an OTIO-compatible importer or
adapter; direct native Premiere/Final Cut project import is not claimed.

It does not bake VIRTUAL color, transforms, WGSL packages, bus fades or live
modulation. Linked audio tracks reference source media; export does not embed
or verify audio streams. A timeline file is not a rendered movie.
Source edits are independent of a particular live mix's output image.

Sequence clips reference pool assets by id; changing the deck clip grid no
longer affects the arrangement. Playback is real-time and decoder
availability-dependent; it is not certified frame-accurate or a master-clock
replacement for SMPTE/MIDI synchronization. Structural timeline edits use project
save/autosave, rather than journal undo/replay.

## Next stages toward a full editor

1. Isolated source audition (the Source monitor is still a poster) and
   independent live A/B bus monitors; bins, search and thumbnails in the
   project panel; drag from the panel to the timeline; dockable panels.
2. More than four video tracks (a track is still a deck), marquee selection,
   track-select tool, rate
   stretch and per-clip speed, overwrite-on-drop, marker colours and ranges,
   sequence-level ripple of markers; fractional frame rates and drop-frame TC.
3. Audio tracks, waveform proxies, sound output and audio/video linked edits.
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
checks, v1–v7 project fixtures, and parsing an exported three-clip/four-track
arrangement with the official OpenTimelineIO 0.18.1 Python library. The parser
check verifies source trims, gaps, duration and markers.

The edit model is covered by unit tests for each operation and its limits.
Timeline mouse interaction is covered by headless tests that drive the real
widget with simulated pointer events for every tool, including moves between
tracks. The pool's probe worker is tested against a generated movie file, and
the pre-pool migration against the v7 fixture. The drawn layout itself
has not been inspected on screen, and armed playback of pool media against
real decoders (launch, cut-through and shuttle) is untested. Automated checks do
not replace a show-machine rehearsal or certify exact cue timing.
