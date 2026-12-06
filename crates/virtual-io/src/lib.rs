//! Project persistence and future live-control I/O adapters.

mod audio;
mod audio_out;
mod midi;
mod midi_out;
mod project;

pub use audio::{
    AudioInput, AudioInputDevice, AudioInputError, AudioInputSnapshot, discover_audio_inputs,
};
pub use audio_out::{AudioFill, AudioOutput, open_default_output};
pub use midi::{
    MidiInputConnection, MidiInputDevice, MidiInputError, MidiInputEvent, MidiInputMessage,
    MidiInputStats, discover_midi_inputs, parse_midi_input, parse_midi_message,
    parse_realtime_message,
};
pub use midi_out::{
    MidiClockSender, MidiOutputDevice, MidiOutputError, MidiOutputStats, discover_midi_outputs,
};
pub use project::{
    AudioAnalysisProject, AudioInputProject, AudioMapModeProject, AudioMappingProject,
    BlendModeProject, CameraProject, ClipLaunchModeProject, ClipPlaybackProject,
    ClockSourceProject, ControlTargetProject, CrossfadeBusProject,
    DeckPackageModulationRouteProject, DeckPackageProject, DeckProject, EffectGroupProject,
    EffectParameterValueProject, EffectProject, EffectSlotProject, EffectTargetProject,
    EndModeProject, GENERATOR_PARAMETER_COUNT, GeneratorProject, LEGACY_PROJECT_FORMAT,
    LFO_CONTROL_PARAMETERS, LfoProject, LfoWaveformProject, MAX_MEDIA_ASSETS, MAX_SEQUENCES,
    MODULATION_SOURCES, MappingModeProject, MasterEffectKindProject, MasterEffectSlotProject,
    MasterEffectsProject, MasterLfoProject, MasterModulationProject, MasterModulationRouteProject,
    MediaAssetProject, MidiClockProject, MidiMappingProject, MidiMessageProject, ModRouteProject,
    NdiProject, OutputProject, PROJECT_FORMAT, PROJECT_VERSION, ProjectError, ProjectFile,
    ProjectSettings, QuantizationProject, SourceModeProject, TakeMetadataProject,
    ThemeAppearanceProject, ThemeProject, TransformProject, TransportProject, autosave_path,
    load_project, migrate_sequence_media, migrate_sequence_model, new_project_id,
    recovery_is_newer, relativize_media_paths, resolve_media_paths, save_project_atomic,
    save_project_portable,
};

mod sequence_export;
pub use sequence_export::{export_sequence_otio, sequence_otio};
