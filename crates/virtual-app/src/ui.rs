//! egui overlay.
//!
//! The UI never touches the GPU or mutates render state directly. It edits
//! plain values that get read into a per-frame snapshot, which is the same
//! path the parameter/modulation system takes later.

mod audio;
pub(crate) mod buttons;
mod clips;
mod deck;
mod diagnostics;
pub(crate) mod drop_targets;
mod generator;
mod master_fx;
mod midi;
mod midi_manager;
mod monitors;
pub(crate) mod session;
mod setup;
pub mod theme;
mod toolbar;
mod video_input;

use clips::{ClipGridContext, draw_clip_grid};
use deck::{DeckControls, draw_deck};
use master_fx::{draw_custom_effect, draw_master_modulation};
use midi::draw_midi;
use midi_manager::draw_midi_manager;
use setup::draw_setup;
use theme::{CASCADE_STRIP_WIDTH, ResolvedDeckLayout, ThemePalette, ThemeState};
use toolbar::draw_toolbar;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use virtual_core::{
    AUDIO_MAP_SOURCES, AudioAnalysisSettings, AudioBinding, AudioMapMode, AudioMapper, AudioVisual,
    ClockSource, ControlTarget, FIXED_DECK_EFFECT_PARAMETER_COUNT, FrameTime, MappingMode,
    MidiMapper, Quantization, SPECTRUM_BAND_EDGES_HZ, SPECTRUM_BAND_LABELS, SPECTRUM_BANDS,
    SPECTRUM_CURVE_POINTS, TempoClock, audio_map_source_label, audio_map_sources,
    effect_parameter_key,
};
use virtual_io::{
    AudioInputDevice, AudioInputSnapshot, MidiInputDevice, MidiInputStats, MidiOutputDevice,
    MidiOutputStats,
};
use virtual_media::{
    CLIPS_PER_DECK, CameraDevice, ClipAddress, ClipBank, ClipLaunchMode, CrossfadeBus, DeckId,
    DeckState, DeckTransport, EndMode, FourDeckMixer, LaunchQueue, MediaHealth,
};
use virtual_render::{
    BlendModeGroup, DeckEffects, DeckLfos, DeckPackageModulationRoute, DeckPackageSlot,
    DeckTransform, EffectDescriptor, EffectHistoryResource, EffectLfo, EffectParameterControl,
    EffectParameterValue, EffectPreset, EffectTarget, LayerBlendMode, LfoShaping, LfoWaveform,
    MASTER_MODULATION_SOURCES, MOD_ROUTES_PER_DECK, MODULATION_SOURCES, MasterEffectChain,
    MasterEffectKind, MasterEffectSlot, MasterLfo, MasterModulation, ModulationRoute,
    SPECTRUM_SOURCE_OFFSET, SourceMode,
};

/// Session-only operator workspace; Show Mode always uses Performance.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Workspace {
    #[default]
    Performance,
    Session,
    Audio,
    Setup,
}

