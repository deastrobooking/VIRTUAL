//! Offline sequence rendering: the picture a sequence makes at a frame,
//! composited by the same four-deck compositor the live mix uses but on its
//! own GPU device, with its own decoders. It never launches, seeks or reads a
//! live deck, so it can run while a show is on screen.
//!
//! Determinism. A frame depends only on the scene (sequence, media, look) and
//! the frame number: sources are read by exact timestamp, effect time is the
//! frame's own time, and nothing is carried from one render to the next
//! except decoder position. The look is a snapshot taken when the job starts.
//! Live modulation (LFOs, audio-reactive values), master effects, output
//! mapping, blackout and freeze are not part of it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use virtual_core::sequence::{ShowSequence, track_label};
use virtual_core::sequence_audio::{MIX_CHANNELS, SequenceMixer, frame_to_sample, limit};
use virtual_media::{
    FileAudioSources, MovieMetadata, MoviePreset, MovieWriter, SourceFrameReader, VideoFramePayload,
};
use virtual_render::{DeckPackageSlot, FourDeckCompositor, MixerParams};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
/// Sample rate of exported movie audio.
pub(crate) const EXPORT_AUDIO_RATE: u32 = 48_000;
/// Longest edge of the isolated preview.
const PREVIEW_EDGE: u32 = 640;

/// How the mix looks: the mixer and deck-effect settings a render applies.
#[derive(Clone)]
pub(crate) struct RenderLook {
    /// Levels, buses, crossfade, order, transforms, blend modes and deck
    /// effects. `bypassed`, `time_seconds`, `output_aspect` and `blackout`
    /// are set per frame by the renderer.
    pub params: MixerParams,
    pub packages: [DeckPackageSlot; 4],
    /// Deck effect package manifests the compositor may need.
    pub manifests: Vec<PathBuf>,
}

impl Default for RenderLook {
    fn default() -> Self {
        Self {
            params: MixerParams::default(),
            packages: std::array::from_fn(|_| DeckPackageSlot::default()),
            manifests: Vec::new(),
        }
    }
}

/// Everything a render needs, detached from the app's live state.
#[derive(Clone, Default)]
pub(crate) struct RenderScene {
    pub sequence: ShowSequence,
    /// Pool asset id to its file and probe.
    pub media: HashMap<u64, (PathBuf, Option<MovieMetadata>)>,
    pub look: RenderLook,
}

impl RenderScene {
    /// The clip a deck shows at a frame and the source time to show, or why
    /// that clip cannot be rendered.
    fn source(
        &self,
        deck: u8,
        frame: u64,
    ) -> Result<Option<(u64, &PathBuf, &MovieMetadata, virtual_core::MediaTime)>, String> {
        let Some(clip) = self.sequence.playable_on_deck(deck, frame) else {
            return Ok(None);
        };
        let fail = |reason: &str| format!("{} · {}: {reason}", track_label(clip.track), clip.name);
        let (path, movie) = self
            .media
            .get(&clip.asset)
            .ok_or_else(|| fail("media is missing from the pool"))?;
        if path.as_os_str().is_empty() {
            return Err(fail("media is offline; relink it"));
        }
        let movie = movie
            .as_ref()
            .ok_or_else(|| fail("media is not readable yet"))?;
        if virtual_media::is_audio_only(movie) {
            return Err(fail("media has no picture"));
        }
        let rate = self.sequence.rate();
        // A still is one picture however the clip was cut.
        let source = if virtual_media::is_single_image(movie) {
            0
        } else {
            let source = clip.source_at(frame - clip.start);
            if movie
                .duration
                .is_some_and(|length| rate.seconds(source) > length.as_seconds() + 1e-6)
            {
                return Err(fail("the source is shorter than the clip"));
            }
            source
        };
        let time = rate
            .time(source)
            .map_err(|error| fail(&error.to_string()))?;
        Ok(Some((clip.asset, path, movie, time)))
    }

    /// The first clip in a frame range that cannot be rendered, if any.
    pub fn check(&self, from: u64, to: u64) -> Result<(), String> {
        for clip in &self.sequence.clips {
            let Some(deck) = self.sequence.track(clip.track).and_then(|track| track.deck) else {
                continue;
            };
            if virtual_core::sequence::is_audio(clip.track)
                || clip.end() <= from
                || clip.start >= to
            {
                continue;
            }
            // The clip's first and last frames in range, where it is on top.
            for frame in [clip.start.max(from), clip.end().min(to) - 1] {
                if self
                    .sequence
                    .playable_on_deck(deck, frame)
                    .is_some_and(|shown| shown.id == clip.id)
                {
                    self.source(deck, frame)?;
                }
            }
        }
        Ok(())
    }
}

/// A compositor on a private GPU device with a readback target.
pub(crate) struct SequenceRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    compositor: FourDeckCompositor,
    target: wgpu::Texture,
    readback: wgpu::Buffer,
    extent: [u32; 2],
    padded_row: u32,
    readers: [SourceFrameReader; 4],
    /// What each deck's texture holds: asset and frame timestamp.
    shown: [Option<(u64, virtual_core::MediaTime)>; 4],
    pixels: Vec<u8>,
}

impl SequenceRenderer {
    pub fn new(extent: [u32; 2], manifests: &[PathBuf]) -> Result<Self, String> {
        let [width, height] = extent;
        if width == 0 || height == 0 {
            return Err("The render size is empty".into());
        }
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .map_err(|error| format!("No GPU for rendering: {error}"))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .map_err(|error| format!("Could not open the GPU for rendering: {error}"))?;
        let mut compositor = FourDeckCompositor::new(&device, &queue, FORMAT);
        compositor.set_output_extent(&device, extent);
        compositor.watch_deck_effect_manifests(manifests.to_vec());
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sequence-render-target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        // Rows in a GPU readback are padded to 256 bytes.
        let padded_row = (width * 4).div_ceil(256) * 256;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sequence-render-readback"),
            size: u64::from(padded_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Ok(Self {
            device,
            queue,
            compositor,
            target,
            readback,
            extent,
            padded_row,
            readers: Default::default(),
            shown: [None; 4],
            pixels: vec![0; (width * height * 4) as usize],
        })
    }

    pub fn extent(&self) -> [u32; 2] {
        self.extent
    }

    /// Wait for the deck effect packages a look uses to finish compiling.
    fn packages_ready(&mut self, look: &RenderLook) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        for slot in &look.packages {
            if slot.package_id.is_empty() || slot.bypassed {
                continue;
            }
            while !self.compositor.deck_effect_loaded(&slot.package_id) {
                if Instant::now() > deadline {
                    return Err(format!(
                        "Deck effect \"{}\" did not load: {}",
                        slot.package_id,
                        self.compositor.deck_effect_reload_status()
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
                self.compositor.poll_deck_effect_reload();
            }
        }
        Ok(())
    }

    /// Render one sequence frame. Returns tightly packed, top-to-bottom,
    /// sRGB-encoded RGBA. A clip that cannot be shown is an error naming it,
    /// never a silent black frame.
    pub fn render(&mut self, scene: &RenderScene, frame: u64) -> Result<&[u8], String> {
        self.packages_ready(&scene.look)?;
        let [width, height] = self.extent;
        let mut params = scene.look.params;
        params.time_seconds = scene.sequence.rate().seconds(frame) as f32;
        params.output_aspect = width as f32 / height as f32;
        params.blackout = false;
        for deck in 0..4 {
            match scene.source(deck as u8, frame)? {
                None => params.bypassed[deck] = true,
                Some((asset, path, movie, time)) => {
                    let seek = movie.keyframes.nearest_preceding(time).unwrap_or(time);
                    let decoded = self.readers[deck]
                        .frame_at(path, time, seek)
                        .map_err(|error| format!("{}: {error}", path.display()))?;
                    if self.shown[deck] != Some((asset, decoded.pts)) {
                        self.compositor
                            .upload(
                                &self.device,
                                &self.queue,
                                deck,
                                &VideoFramePayload::Rgba8(decoded.pixels.clone()),
                            )
                            .map_err(|error| format!("{}: {error}", path.display()))?;
                        self.shown[deck] = Some((asset, decoded.pts));
                    }
                    params.bypassed[deck] = false;
                }
            }
        }
        let view = self.target.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.compositor.draw_with_deck_packages(
            &self.device,
            &self.queue,
            &mut encoder,
            &view,
            params,
            &scene.look.packages,
        );
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([encoder.finish()]);
        let mapped = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&mapped);
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                flag.store(result.is_ok(), Ordering::SeqCst);
            });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .map_err(|error| format!("GPU readback failed: {error}"))?;
        if !mapped.load(Ordering::SeqCst) {
            return Err("GPU readback failed".into());
        }
        {
            let data = self.readback.slice(..).get_mapped_range();
            let row = (width * 4) as usize;
            for (line, out) in self.pixels.chunks_exact_mut(row).enumerate() {
                let start = line * self.padded_row as usize;
                out.copy_from_slice(&data[start..start + row]);
            }
        }
        self.readback.unmap();
        Ok(&self.pixels)
    }
}

/// What to export.
pub(crate) struct MovieRequest {
    pub scene: RenderScene,
    pub path: PathBuf,
    pub preset: MoviePreset,
    pub extent: [u32; 2],
    /// Sequence frames to render: `from..to`.
    pub range: (u64, u64),
}