/// Everything the overlay owns. All plain data — no GPU handles, no channels.
pub struct UiState {
    pub(crate) workspace: Workspace,
    pub(crate) sequence: virtual_core::sequence::ShowSequence,
    /// Media the timeline edits with, independent of the deck clip grid.
    pub(crate) media_pool: crate::pool::MediaPool,
    pub(crate) audition: crate::audition::SourceAudition,
    pub(crate) audio_monitor: crate::session_audio::AudioMonitor,
    pub(crate) sequence_preview: crate::sequence_render::SequencePreview,
    pub(crate) movie_preset: virtual_media::MoviePreset,
    /// Frames done and frames in all, while a movie export runs.
    pub(crate) movie_progress: Option<(u64, u64)>,
    /// The project's other sequences, in bin order without the open one.
    pub(crate) parked: Vec<session::ParkedSequence>,
    /// Bin position of the open sequence.
    pub(crate) active_sequence: usize,
    pub(crate) session_editor: session::SessionEditor,
    pub(crate) program_texture: Option<egui::TextureId>,
    pub master_opacity: f32,
    pub blackout: bool,
    pub master_freeze: bool,
    pub crossfader: f32,
    pub equal_power: bool,
    pub output_enabled: bool,
    /// Session-only safety lock; never restored from project files.
    pub output_locked: bool,
    pub output_fullscreen: bool,
    pub output_display_id: String,
    pub output_test_card: bool,
    pub output_identify: bool,
    pub output_projection: virtual_core::ProjectionMapping,
    pub ndi_enabled: bool,
    pub ndi_name: String,
    pub composition_extent: [u32; 2],
    pub custom_composition_extent: [u32; 2],
    pub master_effects: MasterEffectChain,
    pub effect_manifest_path: String,
    pub effect_reload_status: String,
    /// Packages executable by the current master-v1 runtime.
    pub effect_packages: Vec<EffectDescriptor>,
    /// Validated packages executable by the deck-v1 runtime.
    pub deck_effect_packages: Vec<EffectDescriptor>,
    pub deck_packages: [DeckPackageSlot; 4],
    pub deck_effect_reload_status: String,
    pub effect_registry_status: String,
    pub effect_registry_errors: usize,
    pub effect_reload_failed: bool,
    pub deck_effect_reload_failed: bool,
    pub master_modulation: MasterModulation,
    pub effects: [DeckEffects; 4],
    pub transforms: [DeckTransform; 4],
    pub blend_modes: [LayerBlendMode; 4],
    pub solo: [bool; 4],
    pub bypassed: [bool; 4],
    /// Deck indices from bottom to top within each crossfade bus.
    pub layer_order: [u8; 4],
    /// Deck composited over the crossfaded mix, ignoring the crossfader.
    pub pinned_deck: Option<DeckId>,
    /// UI buttons pressed from MIDI/OSC since the last frame.
    pub pending_buttons: std::collections::BTreeSet<u64>,
    pub lfos: [DeckLfos; 4],
    /// Last rendered modulation source values per deck, for UI meters.
    pub mod_sources: [[f32; MODULATION_SOURCES]; 4],
    pub master_mod_sources: [f32; MASTER_MODULATION_SOURCES],
    pub bpm: f64,
    pub quantization: Quantization,
    pub project_path: String,
    pub(crate) save_status: crate::project_save::SaveStatus,
    pub camera_device_id: String,
    pub audvis_stream_selected: bool,
    pub audvis_stream_port: u16,
    pub camera_width: u32,
    pub camera_height: u32,
    pub camera_fps: u32,
    pub camera_fps_denominator: u32,
    pub capture_pixel_format: virtual_media::CapturePixelFormat,
    /// Pattern the generator loader puts on a deck.
    pub generator_pattern: virtual_generate::RecursivePattern,
    /// Per-deck generator window visibility.
    pub generator_windows: [bool; 4],
    /// Whether each deck was a generator last frame, to open its window on
    /// the transition into a generator source.
    pub generator_seen: [bool; 4],
    pub audio_device_id: String,
    pub audio_analysis: AudioAnalysisSettings,
    /// Zero-based interface channel to analyse, or `None` to mix all.
    pub audio_channel: Option<u16>,
    pub audio_map: AudioMapper,
    /// Spectrum source waiting for a control click in map mode.
    pub audio_learn: Option<AudioLearn>,
    /// Decaying per-band peaks for the spectrum display.
    pub spectrum_peaks: [f32; SPECTRUM_BANDS],
    /// Decaying peak of the fine spectrum curve, in dBFS.
    pub spectrum_curve_peaks: Vec<f32>,
    /// Waveform and spectrum held for inspection while frozen.
    pub audio_display_frozen: Option<AudioVisual>,
    pub midi_device_id: String,
    pub midi_target: ControlTarget,
    /// Where the transport takes its tempo from.
    pub midi_clock_source: ClockSource,
    pub link_peers: u64,
    /// Device trusted for incoming clock; empty follows whichever connected
    /// device clocks first.
    pub midi_clock_input_device: String,
    pub midi_output_device_id: String,
    /// Whether clock is being sent downstream.
    pub midi_clock_send: bool,
    pub osc_bind_address: String,
    pub osc_feedback_address: String,
    pub session_recovery_selected: usize,
    pub take_name_input: String,
    pub random_seed_scope: String,
    pub random_seed_value: u64,
    pub session_replay_seconds: f64,
    pub project_take_selected: usize,
    pub timeline_marker_input: String,
    pub take_export_directory: String,
    pub theme: ThemeState,
    /// Performance lock: keeps launch/mix/transport controls live while
    /// hiding setup and structural editors that can destabilize a show.
    pub show_mode: bool,
    pub midi_map_mode: bool,
    pub midi_manager_open: bool,
    thumbnails: HashMap<ClipAddress, CachedThumbnail>,
    thumbnail_failures: HashMap<ClipAddress, (PathBuf, String)>,
    fps: FpsMeter,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            workspace: Workspace::default(),
            sequence: Default::default(),
            media_pool: Default::default(),
            audition: Default::default(),
            audio_monitor: Default::default(),
            sequence_preview: Default::default(),
            movie_preset: virtual_media::MoviePreset::H264,
            movie_progress: None,
            parked: Vec::new(),
            active_sequence: 0,
            session_editor: Default::default(),
            program_texture: None,
            master_opacity: 1.0,
            blackout: false,
            master_freeze: false,
            crossfader: 0.5,
            equal_power: true,
            output_enabled: true,
            output_locked: false,
            output_fullscreen: false,
            output_display_id: String::new(),
            output_test_card: false,
            output_identify: false,
            output_projection: Default::default(),
            ndi_enabled: false,
            ndi_name: crate::ndi::DEFAULT_SOURCE_NAME.to_owned(),
            composition_extent: [1920, 1080],
            custom_composition_extent: [1920, 1080],
            master_effects: MasterEffectChain::default(),
            effect_manifest_path: "effects/master-effects/effect.json".to_owned(),
            effect_reload_status: "Built-in master effect pipeline".to_owned(),
            effect_packages: Vec::new(),
            deck_effect_packages: Vec::new(),
            deck_packages: std::array::from_fn(|_| DeckPackageSlot::default()),
            deck_effect_reload_status: "Deck effect runtime idle".to_owned(),
            effect_registry_status: "Effect registry not scanned".to_owned(),
            effect_registry_errors: 0,
            effect_reload_failed: false,
            deck_effect_reload_failed: false,
            master_modulation: MasterModulation::default(),
            effects: [DeckEffects::default(); 4],
            transforms: [DeckTransform::default(); 4],
            blend_modes: [LayerBlendMode::Normal; 4],
            solo: [false; 4],
            bypassed: [false; 4],
            layer_order: virtual_render::DEFAULT_LAYER_ORDER,
            pinned_deck: None,
            pending_buttons: Default::default(),
            lfos: [DeckLfos::default(); 4],
            mod_sources: [[0.0; MODULATION_SOURCES]; 4],
            master_mod_sources: [0.0; MASTER_MODULATION_SOURCES],
            bpm: 120.0,
            quantization: Quantization::Immediate,
            project_path: "show.virtual".to_owned(),
            save_status: crate::project_save::SaveStatus::default(),
            camera_device_id: virtual_media::default_camera_id().to_owned(),
            audvis_stream_selected: false,
            audvis_stream_port: 9010,
            camera_width: 1280,
            camera_height: 720,
            camera_fps: 30,
            camera_fps_denominator: 1,
            capture_pixel_format: virtual_media::CapturePixelFormat::Auto,
            generator_pattern: virtual_generate::RecursivePattern::default(),
            generator_windows: [false; 4],
            generator_seen: [false; 4],
            audio_device_id: String::new(),
            audio_analysis: AudioAnalysisSettings::default(),
            audio_channel: None,
            audio_map: AudioMapper::default(),
            audio_learn: None,
            spectrum_peaks: [0.0; SPECTRUM_BANDS],
            spectrum_curve_peaks: vec![-120.0; SPECTRUM_CURVE_POINTS],
            audio_display_frozen: None,
            midi_device_id: String::new(),
            midi_target: ControlTarget::Crossfader,
            midi_clock_source: ClockSource::Internal,
            link_peers: 0,
            midi_clock_input_device: String::new(),
            midi_output_device_id: String::new(),
            midi_clock_send: false,
            osc_bind_address: "0.0.0.0:9000".to_owned(),
            osc_feedback_address: "127.0.0.1:9001".to_owned(),
            session_recovery_selected: 0,
            take_name_input: "Take 1".to_owned(),
            random_seed_scope: "visuals".to_owned(),
            random_seed_value: 1,
            session_replay_seconds: 0.0,
            project_take_selected: 0,
            timeline_marker_input: String::new(),
            take_export_directory: "take-exports".to_owned(),
            theme: ThemeState::default(),
            show_mode: false,
            midi_map_mode: false,
            midi_manager_open: false,
            thumbnails: HashMap::new(),
            thumbnail_failures: HashMap::new(),
            fps: FpsMeter::default(),
        }
    }
}