/// A movie export running on its own thread.
pub(crate) struct MovieJob {
    pub total: u64,
    progress: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<String, String>>,
}

impl MovieJob {
    pub fn start(request: MovieRequest) -> Self {
        let progress = Arc::new(AtomicU64::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, result) = mpsc::sync_channel(1);
        let total = request.range.1.saturating_sub(request.range.0);
        let (done, stop) = (Arc::clone(&progress), Arc::clone(&cancel));
        std::thread::Builder::new()
            .name("virtual-movie-export".to_owned())
            .spawn(move || {
                let _ = sender.send(export_movie(&request, &done, &stop));
            })
            .expect("spawn movie export");
        Self {
            total,
            progress,
            cancel,
            result,
        }
    }

    /// Frames written so far.
    pub fn done(&self) -> u64 {
        self.progress.load(Ordering::Relaxed)
    }

    /// Stop after the frame in progress; the partial file is removed.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// The outcome, once the job has ended.
    pub fn poll(&self) -> Option<Result<String, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("The export stopped unexpectedly".into())),
        }
    }
}

/// Render and encode a frame range with its audio. One frame at a time: at
/// most one decoded frame per deck and one rendered frame are in memory.
pub(crate) fn export_movie(
    request: &MovieRequest,
    progress: &AtomicU64,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let (from, to) = request.range;
    let scene = &request.scene;
    scene.sequence.validate().map_err(str::to_owned)?;
    if from >= to {
        return Err("There is nothing to export in this range".into());
    }
    // Every clip must be renderable before a single frame is written.
    scene.check(from, to)?;
    let rate = scene.sequence.rate();
    let mut mixer = SequenceMixer::new(
        &scene.sequence,
        EXPORT_AUDIO_RATE,
        frame_to_sample(rate, from, EXPORT_AUDIO_RATE),
    );
    let audible = mixer.upcoming(i64::MAX / 4).next().is_some();
    let mut files = FileAudioSources::new(
        EXPORT_AUDIO_RATE,
        scene
            .media
            .iter()
            .map(|(id, (path, _))| (*id, path.clone())),
    );
    let mut renderer = SequenceRenderer::new(request.extent, &scene.look.manifests)?;
    let mut writer = MovieWriter::create(
        &request.path,
        request.preset,
        request.extent,
        rate,
        audible.then_some(EXPORT_AUDIO_RATE),
    )?;
    let mut block = Vec::new();
    let mut clipped = false;
    for frame in from..to {
        if cancel.load(Ordering::SeqCst) {
            // Dropping the writer removes the partial file.
            return Err("Export cancelled".into());
        }
        writer.write_video(renderer.render(scene, frame)?)?;
        if audible {
            // Exactly this frame's samples, so sound and picture end together.
            let samples = frame_to_sample(rate, frame + 1, EXPORT_AUDIO_RATE) - mixer.position;
            block.clear();
            block.resize(samples.max(0) as usize * MIX_CHANNELS, 0.0);
            let keep: Vec<u64> = mixer
                .upcoming(i64::from(EXPORT_AUDIO_RATE) * 2)
                .map(|voice| voice.clip)
                .collect();
            files.retain(&keep);
            mixer.render(&mut block, &mut files);
            clipped |= limit(&mut block).clipped;
            if let Some(error) = files.last_error.take() {
                return Err(format!("An audio source could not be read: {error}"));
            }
            writer.write_audio(&block)?;
        }
        progress.store(frame - from + 1, Ordering::Relaxed);
    }
    writer.finish()?;
    Ok(format!(
        "Movie exported: {} · {} frame(s) · {}{}",
        request.path.display(),
        to - from,
        if audible { "with audio" } else { "no audio" },
        if clipped {
            " · the audio clipped; lower a gain and export again"
        } else {
            ""
        }
    ))
}

/// The newest frame the Program monitor wants previewed.
pub(crate) struct PreviewRequest {
    pub scene: Arc<RenderScene>,
    pub frame: u64,
    /// Aspect of the composition, as width and height.
    pub aspect: [u32; 2],
    pub token: u64,
}

pub(crate) struct PreviewFrame {
    pub token: u64,
    pub extent: [u32; 2],
    pub result: Result<Vec<u8>, String>,
}

#[derive(Default)]
struct PreviewSlot {
    request: Option<PreviewRequest>,
    closed: bool,
}

/// One thread that renders the newest requested frame at preview size.
pub(crate) struct PreviewWorker {
    slot: Arc<(Mutex<PreviewSlot>, Condvar)>,
    results: Receiver<PreviewFrame>,
}

/// Preview size for a composition aspect: at most `PREVIEW_EDGE` on a side.
pub(crate) fn preview_extent([width, height]: [u32; 2]) -> [u32; 2] {
    let scale = f64::from(PREVIEW_EDGE) / f64::from(width.max(height).max(1));
    let fit = |edge: u32| ((f64::from(edge) * scale.min(1.0)).round() as u32).max(2);
    [fit(width), fit(height)]
}

impl PreviewWorker {
    pub fn new() -> Self {
        let slot = Arc::new((Mutex::new(PreviewSlot::default()), Condvar::new()));
        let (outgoing, results) = mpsc::sync_channel(2);
        let shared = Arc::clone(&slot);
        std::thread::Builder::new()
            .name("virtual-sequence-preview".to_owned())
            .spawn(move || {
                let mut renderer: Option<(SequenceRenderer, Vec<PathBuf>)> = None;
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
                    let extent = preview_extent(request.aspect);
                    let manifests = &request.scene.look.manifests;
                    // A new size or set of effect packages needs a new compositor.
                    if renderer.as_ref().is_none_or(|(renderer, known)| {
                        renderer.extent() != extent || known != manifests
                    }) {
                        renderer = None;
                    }
                    let result = match &mut renderer {
                        Some((renderer, _)) => Ok(renderer),
                        None => SequenceRenderer::new(extent, manifests)
                            .map(|created| &mut renderer.insert((created, manifests.clone())).0),
                    }
                    .and_then(|renderer| {
                        renderer
                            .render(&request.scene, request.frame)
                            .map(<[u8]>::to_vec)
                    });
                    let frame = PreviewFrame {
                        token: request.token,
                        extent,
                        result,
                    };
                    if outgoing.send(frame).is_err() {
                        return;
                    }
                }
            })
            .expect("spawn sequence preview worker");
        Self { slot, results }
    }

    /// Replace any request the worker has not started yet.
    pub fn submit(&self, request: PreviewRequest) {
        let (lock, wake) = &*self.slot;
        lock.lock().unwrap_or_else(PoisonError::into_inner).request = Some(request);
        wake.notify_one();
    }

    pub fn try_recv(&self) -> Result<PreviewFrame, TryRecvError> {
        self.results.try_recv()
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        let (lock, wake) = &*self.slot;
        lock.lock().unwrap_or_else(PoisonError::into_inner).closed = true;
        wake.notify_one();
    }
}

/// The isolated preview as the Program monitor shows it.
#[derive(Default)]
pub(crate) struct SequencePreview {
    pub texture: Option<egui::TextureHandle>,
    pub error: Option<String>,
    /// The frame, edit and media state last asked for.
    requested: Option<(u64, u64)>,
    /// The sequence as last sent, to notice edits.
    sent: ShowSequence,
    edits: u64,
    next_token: u64,
}

impl crate::State {
    /// The mix as it is set right now, for an offline render. Modulation is
    /// left out: an LFO or audio-reactive value has no meaning off the clock.
    fn render_look(&self) -> RenderLook {
        use virtual_media::{CrossfadeBus, DeckId};
        RenderLook {
            params: MixerParams {
                levels: std::array::from_fn(|index| self.mixer.deck(DeckId::ALL[index]).level),
                solo: self.ui.solo,
                bypassed: [false; 4],
                buses: std::array::from_fn(|index| match self.mixer.deck(DeckId::ALL[index]).bus {
                    CrossfadeBus::Left => virtual_render::MixerBus::A,
                    CrossfadeBus::Right => virtual_render::MixerBus::B,
                }),
                crossfade_gains: crate::crossfade_gains(self.ui.crossfader, self.ui.equal_power),
                layer_order: self.ui.layer_order,
                pinned_deck: self.ui.pinned_deck.map(|deck| deck.index() as u8),
                transforms: self.ui.transforms,
                blend_modes: self.ui.blend_modes,
                output_aspect: 1.0,
                effects: self.ui.effects,
                master_opacity: self.ui.master_opacity,
                time_seconds: 0.0,
                blackout: false,
            },
            packages: self.ui.deck_packages.clone(),
            manifests: self
                .ui
                .deck_effect_packages
                .iter()
                .map(|effect| effect.manifest_path.clone())
                .collect(),
        }
    }

    pub(crate) fn render_scene(&self) -> RenderScene {
        RenderScene {
            sequence: self.ui.sequence.clone(),
            media: self
                .ui
                .media_pool
                .assets()
                .iter()
                .map(|asset| (asset.id, (asset.path.clone(), asset.movie.clone())))
                .collect(),
            look: self.render_look(),
        }
    }