struct CachedThumbnail {
    path: PathBuf,
    texture: egui::TextureHandle,
    preload: virtual_media::RgbaFrame,
}

impl UiState {
    pub fn install_thumbnail(
        &mut self,
        ctx: &egui::Context,
        address: ClipAddress,
        path: PathBuf,
        thumbnail: virtual_media::Thumbnail,
    ) {
        let [width, height] = thumbnail.extent;
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [width as usize, height as usize],
            &thumbnail.rgba,
        );
        let texture = ctx.load_texture(
            format!("clip-thumbnail-{}-{}", address.deck.label(), address.slot),
            image,
            egui::TextureOptions::LINEAR,
        );
        self.thumbnails.insert(
            address,
            CachedThumbnail {
                path,
                texture,
                preload: thumbnail.preload,
            },
        );
        self.thumbnail_failures.remove(&address);
    }

    pub fn mark_thumbnail_failed(&mut self, address: ClipAddress, path: PathBuf, message: String) {
        self.thumbnails.remove(&address);
        self.thumbnail_failures.insert(address, (path, message));
    }

    pub fn clear_thumbnail(&mut self, address: ClipAddress) {
        self.thumbnails.remove(&address);
        self.thumbnail_failures.remove(&address);
    }

    /// Exchange the cached previews of two slots after a clip move. Entries
    /// stay validated by media path, so a mismatch simply re-requests.
    pub fn swap_thumbnails(&mut self, a: ClipAddress, b: ClipAddress) {
        let first = self.thumbnails.remove(&a);
        let second = self.thumbnails.remove(&b);
        if let Some(entry) = first {
            self.thumbnails.insert(b, entry);
        }
        if let Some(entry) = second {
            self.thumbnails.insert(a, entry);
        }
        let first = self.thumbnail_failures.remove(&a);
        let second = self.thumbnail_failures.remove(&b);
        if let Some(entry) = first {
            self.thumbnail_failures.insert(b, entry);
        }
        if let Some(entry) = second {
            self.thumbnail_failures.insert(a, entry);
        }
    }

    pub fn clear_thumbnails(&mut self) {
        self.thumbnails.clear();
        self.thumbnail_failures.clear();
    }

    /// Dropped files go to the media pool while the Session workspace is open.
    pub(crate) fn session_active(&self) -> bool {
        self.workspace == Workspace::Session && !self.show_mode
    }

    fn thumbnail(&self, address: ClipAddress, path: Option<&Path>) -> Option<&egui::TextureHandle> {
        let cached = self.thumbnails.get(&address)?;
        (Some(cached.path.as_path()) == path).then_some(&cached.texture)
    }

    pub fn preloaded_frame(
        &self,
        address: ClipAddress,
        path: Option<&Path>,
    ) -> Option<&virtual_media::RgbaFrame> {
        let cached = self.thumbnails.get(&address)?;
        (Some(cached.path.as_path()) == path).then_some(&cached.preload)
    }

    fn preloaded_count(&self) -> usize {
        self.thumbnails.len()
    }

    fn thumbnail_failure(&self, address: ClipAddress, path: Option<&Path>) -> Option<&str> {
        let (failed_path, message) = self.thumbnail_failures.get(&address)?;
        (Some(failed_path.as_path()) == path).then_some(message.as_str())
    }
}

/// Exponentially smoothed frame rate.
///
/// Instantaneous 1/delta is unreadable and a rolling window costs an
/// allocation; neither is worth it for a number a human reads.
#[derive(Default)]
struct FpsMeter {
    smoothed_delta: f64,
}

impl FpsMeter {
    fn push(&mut self, delta: f64) {
        if delta <= 0.0 {
            return;
        }
        if self.smoothed_delta == 0.0 {
            self.smoothed_delta = delta;
        } else {
            self.smoothed_delta += (delta - self.smoothed_delta) * 0.1;
        }
    }

    fn fps(&self) -> f64 {
        if self.smoothed_delta > 0.0 {
            1.0 / self.smoothed_delta
        } else {
            0.0
        }
    }
}

/// Human-readable name of a control, including loaded package parameters.
pub fn control_target_label(state: &UiState, target: ControlTarget) -> String {
    midi::midi_target_label_for_state(target, state)
}

/// A spectrum source armed for click-to-map.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioLearn {
    pub source: u8,
    /// Map mode was off when learning started, so turn it off again after.
    pub restore_map_mode_off: bool,
}

#[derive(Clone, Debug)]
pub enum UiAction {
    Restart(DeckId),
    Seek(DeckId),
    Launch(ClipAddress),
    LaunchScene(usize),
    ClearSlot(ClipAddress),
    MoveClip {
        from: ClipAddress,
        to: ClipAddress,
    },
    BrowseRelink(ClipAddress),
    Eject(DeckId),
    ConnectGenerator {
        deck: DeckId,
        settings: virtual_generate::GeneratorSettings,
    },
    SaveProject,
    ExportSequence,
    ExportSequenceAudio,
    ExportMovie,
    CancelMovieExport,
    /// Choose files to add to the timeline media pool.
    ImportPoolMedia,
    /// Choose a replacement file for a pool asset.
    RelinkPoolMedia(u64),
    SaveProjectAs,
    OpenProject,
    BrowseOpenProject,
    RecoverProject,
    RefreshSessionRecoveries,
    RestoreSessionRecovery(usize),
    RestoreSessionRecoveryAt {
        index: usize,
        monotonic_ns: u64,
    },
    StartNamedTake,
    SetRandomSeed,
    RenameProjectTake(usize),
    RemoveProjectTake(usize),
    AddTimelineMarker,
    ExportProjectTake(usize),
    ArchiveProjectTake(usize),
    TapTempo,
    HalfTempo,
    DoubleTempo,
    SetOutputEnabled(bool),
    SetOutputFullscreen(bool),
    SetOutputDisplay(String),
    SetCompositionExtent([u32; 2]),
    WatchEffectManifest,
    ReloadEffectManifest,
    RefreshEffectRegistry,
    RefreshDisplays,
    RefreshCameras,
    RefreshAudioInputs,
    ConnectAudioInput(String),
    DisconnectAudioInput,
    RefreshMidiInputs,
    ConnectMidiInput(String),
    DisconnectMidiInput(String),
    MidiClearDevice(String),
    ConnectOscInput,
    DisconnectOscInput,
    ConnectOscOutput,
    DisconnectOscOutput,
    SetMidiClockSource(ClockSource),
    RefreshMidiOutputs,
    ConnectMidiClockOutput(String),
    DisconnectMidiClockOutput,
    SetMidiClockSend(bool),
    MidiClockContinue,
    MidiLearn(ControlTarget),
    MidiCancelLearn,
    /// Bind the armed spectrum source to this control.
    AudioMapTarget(ControlTarget),
    MidiClearTarget(ControlTarget),
    MidiRemoveBinding(usize),
    ConnectCamera {
        deck: DeckId,
        config: virtual_media::CameraConfig,
    },
    ConnectAudvisStream {
        deck: DeckId,
        port: u16,
    },
    StartCameraRecording(ClipAddress),
    StopCameraRecording(DeckId),
}