    /// Keep the Program monitor's isolated preview on the playhead frame
    /// while the timeline is not driving the live decks.
    pub(crate) fn poll_sequence_preview(&mut self) {
        use std::hash::{Hash, Hasher};
        let wanted = self.ui.session_active() && !self.ui.session_editor.armed;
        if !wanted {
            self.ui.sequence_preview.requested = None;
        } else {
            if self.ui.sequence_preview.sent != self.ui.sequence {
                self.ui.sequence_preview.sent = self.ui.sequence.clone();
                self.ui.sequence_preview.edits += 1;
            }
            // Media arriving, relinking or failing changes the picture too.
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            self.ui.sequence_preview.edits.hash(&mut hasher);
            for asset in self.ui.media_pool.assets() {
                (asset.id, &asset.path, asset.movie.is_some()).hash(&mut hasher);
            }
            let key = (self.ui.session_editor.frame, hasher.finish());
            if self.ui.sequence_preview.requested != Some(key) {
                self.ui.sequence_preview.requested = Some(key);
                self.ui.sequence_preview.next_token += 1;
                self.preview_worker.submit(PreviewRequest {
                    scene: Arc::new(self.render_scene()),
                    frame: key.0,
                    aspect: self.ui.composition_extent,
                    token: self.ui.sequence_preview.next_token,
                });
            }
        }
        loop {
            let frame = match self.preview_worker.try_recv() {
                Ok(frame) => frame,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.preview_worker = PreviewWorker::new();
                    self.ui.sequence_preview.error = Some("Sequence preview stopped".into());
                    self.ui.sequence_preview.requested = None;
                    break;
                }
            };
            // Only the newest request's answer is worth showing.
            if frame.token != self.ui.sequence_preview.next_token {
                continue;
            }
            match frame.result {
                Ok(pixels) => {
                    self.ui.sequence_preview.error = None;
                    self.ui.sequence_preview.texture =
                        Some(self.egui_state.egui_ctx().load_texture(
                            "sequence-preview",
                            egui::ColorImage::from_rgba_unmultiplied(
                                [frame.extent[0] as usize, frame.extent[1] as usize],
                                &pixels,
                            ),
                            egui::TextureOptions::LINEAR,
                        ));
                }
                Err(error) => self.ui.sequence_preview.error = Some(error),
            }
            self.window.request_redraw();
        }
    }

    /// Ask where to save, then render the open sequence to a movie.
    pub(crate) fn export_movie_dialog(&mut self) {
        let status = &mut self.ui.session_editor.status;
        if self.movie_job.is_some() {
            *status = "A movie export is already running".into();
            return;
        }
        let preset = self.ui.movie_preset;
        if let Err(reason) = preset.available() {
            *status = reason;
            return;
        }
        let sequence = &self.ui.sequence;
        let range = sequence.marked_range().unwrap_or((0, sequence.duration()));
        if range.0 >= range.1 {
            *status = "The sequence is empty".into();
            return;
        }
        // Delivery codecs need even dimensions.
        let extent = self.ui.composition_extent.map(|edge| (edge & !1).max(2));
        let scene = self.render_scene();
        if let Err(error) = scene.check(range.0, range.1) {
            self.ui.session_editor.status = error;
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(format!("show.{}", preset.extension()))
            .add_filter(preset.label(), &[preset.extension()])
            .save_file()
        else {
            return;
        };
        self.ui.movie_progress = Some((0, range.1 - range.0));
        self.ui.session_editor.status = format!(
            "Exporting {} × {} {}…",
            extent[0],
            extent[1],
            preset.label()
        );
        self.movie_job = Some(MovieJob::start(MovieRequest {
            scene,
            path,
            preset,
            extent,
            range,
        }));
    }

    pub(crate) fn cancel_movie_export(&mut self) {
        if let Some(job) = &self.movie_job {
            job.cancel();
        }
    }

    pub(crate) fn poll_movie_export(&mut self) {
        let Some(job) = &self.movie_job else {
            return;
        };
        self.ui.movie_progress = Some((job.done(), job.total));
        if let Some(result) = job.poll() {
            self.ui.session_editor.status =
                result.unwrap_or_else(|error| format!("Movie export failed: {error}"));
            self.ui.movie_progress = None;
            self.movie_job = None;
        }
        self.window.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use virtual_core::MediaTime;
    use virtual_core::sequence::{AUDIO_TRACK_BASE, SequenceClip};

    const EXTENT: [u32; 2] = [64, 48];

    /// The colour of a source frame: red and green say which frame, blue
    /// says which file.
    fn colour(index: u64, tag: u8) -> [u8; 4] {
        [(index * 8) as u8, 255 - (index * 8) as u8, tag, 255]
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("virtual-render-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A lossless 30 fps movie of `frames` flat frames, each its own colour.
    fn movie(dir: &std::path::Path, name: &str, tag: u8, frames: u64) -> (PathBuf, MovieMetadata) {
        let path = dir.join(name);
        let rate = ShowSequence::default().rate();
        let mut writer =
            MovieWriter::create(&path, MoviePreset::Lossless, EXTENT, rate, None).unwrap();
        for index in 0..frames {
            writer
                .write_video(&colour(index, tag).repeat((EXTENT[0] * EXTENT[1]) as usize))
                .unwrap();
        }
        writer.finish().unwrap();
        let probed = virtual_media::probe_movie(&path).unwrap();
        (path, probed)
    }

    fn clip(
        id: u64,
        track: u8,
        asset: u64,
        start: u64,
        duration: u64,
        source_in: u64,
    ) -> SequenceClip {
        SequenceClip {
            id,
            track,
            asset,
            legacy_slot: None,
            name: format!("clip {id}"),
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

    /// Two files, one track of cuts (plain, another file, reversed, double
    /// speed), a gap, and a second track over the start.
    fn scene(dir: &std::path::Path) -> RenderScene {
        let (a, a_probe) = movie(dir, "a.mkv", 64, 30);
        let (b, b_probe) = movie(dir, "b.mkv", 160, 30);
        let mut reversed = clip(3, 0, 1, 20, 10, 0);
        reversed.speed = -100;
        let mut fast = clip(4, 0, 1, 30, 5, 10);
        fast.speed = 200;
        let mut look = RenderLook::default();
        look.params.levels = [1.0; 4];
        RenderScene {
            sequence: ShowSequence {
                clips: vec![
                    clip(1, 0, 1, 0, 10, 5),
                    clip(2, 0, 2, 10, 10, 0),
                    reversed,
                    fast,
                    clip(5, 0, 2, 40, 5, 20),
                    clip(6, 1, 2, 0, 3, 25),
                ],
                ..Default::default()
            },
            media: [(1, (a, Some(a_probe))), (2, (b, Some(b_probe)))].into(),
            look,
        }
    }

    /// What the centre of each frame of `scene` should be: source frame and file tag.
    fn expected(frame: u64) -> Option<(u64, u8)> {
        match frame {
            // V2 (deck B) sits over V1 for the first three frames.
            0..=2 => Some((25 + frame, 160)),
            3..=9 => Some((5 + frame, 64)),
            10..=19 => Some((frame - 10, 160)),
            // Reversed: source frames 9 down to 0.
            20..=29 => Some((29 - frame, 64)),
            // Double speed from source frame 10.
            30..=34 => Some((10 + (frame - 30) * 2, 64)),
            35..=39 => None,
            40..=44 => Some((frame - 20, 160)),
            _ => None,
        }
    }

    fn near(pixel: &[u8], want: [u8; 4], what: &str) {
        for channel in 0..3 {
            assert!(
                (i32::from(pixel[channel]) - i32::from(want[channel])).abs() <= 2,
                "{what}: {:?} is not {want:?}",
                &pixel[..4]
            );
        }
    }

    fn renderer() -> Option<SequenceRenderer> {
        match SequenceRenderer::new(EXTENT, &[]) {
            Ok(renderer) => Some(renderer),
            Err(error) => {
                eprintln!("no GPU adapter; skipping ({error})");
                None
            }
        }
    }

    #[test]
    fn every_frame_shows_the_exact_source_frame_the_edit_calls_for() {
        let Some(mut renderer) = renderer() else {
            return;
        };
        let dir = scratch("frames");
        let scene = scene(&dir);
        scene.check(0, 45).unwrap();
        let centre = ((24 * 64 + 32) * 4) as usize;
        // In order, as an export reads them.
        for frame in 0..46 {
            let pixels = renderer.render(&scene, frame).unwrap();
            assert_eq!(pixels.len(), 64 * 48 * 4);
            match expected(frame) {
                Some((source, tag)) => {
                    near(
                        &pixels[centre..],
                        colour(source, tag),
                        &format!("frame {frame}"),
                    );
                    near(
                        pixels,
                        colour(source, tag),
                        &format!("frame {frame} corner"),
                    );
                }
                None => near(
                    &pixels[centre..],
                    [0, 0, 0, 255],
                    &format!("gap frame {frame}"),
                ),
            }
        }
        // Out of order, as a preview scrubs: the answer does not depend on
        // what was rendered before.
        for frame in [33, 4, 27, 12, 0, 44, 21, 31, 9, 10] {
            let (source, tag) = expected(frame).unwrap();
            let pixels = renderer.render(&scene, frame).unwrap();
            near(
                &pixels[centre..],
                colour(source, tag),
                &format!("scrub to {frame}"),
            );
        }
        // A muted upper track and a lower level change the picture as live.
        let mut changed = scene.clone();
        changed.sequence.tracks[1].muted = true;
        near(
            &renderer.render(&changed, 1).unwrap()[centre..],
            colour(6, 64),
            "muted V2 shows V1",
        );
        changed.look.params.levels[0] = 0.5;
        let dim = renderer.render(&changed, 5).unwrap()[centre + 1];
        assert!(dim < 180 && dim > 60, "half level gave green {dim}");
        // Media that cannot be shown is an error naming the clip, in the
        // preflight and in the render, not a black frame.
        let mut broken = scene.clone();
        broken.media.get_mut(&2).unwrap().0 = PathBuf::new();
        assert!(broken.check(0, 45).unwrap_err().contains("clip 2"));
        assert!(
            broken.check(3, 9).is_ok(),
            "only clips in range are checked"
        );
        assert!(
            renderer
                .render(&broken, 12)
                .unwrap_err()
                .contains("offline")
        );
        broken.media.remove(&2);
        assert!(
            renderer
                .render(&broken, 12)
                .unwrap_err()
                .contains("missing")
        );
        // A clip that runs past its source is refused, not held on the last frame.
        let mut long = scene.clone();
        long.sequence.clips[1].source_in = 25;
        assert!(long.check(0, 45).unwrap_err().contains("shorter"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn exported_movie_matches_the_preview_frame_for_frame_and_sample_for_sample() {
        let Some(mut renderer) = renderer() else {
            return;
        };
        let dir = scratch("export");
        let mut scene = scene(&dir);
        // Sound: a ramp that says its own time, cut at frame 10 like the picture.
        let wav = dir.join("ramp.wav");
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
            .arg("aevalsrc=exprs=mod(t\\,1)|0.25:sample_rate=48000:duration=3")
            .args(["-c:a", "pcm_f32le"])
            .arg(&wav)
            .status()
            .expect("FFmpeg CLI is a build prerequisite");
        assert!(status.success());
        scene.media.insert(3, (wav, None));
        scene
            .sequence
            .clips
            .push(clip(7, AUDIO_TRACK_BASE, 3, 0, 10, 15));
        scene
            .sequence
            .clips
            .push(clip(8, AUDIO_TRACK_BASE, 3, 10, 35, 3));
        let export = |path: &std::path::Path, range, cancel: bool| {
            let progress = AtomicU64::new(0);
            let result = export_movie(
                &MovieRequest {
                    scene: scene.clone(),
                    path: path.to_path_buf(),
                    preset: MoviePreset::Lossless,
                    extent: EXTENT,
                    range,
                },
                &progress,
                &AtomicBool::new(cancel),
            );
            (result, progress.load(Ordering::Relaxed))
        };
        let out = dir.join("show.mkv");
        let (result, done) = export(&out, (0, 45), false);
        assert!(result.unwrap().contains("45 frame(s) · with audio"));
        assert_eq!(done, 45);
        // Duration: 45 frames of picture and exactly as much sound.
        let probed = virtual_media::probe_movie(&out).unwrap();
        assert!((probed.duration.unwrap().as_seconds() - 1.5).abs() < 0.002);
        assert_eq!(probed.visible_extent, EXTENT);
        // Every exported frame is the frame the isolated preview renders.
        let mut reader = SourceFrameReader::default();
        for frame in 0..45_u64 {
            let preview = renderer.render(&scene, frame).unwrap().to_vec();
            let time = MediaTime::new(frame as i64, 30).unwrap();
            let decoded = reader.frame_at(&out, time, time).unwrap();
            for (index, (exported, previewed)) in decoded
                .pixels
                .data
                .chunks_exact(4)
                .zip(preview.chunks_exact(4))
                .enumerate()
            {
                assert_eq!(
                    exported[..3],
                    previewed[..3],
                    "frame {frame} pixel {index} differs from the preview"
                );
            }
        }
        // Sound: the cut at frame 10 lands on its exact sample.
        let mut audio = virtual_media::AudioFileDecoder::open(&out, 48_000).unwrap();
        let mut block = vec![0.0; 72_000 * 2];
        audio.read(0, &mut block).unwrap();
        let ramp = |source: i64| source.rem_euclid(48_000) as f32 / 48_000.0;
        for (sample, source) in [
            (0_i64, 24_000_i64),
            (15_999, 39_999),
            (16_000, 4_800),
            (16_001, 4_801),
            (71_999, 60_799),
        ] {
            let got = block[sample as usize * 2];
            assert!(
                (got - ramp(source)).abs() < 2.0 / 32_767.0,
                "audio sample {sample} is {got}, not source sample {source}"
            );
        }
        // The same export again is the same file, byte for byte.
        let again = dir.join("again.mkv");
        export(&again, (0, 45), false).0.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&again).unwrap());
        // A sub-range starts on its own first frame and first sample.
        let part = dir.join("part.mkv");
        let (result, done) = export(&part, (10, 22), false);
        result.unwrap();
        assert_eq!(done, 12);
        let first = reader
            .frame_at(&part, MediaTime::ZERO, MediaTime::ZERO)
            .unwrap()
            .pixels
            .data[..3]
            .to_vec();
        assert_eq!(first, renderer.render(&scene, 10).unwrap()[..3]);
        let mut audio = virtual_media::AudioFileDecoder::open(&part, 48_000).unwrap();
        audio.read(0, &mut block[..64]).unwrap();
        assert!((block[0] - ramp(4_800)).abs() < 2.0 / 32_767.0);
        // Cancelled before the first frame: an error, and no file at all.
        let cancelled = dir.join("cancelled.mkv");
        let (result, done) = export(&cancelled, (0, 45), true);
        assert!(result.unwrap_err().contains("cancelled"));
        assert_eq!(done, 0);
        // An empty range and a folder that does not exist fail cleanly too.
        assert!(export(&cancelled, (9, 9), false).0.is_err());
        assert!(
            export(&dir.join("nowhere").join("x.mkv"), (0, 5), false)
                .0
                .is_err()
        );
        // Missing media stops the export before anything is written.
        scene.media.get_mut(&1).unwrap().0 = dir.join("gone.mkv");
        let (result, _) = {
            let progress = AtomicU64::new(0);
            (
                export_movie(
                    &MovieRequest {
                        scene: scene.clone(),
                        path: cancelled.clone(),
                        preset: MoviePreset::Lossless,
                        extent: EXTENT,
                        range: (0, 45),
                    },
                    &progress,
                    &AtomicBool::new(false),
                ),
                0,
            )
        };
        assert!(result.is_err());
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("cancelled") || name.contains("partial"))
            .collect();
        assert!(left.is_empty(), "left behind: {left:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn job_reports_progress_and_can_be_cancelled_and_preview_serves_the_newest_frame() {
        if renderer().is_none() {
            return;
        }
        let dir = scratch("job");
        let scene = scene(&dir);
        let out = dir.join("job.mkv");
        let job = MovieJob::start(MovieRequest {
            scene: scene.clone(),
            path: out.clone(),
            preset: MoviePreset::Lossless,
            extent: EXTENT,
            range: (0, 45),
        });
        assert_eq!(job.total, 45);
        let deadline = Instant::now() + Duration::from_secs(60);
        let result = loop {
            assert!(Instant::now() < deadline, "export job timed out");
            if let Some(result) = job.poll() {
                break result;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        result.unwrap();
        assert_eq!(job.done(), 45);
        assert!(out.is_file());
        // A cancelled job ends with an error and leaves the old file alone.
        let before = std::fs::read(&out).unwrap();
        let job = MovieJob::start(MovieRequest {
            scene: scene.clone(),
            path: out.clone(),
            preset: MoviePreset::Lossless,
            extent: EXTENT,
            range: (0, 45),
        });
        job.cancel();
        let result = loop {
            assert!(Instant::now() < deadline, "cancelled job timed out");
            if let Some(result) = job.poll() {
                break result;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        // It may have finished first; either way the file is whole.
        if result.is_err() {
            assert!(job.done() < 45);
        }
        assert_eq!(std::fs::read(&out).unwrap().len(), before.len());
        // The preview worker renders at preview size and answers with the token.
        assert_eq!(preview_extent([1920, 1080]), [640, 360]);
        assert_eq!(preview_extent([1080, 1920]), [360, 640]);
        assert_eq!(preview_extent([64, 48]), [64, 48]);
        let worker = PreviewWorker::new();
        let scene = Arc::new(scene);
        let request = |frame, token| {
            worker.submit(PreviewRequest {
                scene: Arc::clone(&scene),
                frame,
                aspect: EXTENT,
                token,
            });
            loop {
                assert!(Instant::now() < deadline, "preview timed out");
                match worker.try_recv() {
                    Ok(frame) if frame.token == token => break frame,
                    Ok(_) => {}
                    Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(2)),
                    Err(TryRecvError::Disconnected) => panic!("preview worker stopped"),
                }
            }
        };
        let centre = ((24 * 64 + 32) * 4) as usize;
        for (token, frame) in [(1, 12_u64), (2, 31), (3, 5)] {
            let preview = request(frame, token);
            assert_eq!(preview.extent, EXTENT);
            let (source, tag) = expected(frame).unwrap();
            near(
                &preview.result.unwrap()[centre..],
                colour(source, tag),
                "preview",
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