#[derive(Clone, Debug)]
pub struct OutputDisplay {
    pub id: String,
    pub label: String,
}

pub struct OutputHealthMetrics<'a> {
    pub status: &'a str,
    pub current_display: &'a str,
    pub surface_extent: [u32; 2],
    pub presented: u64,
    pub skipped: u64,
    pub reconfigurations: u64,
    pub recoveries: u64,
    pub timeouts: u64,
    pub occlusions: u64,
    pub validation_errors: u64,
    pub topology_changes: u64,
}

pub struct PerformanceMetrics<'a> {
    pub tempo: TempoClock,
    pub now_seconds: f64,
    pub scheduler_stats: [virtual_media::SchedulerStats; 4],
    pub frame_pool_stats: [virtual_media::FramePoolStats; 4],
    pub deck_package_stats: virtual_render::DeckPackageFrameStats,
    pub deck_package_timings: virtual_render::DeckPackageTimingStats,
    pub frame_time: &'a FrameTime,
    pub gpu_info: &'a str,
    pub runtime_status: &'a str,
    pub project_dirty: bool,
    pub project_status: &'a str,
    pub folder_status: &'a str,
    pub recovery_available: bool,
    pub session_recoveries: &'a [crate::recovery::RecoveryEntry],
    pub session_recovery_status: &'a str,
    pub project_takes: &'a [virtual_io::TakeMetadataProject],
    pub cameras: &'a [CameraDevice],
    pub camera_status: &'a str,
    pub camera_recordings: [CameraRecordingStatus; 4],
    pub generator_stats: [virtual_generate::GeneratorStats; 4],
    pub audio_inputs: &'a [AudioInputDevice],
    pub audio_status: &'a str,
    pub audio_connected: bool,
    pub audio_required: bool,
    pub audio_snapshot: AudioInputSnapshot,
    pub audio_visual: &'a AudioVisual,
    pub midi: MidiMetrics<'a>,
    pub ndi: crate::ndi::NdiStatus,
    pub osc: OscMetrics<'a>,
    pub output_displays: &'a [OutputDisplay],
    pub output_health: OutputHealthMetrics<'a>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CameraRecordingStatus {
    pub address: Option<ClipAddress>,
    pub finalizing: bool,
    pub elapsed_seconds: f64,
    pub dropped_frames: u64,
}

pub struct MidiMetrics<'a> {
    pub inputs: &'a [MidiInputDevice],
    pub status: &'a str,
    pub devices: &'a [MidiDeviceStatus],
    pub mapper: &'a mut MidiMapper,
    pub clock: MidiClockMetrics<'a>,
}

/// Beat-clock sync state, in and out, as the operator panel sees it.
///
/// Copyable so the panel can lift it out of the surrounding `MidiMetrics`
/// without holding a borrow that fights the mutable mapper next to it.
#[derive(Clone, Copy)]
pub struct MidiClockMetrics<'a> {
    /// Device currently trusted as clock master, if any.
    pub following: Option<&'a str>,
    pub locked: bool,
    pub follower_bpm: Option<f64>,
    pub follower_running: bool,
    pub pulses: u64,
    pub jitter_micros: u64,
    pub resyncs: u64,
    pub status: &'a str,
    pub outputs: &'a [MidiOutputDevice],
    pub output_connected: bool,
    pub output_running: bool,
    pub output_status: &'a str,
    pub output_stats: MidiOutputStats,
}

impl MidiMetrics<'_> {
    pub fn any_connected(&self) -> bool {
        self.devices.iter().any(|device| device.connected)
    }

    pub fn device_connected(&self, id: &str) -> bool {
        self.devices
            .iter()
            .any(|device| device.connected && device.id == id)
    }
}

/// One MIDI device as the manager window sees it.
#[derive(Clone, Debug, Default)]
pub struct MidiDeviceStatus {
    pub id: String,
    pub label: String,
    /// Present in the latest native discovery snapshot.
    pub available: bool,
    pub connected: bool,
    /// Whether the operator asked for this device; wanted devices reconnect
    /// automatically when the hardware reappears.
    pub wanted: bool,
    pub stats: MidiInputStats,
}

pub struct OscMetrics<'a> {
    pub status: &'a str,
    pub connected: bool,
    pub stats: crate::osc::OscStats,
    pub pending: usize,
    pub schedule_dropped: u64,
    pub output_status: &'a str,
    pub output_connected: bool,
    pub output_stats: crate::osc::OscOutputStats,
}

/// Everything the click-to-arm overlay needs, resolved once per frame.
///
/// Ableton-style mapping: arm the mode, click any highlighted control, then
/// move a knob on any connected device. While the mode is armed the wrapped
/// widgets are disabled so browsing for a control cannot change the mix.
#[derive(Clone)]
pub(super) struct MidiMapUi {
    pub active: bool,
    pub learning: Option<ControlTarget>,
    /// (target, device) pairs for every existing binding.
    pub mapped: Vec<(ControlTarget, String)>,
    /// Spectrum source armed for click-to-map, if any.
    pub audio_learning: Option<u8>,
    /// (target, source) pairs for every audio binding.
    pub audio_mapped: Vec<(ControlTarget, u8)>,
    pub palette: ThemePalette,
}

impl MidiMapUi {
    fn devices_for(&self, target: ControlTarget) -> Vec<&str> {
        self.mapped
            .iter()
            .filter(|(mapped, _)| *mapped == target)
            .map(|(_, device)| device.as_str())
            .chain(
                self.audio_mapped
                    .iter()
                    .filter(|(mapped, _)| *mapped == target)
                    .map(|(_, source)| audio_map_source_label(*source)),
            )
            .collect()
    }
}

/// Wrap a widget so it participates in MIDI map mode.
///
/// Outside map mode this is a transparent pass-through. Inside it, the widget
/// draws disabled and an overlay takes the clicks: primary arms the target
/// for the next incoming message, secondary clears its bindings.
/// Moves `deck` to the top of the bottom-to-top layer order.
pub(crate) fn layer_to_top(order: &mut [u8; 4], deck: u8) {
    if let Some(slot) = order.iter().position(|candidate| *candidate == deck) {
        order[slot..].rotate_left(1);
    }
}

/// Moves `deck` one layer up or down; no-op at either end.
pub(crate) fn layer_step(order: &mut [u8; 4], deck: u8, up: bool) {
    let Some(slot) = order.iter().position(|candidate| *candidate == deck) else {
        return;
    };
    match (up, slot) {
        (true, slot) if slot + 1 < order.len() => order.swap(slot, slot + 1),
        (false, slot) if slot > 0 => order.swap(slot, slot - 1),
        _ => {}
    }
}

/// Bottom-to-top deck stacking, plus one deck pinned over the crossfade.
/// `compact` drops the per-deck arrows for the master toolbar.
pub(super) fn draw_layer_order(
    ui: &mut egui::Ui,
    state: &mut UiState,
    palette: &ThemePalette,
    midi_map: &MidiMapUi,
    actions: &mut Vec<UiAction>,
    compact: bool,
) {
    ui.horizontal_wrapped(|ui| {
        ui.strong("LAYERS").on_hover_text(
            "Stacking order within each crossfade bus, bottom to top. \
             Click a deck to bring it to the top. PIN draws a deck over the \
             crossfaded mix so crossfades and auto blends never fade it out.",
        );
        if !compact {
            ui.weak("bottom");
        }
        for slot in 0..state.layer_order.len() {
            let index = state.layer_order[slot];
            let deck = DeckId::ALL[usize::from(index)];
            let color = palette.deck_color(deck);
            if !compact
                && mappable(
                    ui,
                    midi_map,
                    ControlTarget::DeckLayerDown(index),
                    actions,
                    |ui| {
                        ui.add_enabled(slot > 0, egui::Button::new("◀").small())
                            .on_hover_text(format!("Move deck {} down one layer", deck.label()))
                    },
                )
                .clicked()
            {
                layer_step(&mut state.layer_order, index, false);
            }
            let top = slot + 1 == state.layer_order.len();
            if mappable(
                ui,
                midi_map,
                ControlTarget::DeckLayerTop(index),
                actions,
                |ui| {
                    ui.add(
                        egui::Button::new(egui::RichText::new(deck.label()).strong())
                            .fill(palette.control_tint(color, if top { 0.45 } else { 0.15 }))
                            .stroke(egui::Stroke::new(1.0, color))
                            .min_size(egui::vec2(28.0, 0.0)),
                    )
                    .on_hover_text(format!("Bring deck {} to the top layer", deck.label()))
                },
            )
            .clicked()
            {
                layer_to_top(&mut state.layer_order, index);
            }
            if !compact
                && mappable(
                    ui,
                    midi_map,
                    ControlTarget::DeckLayerUp(index),
                    actions,
                    |ui| {
                        ui.add_enabled(!top, egui::Button::new("▶").small())
                            .on_hover_text(format!("Move deck {} up one layer", deck.label()))
                    },
                )
                .clicked()
            {
                layer_step(&mut state.layer_order, index, true);
            }
            let pinned = state.pinned_deck == Some(deck);
            if mappable(ui, midi_map, ControlTarget::DeckPin(index), actions, |ui| {
                ui.add(
                    egui::Button::new(egui::RichText::new("PIN").small())
                        .selected(pinned)
                        .fill(palette.control_tint(color, if pinned { 0.55 } else { 0.08 })),
                )
                .on_hover_text(format!(
                    "{} deck {} over the crossfaded mix",
                    if pinned { "Unpin" } else { "Pin" },
                    deck.label()
                ))
            })
            .clicked()
            {
                state.pinned_deck = (!pinned).then_some(deck);
            }
            if !compact {
                ui.add_space(4.0);
            }
        }
        if !compact {
            ui.weak("top");
        }
        let changed =
            state.layer_order != virtual_render::DEFAULT_LAYER_ORDER || state.pinned_deck.is_some();
        if mappable(ui, midi_map, ControlTarget::LayerReset, actions, |ui| {
            ui.add_enabled(changed || midi_map.active, egui::Button::new("Reset"))
                .on_hover_text("Restore A–D stacking and unpin")
        })
        .clicked()
        {
            state.layer_order = virtual_render::DEFAULT_LAYER_ORDER;
            state.pinned_deck = None;
        }
    });
}

pub(super) fn mappable(
    ui: &mut egui::Ui,
    map: &MidiMapUi,
    target: ControlTarget,
    actions: &mut Vec<UiAction>,
    add: impl FnOnce(&mut egui::Ui) -> egui::Response,
) -> egui::Response {
    if !map.active {
        return add(ui);
    }
    let response = ui.add_enabled_ui(false, add).inner;
    if let Some(source) = map.audio_learning {
        let rect = response.rect.expand(2.0);
        ui.painter().rect(
            rect,
            4.0,
            egui::Color32::TRANSPARENT,
            egui::Stroke::new(1.5, map.palette.success),
            egui::StrokeKind::Outside,
        );
        let hit = ui
            .interact(
                rect,
                response.id.with("audio-map-overlay"),
                egui::Sense::click(),
            )
            .on_hover_text(format!(
                "Click to drive this from the {} band",
                audio_map_source_label(source)
            ));
        if hit.clicked() {
            actions.push(UiAction::AudioMapTarget(target));
        }
        return response;
    }
    let armed = map.learning == Some(target);
    let devices = map.devices_for(target);
    let stroke = if armed {
        egui::Stroke::new(2.0, map.palette.accent)
    } else if devices.is_empty() {
        egui::Stroke::new(1.0, map.palette.stroke)
    } else {
        egui::Stroke::new(1.0, map.palette.secondary)
    };
    let rect = response.rect.expand(2.0);
    // This is painted after the widget: an opaque control tint hides its text
    // and value. Outline the target without painting over its contents.
    ui.painter().rect(
        rect,
        4.0,
        egui::Color32::TRANSPARENT,
        stroke,
        egui::StrokeKind::Outside,
    );
    let hit = ui.interact(
        rect,
        response.id.with("midi-map-overlay"),
        egui::Sense::click(),
    );
    let hit = hit.on_hover_text(if armed {
        "Armed · move a control on any connected device".to_owned()
    } else if devices.is_empty() {
        "Click to arm, then move a control · right-click clears".to_owned()
    } else {
        format!(
            "Mapped to {} · click to remap · right-click clears",
            devices.join(", ")
        )
    });
    if hit.clicked() {
        actions.push(if armed {
            UiAction::MidiCancelLearn
        } else {
            UiAction::MidiLearn(target)
        });
    }
    if hit.secondary_clicked() {
        actions.push(UiAction::MidiClearTarget(target));
    }
    response
}

pub fn draw(
    root_ui: &mut egui::Ui,
    state: &mut UiState,
    mixer: &mut FourDeckMixer,
    clips: &mut ClipBank,
    launches: &LaunchQueue,
    transports: &mut [DeckTransport; 4],
    mut metrics: PerformanceMetrics<'_>,
) -> Vec<UiAction> {
    let ctx = &root_ui.ctx().clone();
    state.theme.ensure_applied(ctx);
    let palette = state.theme.palette();
    state.fps.push(metrics.frame_time.delta);
    let mut actions = Vec::new();
    drop_targets::begin_frame();
    buttons::begin_frame(
        std::mem::take(&mut state.pending_buttons),
        MidiMapUi {
            active: state.midi_map_mode,
            learning: metrics.midi.mapper.learning(),
            mapped: metrics
                .midi
                .mapper
                .bindings
                .iter()
                .map(|binding| (binding.target, binding.device.clone()))
                .collect(),
            audio_learning: state.audio_learn.map(|learn| learn.source),
            audio_mapped: state
                .audio_map
                .bindings
                .iter()
                .map(|binding| (binding.target, binding.source))
                .collect(),
            palette,
        },
    );

    egui::CentralPanel::default().show(root_ui, |ui| {
    let midi_map = buttons::current_map().expect("buttons::begin_frame runs first");
            draw_toolbar(ui, state, clips, &metrics, palette, &midi_map, &mut actions);
            if state.show_mode {
                state.workspace = Workspace::Performance;
            }
            ui.horizontal(|ui| {
                ui.selectable_value(&mut state.workspace, Workspace::Performance, "Performance");
                if !state.show_mode {
                    ui.selectable_value(&mut state.workspace, Workspace::Session, "Session / Edit");
                    ui.selectable_value(&mut state.workspace, Workspace::Audio, "Audio");
                    ui.selectable_value(&mut state.workspace, Workspace::Setup, "Setup / Connections");
                }
            });
            if state.session_editor.armed {
                ui.horizontal(|ui| {
                    ui.colored_label(palette.warning, "SESSION CONTROLS PROGRAM");
                    if ui.button("Release timeline").clicked() {
                        state.session_editor.armed = false;
                        state.session_editor.playing = false;
                    }
                });
            }
            if state.workspace != Workspace::Session {
            ui.horizontal(|ui| {
                ui.label("A");
                mappable(ui, &midi_map, ControlTarget::Crossfader, &mut actions, |ui| {
                    ui.add(
                        egui::Slider::new(&mut state.crossfader, 0.0..=1.0)
                            .text("crossfader")
                            .clamping(egui::SliderClamping::Always),
                    )
                });
                ui.label("B");
                buttons::midi_toggle(
                    ui,
                    "mixer.equal_power",
                    "Mixer · Equal power",
                    &mut state.equal_power,
                    |ui, value| ui.checkbox(value, "equal power"),
                );
                if buttons::midi_button(ui, "mixer.center", "Mixer · Center crossfader", |ui| {
                    ui.button("Center")
                })
                .clicked()
                {
                    state.crossfader = 0.5;
                }
            });
            draw_layer_order(ui, state, &palette, &midi_map, &mut actions, false);
            ui.horizontal(|ui| {
                mappable(ui, &midi_map, ControlTarget::MasterOpacity, &mut actions, |ui| {
                    ui.add(
                        egui::Slider::new(&mut state.master_opacity, 0.0..=1.0)
                            .text("master")
                            .clamping(egui::SliderClamping::Always),
                    )
                });
                let blackout = mappable(
                    ui,
                    &midi_map,
                    ControlTarget::MasterBlackout,
                    &mut actions,
                    |ui| ui.selectable_label(state.blackout, "BLACKOUT"),
                );
                if blackout.clicked() {
                    state.blackout = !state.blackout;
                }
                mappable(
                    ui,
                    &midi_map,
                    ControlTarget::MasterFreeze,
                    &mut actions,
                    |ui| ui.checkbox(&mut state.master_freeze, "master freeze"),
                );
            });
            }
            egui::ScrollArea::both()
                .id_salt("performance-editor")
                .auto_shrink([false, false])
                .max_height(ui.available_height())
                .show(ui, |ui| {
            ui.separator();
            if state.workspace == Workspace::Setup {
                ui.heading("Setup / Connections");
                ui.weak("AudVis bridge: OSC input 127.0.0.1:9000; feedback target 127.0.0.1:9001.");
                draw_setup(ui, state, mixer, &midi_map, &mut actions, &mut metrics);
                return;
            }
            if state.workspace == Workspace::Audio {
                audio::draw_audio_panel(
                    ui, state,
                    audio::AudioPanelContext {
                        inputs: metrics.audio_inputs,
                        status: metrics.audio_status,
                        connected: metrics.audio_connected,
                        snapshot: metrics.audio_snapshot,
                        visual: metrics.audio_visual,
                        palette,
                    },
                    &mut actions,
                );
                return;
            }
            if state.workspace == Workspace::Session {
                monitors::draw_session(ui, state);
                ui.separator();
                if ui.available_width() >= 900.0 {
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui(egui::vec2(220.0, 340.0), |ui| {
                            session::draw_bin(ui, state, clips, &mut actions);
                        });
                        ui.separator();
                        ui.vertical(|ui| {
                            session::draw(ui, state, &mut actions);
                            session::draw_chroma_key(ui, state);
                            session::draw_stop_motion(ui, state);
                        });
                    });
                } else {
                    session::draw_bin(ui, state, clips, &mut actions);
                    ui.separator();
                    session::draw(ui, state, &mut actions);
                    session::draw_chroma_key(ui, state);
                    session::draw_stop_motion(ui, state);
                }
                return;
            }
            monitors::draw(ui, state, mixer, clips, transports, &mut actions);
            draw_clip_grid(
                ui,
                state,
                mixer,
                clips,
                ClipGridContext {
                    launches,
                    midi_map: &midi_map,
                    cameras: metrics.cameras,
                    camera_status: metrics.camera_status,
                    camera_recordings: metrics.camera_recordings,
                },
                &mut actions,
            );

            ui.separator();
            {
                let layout = state.theme.deck_layout.resolve(ui.available_width());
                let selected_deck = mixer.selected();
                let transforms_ref = &mut state.transforms;
                let blend_modes_ref = &mut state.blend_modes;
                let solo_ref = &mut state.solo;
                let bypassed_ref = &mut state.bypassed;
                let effects_ref = &mut state.effects;
                let lfos_ref = &mut state.lfos;
                let mod_sources = state.mod_sources;
                let deck_packages_ref = &mut state.deck_packages;
                let deck_effect_packages = &state.deck_effect_packages;
                let generator_stats = metrics.generator_stats;
                let generator_windows_ref = &mut state.generator_windows;
                let actions_ref = &mut actions;
                let mut deck_strip = |ui: &mut egui::Ui, deck_id: DeckId| {
                    draw_deck(
                        ui,
                        mixer,
                        deck_id,
                        DeckControls {
                            palette,
                            midi_map: &midi_map,
                            show_mode: state.show_mode,
                            transport: &mut transports[deck_id.index()],
                            transform: &mut transforms_ref[deck_id.index()],
                            blend_mode: &mut blend_modes_ref[deck_id.index()],
                            solo: &mut solo_ref[deck_id.index()],
                            bypassed: &mut bypassed_ref[deck_id.index()],
                            effects: &mut effects_ref[deck_id.index()],
                            lfos: &mut lfos_ref[deck_id.index()],
                            mod_sources: mod_sources[deck_id.index()],
                            package: &mut deck_packages_ref[deck_id.index()],
                            packages: deck_effect_packages,
                            generator: generator_stats[deck_id.index()],
                            generator_window: &mut generator_windows_ref[deck_id.index()],
                        },
                        actions_ref,
                    );
                };
                ui.strong(format!(
                    "SELECTED DECK {} · PERFORMANCE CONTROLS & FX",
                    selected_deck.label()
                ));
                if state.master_freeze {
                    ui.colored_label(
                        palette.warning,
                        "PROGRAM FROZEN · Deck FX and source changes are staged until master freeze is released.",
                    );
                }
                deck_strip(ui, selected_deck);

                if !state.show_mode {
                    egui::CollapsingHeader::new("Other deck editors")
                        .default_open(false)
                        .show(ui, |ui| match layout {
                            ResolvedDeckLayout::Cascade => {
                                egui::ScrollArea::horizontal()
                                    .id_salt("other-deck-cascade")
                                    .show(ui, |ui| {
                                        ui.horizontal_top(|ui| {
                                            for deck_id in DeckId::ALL
                                                .into_iter()
                                                .filter(|id| *id != selected_deck)
                                            {
                                                ui.allocate_ui_with_layout(
                                                    egui::vec2(CASCADE_STRIP_WIDTH, 10.0),
                                                    egui::Layout::top_down(egui::Align::Min),
                                                    |ui| {
                                                        ui.set_width(CASCADE_STRIP_WIDTH);
                                                        deck_strip(ui, deck_id);
                                                    },
                                                );
                                            }
                                        });
                                    });
                            }
                            ResolvedDeckLayout::Grid => {
                                egui::Grid::new("other-decks")
                                    .num_columns(2)
                                    .spacing([12.0, 12.0])
                                    .show(ui, |ui| {
                                        for (index, deck_id) in DeckId::ALL
                                            .into_iter()
                                            .filter(|id| *id != selected_deck)
                                            .enumerate()
                                        {
                                            deck_strip(ui, deck_id);
                                            if index % 2 == 1 {
                                                ui.end_row();
                                            }
                                        }
                                    });
                            }
                            ResolvedDeckLayout::Stack => {
                                for deck_id in DeckId::ALL
                                    .into_iter()
                                    .filter(|id| *id != selected_deck)
                                {
                                    deck_strip(ui, deck_id);
                                }
                            }
                        });
                }
            }

            ui.separator();
            if !state.show_mode {
                egui::CollapsingHeader::new("Master effects")
                .default_open(false)
                .show(ui, |ui| {
                    let effect_packages = &state.effect_packages;
                    let master_effects = &mut state.master_effects;
                    let slot_count = master_effects.slots.len();
                    let mut reorder = None;
                    for index in 0..slot_count {
                        ui.group(|ui| {
                            let slot = &mut master_effects.slots[index];
                            ui.horizontal(|ui| {
                                ui.monospace(format!("{}", index + 1));
                                egui::ComboBox::from_id_salt(format!("master-fx-kind-{index}"))
                                    .selected_text(slot.kind.label())
                                    .show_ui(ui, |ui| {
                                        for kind in MasterEffectKind::ALL {
                                            ui.selectable_value(
                                                &mut slot.kind,
                                                kind,
                                                kind.label(),
                                            );
                                        }
                                    });
                                buttons::midi_toggle(
                                    ui,
                                    &format!("master.slot.{index}.bypass"),
                                    &format!("Master slot {} · Bypass", index + 1),
                                    &mut slot.bypassed,
                                    |ui, value| ui.checkbox(value, "Bypass"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut slot.mix, 0.0..=1.0).text("wet"),
                                );
                                if buttons::midi_button(
                                    ui,
                                    &format!("master.slot.{index}.up"),
                                    &format!("Master slot {} · Move up", index + 1),
                                    |ui| ui.add_enabled(index > 0, egui::Button::new("↑")),
                                )
                                .clicked()
                                {
                                    reorder = Some((index, index - 1));
                                }
                                if buttons::midi_button(
                                    ui,
                                    &format!("master.slot.{index}.down"),
                                    &format!("Master slot {} · Move down", index + 1),
                                    |ui| {
                                        ui.add_enabled(
                                            index + 1 < slot_count,
                                            egui::Button::new("↓"),
                                        )
                                    },
                                )
                                .clicked()
                                {
                                    reorder = Some((index, index + 1));
                                }
                            });
                            if slot.kind == MasterEffectKind::Blur {
                                ui.add(
                                    egui::Slider::new(&mut slot.amount, 0.0..=32.0)
                                        .text("radius px"),
                                );
                            } else if slot.kind == MasterEffectKind::Feedback {
                                ui.add(
                                    egui::Slider::new(&mut slot.feedback, 0.0..=0.99)
                                        .text("persistence"),
                                );
                            } else if slot.kind == MasterEffectKind::Custom {
                                draw_custom_effect(
                                    ui,
                                    index,
                                    slot,
                                    effect_packages,
                                    palette,
                                    &mut actions,
                                );
                            }
                        });
                    }
                    if let Some((from, to)) = reorder {
                        master_effects.slots.swap(from, to);
                    }
                    if buttons::midi_button(
                        ui,
                        "master.reset_effects",
                        "Master · Reset effects",
                        |ui| ui.button("Reset master effects"),
                    )
                    .clicked()
                    {
                        *master_effects = MasterEffectChain::default();
                    }
                    master_effects.sanitize();
                    ui.weak(
                        "Blur uses fixed ping-pong textures allocated with the composition target.",
                    );
                    draw_master_modulation(
                        ui,
                        &mut state.master_modulation,
                        master_effects,
                        effect_packages,
                        palette,
                        state.master_mod_sources,
                    );
                    ui.separator();
                    ui.label("Effect package");
                    ui.text_edit_singleline(&mut state.effect_manifest_path);
                    ui.horizontal(|ui| {
                        if buttons::midi_button(
                            ui,
                            "master.refresh_registry",
                            "Master · Refresh effect registry",
                            |ui| ui.button("Refresh registry"),
                        )
                        .clicked()
                        {
                            actions.push(UiAction::RefreshEffectRegistry);
                        }
                        if buttons::midi_button(
                            ui,
                            "master.watch_manifest",
                            "Master · Watch effect package",
                            |ui| ui.button("Watch"),
                        )
                        .clicked()
                        {
                            actions.push(UiAction::WatchEffectManifest);
                        }
                        if buttons::midi_button(
                            ui,
                            "master.reload_manifest",
                            "Master · Reload effect package",
                            |ui| ui.button("Reload now"),
                        )
                        .clicked()
                        {
                            actions.push(UiAction::ReloadEffectManifest);
                        }
                    });
                    ui.weak(&state.effect_registry_status);
                    if state.effect_reload_status.contains("rejected") {
                        ui.colored_label(palette.warning, &state.effect_reload_status);
                    } else {
                        ui.weak(&state.effect_reload_status);
                    }
                });
            } else {
                egui::CollapsingHeader::new("LIVE MASTER EFFECTS")
                    .default_open(true)
                    .show(ui, |ui| {
                        for (index, slot) in state.master_effects.slots.iter_mut().enumerate() {
                            let label = if slot.kind == MasterEffectKind::Custom {
                                state
                                    .effect_packages
                                    .iter()
                                    .find(|package| package.id == slot.package_id)
                                    .map_or("Missing custom package", |package| {
                                        package.name.as_str()
                                    })
                            } else {
                                slot.kind.label()
                            };
                            ui.horizontal(|ui| {
                                ui.monospace(format!("{}", index + 1));
                                ui.strong(label);
                                buttons::midi_toggle(
                                    ui,
                                    &format!("master.slot.{index}.bypass"),
                                    &format!("Master slot {} · Bypass", index + 1),
                                    &mut slot.bypassed,
                                    |ui, value| ui.checkbox(value, "Bypass"),
                                );
                                ui.add(egui::Slider::new(&mut slot.mix, 0.0..=1.0).text("wet"));
                            });
                        }
                        state.master_effects.sanitize();
                        ui.weak(
                            "Effect choice, order and advanced parameters are locked in Show Mode.",
                        );
                    });
            }
            });
        });
    if !state.show_mode {
        state.theme.editor_ui(ctx);
    }
    draw_midi_manager(ctx, state, &mut metrics.midi, &palette, &mut actions);
    let generator_map = buttons::current_map().expect("buttons::begin_frame runs first");
    generator::draw_generator_windows(
        ctx,
        state,
        mixer,
        metrics.generator_stats,
        palette,
        &generator_map,
        &mut actions,
    );
    actions.extend(buttons::end_frame());
    actions
}

const LFO_WAVEFORMS: [LfoWaveform; 7] = [
    LfoWaveform::Sine,
    LfoWaveform::Triangle,
    LfoWaveform::Saw,
    LfoWaveform::SawDown,
    LfoWaveform::Square,
    LfoWaveform::SampleHold,
    LfoWaveform::SmoothRandom,
];

fn waveform_label(waveform: LfoWaveform) -> &'static str {
    match waveform {
        LfoWaveform::Sine => "Sine",
        LfoWaveform::Triangle => "Triangle",
        LfoWaveform::Saw => "Saw up",
        LfoWaveform::SawDown => "Saw down",
        LfoWaveform::Square => "Square",
        LfoWaveform::SampleHold => "Sample & hold",
        LfoWaveform::SmoothRandom => "Smooth random",
    }
}

fn deck_label(deck: u8) -> char {
    char::from(b'A'.saturating_add(deck.min(3)))
}

fn effect_parameter_label(effect: u8) -> &'static str {
    [
        "Hue",
        "Contrast",
        "Saturation",
        "Black level",
        "White level",
        "Gamma",
        "Pixelate",
        "Luma key",
        "Neon",
        "Fractal",
        "Jitter",
        "Find edges",
        "Bit reduction",
        "Black light",
        "Bloom",
        "Bloom threshold",
        "Bloom radius",
        "Bloom chroma",
        "Spiral fold",
        "Kali fold",
        "Koch fold",
        "Wave distortion",
        "Vortex distortion",
        "Block jitter",
        "RGB jitter",
        "Julia fold",
        "Polynomial fold",
    ]
    .get(usize::from(effect))
    .copied()
    .unwrap_or("Unknown")
}

fn mapping_mode_label(mode: MappingMode) -> &'static str {
    match mode {
        MappingMode::Continuous => "Absolute",
        MappingMode::Momentary => "Momentary",
        MappingMode::Toggle => "Toggle",
        MappingMode::RelativeBinaryOffset => "Relative offset",
        MappingMode::RelativeTwosComplement => "Relative 2's comp",
    }
}

#[cfg(test)]
mod layer_tests {
    use super::{layer_step, layer_to_top};

    #[test]
    fn layer_helpers_reorder_without_dropping_decks() {
        let mut order = [0, 1, 2, 3];
        layer_to_top(&mut order, 1);
        assert_eq!(order, [0, 2, 3, 1]);
        layer_to_top(&mut order, 1);
        assert_eq!(order, [0, 2, 3, 1]);
        layer_step(&mut order, 0, false);
        assert_eq!(order, [0, 2, 3, 1], "bottom layer cannot move down");
        layer_step(&mut order, 1, true);
        assert_eq!(order, [0, 2, 3, 1], "top layer cannot move up");
        layer_step(&mut order, 1, false);
        assert_eq!(order, [0, 2, 1, 3]);
        layer_step(&mut order, 0, true);
        assert_eq!(order, [2, 0, 1, 3]);
        layer_to_top(&mut order, 9);
        assert_eq!(order, [2, 0, 1, 3], "unknown decks are ignored");
    }
}
