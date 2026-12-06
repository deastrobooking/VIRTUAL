use std::fs;
use std::path::{Path, PathBuf};

use virtual_graph::{CompileBudget, GraphCompiler, GraphRevision, builtin_registry};
use virtual_io::{
    AudioAnalysisProject, BlendModeProject, ControlTargetProject, EffectProject,
    MasterEffectKindProject, MasterEffectsProject, MasterModulationProject, OutputProject,
    PROJECT_VERSION, ProjectFile, SourceModeProject, ThemeProject, TransformProject, load_project,
    save_project_atomic,
};

const V1_FIXTURE: &str = "tests/fixtures/project-v1.virtual";
const V2_FIXTURE: &str = "tests/fixtures/project-v2.virtual";
const V3_FIXTURE: &str = "tests/fixtures/project-v3.virtual";
const V4_FIXTURE: &str = "tests/fixtures/project-v4.virtual";
const V5_FIXTURE: &str = "tests/fixtures/project-v5.virtual";

fn fixture_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

#[test]
fn v1_golden_project_migrates_to_current_and_round_trips() {
    let raw: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/project-v1.virtual")).unwrap();
    assert_eq!(raw["version"], 1);
    assert!(raw.get("project_id").is_none());
    assert!(raw["settings"].get("output").is_none());
    assert!(raw["decks"][0].get("transform").is_none());
    assert!(raw["decks"][0]["effects"].get("slots").is_none());

    let project = load_project(fixture_path(V1_FIXTURE)).unwrap();
    assert_eq!(project.version, PROJECT_VERSION);
    assert!(
        project.project_id.len() == 32
            && project
                .project_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
    );
    assert!(project.graph.is_some());
    assert_eq!(project.settings.output, OutputProject::default());
    assert_eq!(
        project.settings.audio_analysis,
        AudioAnalysisProject::default()
    );
    assert_eq!(
        project.settings.master_effects,
        MasterEffectsProject::default()
    );
    assert_eq!(
        project.settings.master_modulation,
        MasterModulationProject::default()
    );
    assert_eq!(project.settings.theme, ThemeProject::default());
    assert!(project.midi_mappings.is_empty());

    assert_eq!(project.settings.bpm, 128.0);
    assert_eq!(project.settings.crossfader, 0.25);
    assert_eq!(project.settings.master_opacity, 0.8);
    assert_eq!(project.decks[0].clips[0], Some("media/legacy-a.mov".into()));
    assert_eq!(project.decks[0].selected_slot, 2);
    assert_eq!(project.decks[0].active_slot, Some(0));
    assert_eq!(project.decks[0].transport.position, 3.5);
    assert_eq!(project.decks[0].transform, TransformProject::default());
    assert_eq!(
        project.decks[0].effects.slots,
        EffectProject::default().slots
    );

    let round_trip_path = std::env::temp_dir().join(format!(
        "virtual-project-v1-golden-{}.virtual",
        std::process::id()
    ));
    save_project_atomic(&round_trip_path, &project).unwrap();
    let reloaded: ProjectFile = load_project(&round_trip_path).unwrap();
    assert_eq!(reloaded, project);
    fs::remove_file(round_trip_path).unwrap();
}

#[test]
fn v2_golden_project_migrates_to_current_and_round_trips() {
    let raw: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/project-v2.virtual")).unwrap();
    assert_eq!(raw["version"], 2);
    assert!(raw.get("project_id").is_none());
    assert!(raw.get("graph").is_none());
    assert!(raw["settings"].get("theme").is_none());
    assert!(raw["settings"].get("master_modulation").is_none());
    assert!(
        raw["settings"]["master_effects"]["slots"][0]
            .get("package_id")
            .is_none()
    );

    let project = load_project(fixture_path(V2_FIXTURE)).unwrap();
    assert_eq!(project.version, PROJECT_VERSION);
    assert!(project.graph.is_some());
    assert_eq!(project.settings.bpm, 132.0);
    assert_eq!(project.settings.output.composition_extent, [1280, 720]);
    assert!(project.settings.output.fullscreen);
    assert_eq!(project.settings.output.display_id, "legacy-stage-display");
    assert_eq!(project.settings.audio_analysis.gain, 1.5);
    assert!(project.settings.audio_analysis.normalization);
    assert_eq!(
        project.settings.master_effects.slots[0].kind,
        MasterEffectKindProject::Blur
    );
    assert_eq!(project.settings.master_effects.slots[0].amount, 12.0);
    assert!(
        project.settings.master_effects.slots[0]
            .package_id
            .is_empty()
    );
    assert!(
        project.settings.master_effects.slots[0]
            .parameters
            .is_empty()
    );
    assert_eq!(
        project.settings.master_modulation,
        MasterModulationProject::default()
    );
    assert_eq!(project.settings.theme, ThemeProject::default());

    let deck = &project.decks[0];
    assert_eq!(deck.clips[1], Some("media/v2-feature.mov".into()));
    assert_eq!(deck.clip_playback[1].in_point, 1.5);
    assert_eq!(deck.clip_playback[1].out_point, Some(9.0));
    assert_eq!(deck.transform.source_mode, SourceModeProject::Fit);
    assert_eq!(deck.blend_mode, BlendModeProject::Screen);
    assert!(deck.solo);
    assert_eq!(deck.effects.slots[1].mix, 0.8);

    let round_trip_path = std::env::temp_dir().join(format!(
        "virtual-project-v2-golden-{}.virtual",
        std::process::id()
    ));
    save_project_atomic(&round_trip_path, &project).unwrap();
    let reloaded: ProjectFile = load_project(&round_trip_path).unwrap();
    assert_eq!(reloaded, project);
    fs::remove_file(round_trip_path).unwrap();
}

#[test]
fn v3_golden_project_migrates_to_current_and_round_trips() {
    let raw: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/project-v3.virtual")).unwrap();
    assert_eq!(raw["version"], 3);
    assert!(raw.get("project_id").is_none());
    assert!(raw.get("takes").is_none());
    assert!(raw.get("graph").is_none());
    assert!(raw.get("random_seeds").is_none());
    assert_eq!(
        raw["settings"]["master_effects"]["slots"][0]["package_id"],
        "chromatic-split"
    );

    let project = load_project(fixture_path(V3_FIXTURE)).unwrap();
    assert_eq!(project.version, PROJECT_VERSION);
    assert!(project.graph.is_some());
    assert!(project.takes.is_empty());
    assert!(project.random_seeds.is_empty());
    assert_eq!(project.settings.theme, ThemeProject::default());

    let custom = &project.settings.master_effects.slots[0];
    assert_eq!(custom.kind, MasterEffectKindProject::Custom);
    assert_eq!(custom.package_id, "chromatic-split");
    assert_eq!(custom.parameters.len(), 2);
    assert_eq!(custom.parameters[0].id, "amount");
    assert_eq!(custom.parameters[0].value, 0.025);
    assert!(project.settings.master_modulation.lfos[0].enabled);
    assert_eq!(
        project.settings.master_modulation.routes[0].parameter_key,
        4242
    );
    assert_eq!(project.settings.master_modulation.routes[0].amount, -0.6);
    assert_eq!(project.midi_mappings.len(), 1);
    assert_eq!(
        project.midi_mappings[0].target,
        ControlTargetProject::MasterEffectParameter {
            slot: 0,
            parameter_key: 4242,
        }
    );

    let round_trip_path = std::env::temp_dir().join(format!(
        "virtual-project-v3-golden-{}.virtual",
        std::process::id()
    ));
    save_project_atomic(&round_trip_path, &project).unwrap();
    let reloaded: ProjectFile = load_project(&round_trip_path).unwrap();
    assert_eq!(reloaded, project);
    fs::remove_file(round_trip_path).unwrap();
}

#[test]
fn v4_golden_project_migrates_to_current_and_round_trips() {
    let raw: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/project-v4.virtual")).unwrap();
    assert_eq!(raw["version"], 4);
    assert_eq!(raw["project_id"], "11111111111111111111111111111111");
    assert!(raw.get("graph").is_none());
    assert!(raw.get("random_seeds").is_none());

    let project = load_project(fixture_path(V4_FIXTURE)).unwrap();
    assert_eq!(project.version, PROJECT_VERSION);
    assert_eq!(project.project_id, "11111111111111111111111111111111");
    assert_eq!(project.takes.len(), 1);
    assert_eq!(project.takes[0].take_id, "22222222222222222222222222222222");
    assert_eq!(project.takes[0].name, "V4 opening take");
    assert_eq!(project.takes[0].journal_file, "session-v4-opening.jsonl");
    assert_eq!(project.takes[0].created_unix_ms, 1_785_528_000_000);
    assert!(project.graph.is_some());
    assert!(project.random_seeds.is_empty());
    assert_eq!(project.decks[0].clips[2], Some("media/v4-take.mov".into()));
    assert_eq!(
        project.settings.master_effects.slots[0].package_id,
        "chromatic-split"
    );

    let round_trip_path = std::env::temp_dir().join(format!(
        "virtual-project-v4-golden-{}.virtual",
        std::process::id()
    ));
    save_project_atomic(&round_trip_path, &project).unwrap();
    let reloaded: ProjectFile = load_project(&round_trip_path).unwrap();
    assert_eq!(reloaded, project);
    fs::remove_file(round_trip_path).unwrap();
}

#[test]
fn v5_golden_project_migrates_to_v6_and_round_trips() {
    let mut source: ProjectFile =
        serde_json::from_str(include_str!("fixtures/project-v5.virtual")).unwrap();
    source.validate().unwrap();
    assert_eq!(source.version, 5);
    source.version = PROJECT_VERSION;
    assert_eq!(source.version, PROJECT_VERSION);
    // Loading also adopts the VIRTUAL format name and node kinds.
    source.format = virtual_io::PROJECT_FORMAT.to_owned();
    assert!(source.graph.as_mut().unwrap().upgrade_legacy_kinds());

    let project = load_project(fixture_path(V5_FIXTURE)).unwrap();
    assert!(
        project
            .graph
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .all(|node| node.kind.starts_with("virtual."))
    );
    assert_eq!(project, source);
    assert_eq!(project.project_id, "33333333333333333333333333333333");
    assert_eq!(project.takes[0].take_id, "44444444444444444444444444444444");
    assert_eq!(project.random_seeds.get("particles"), Some(&42));
    assert_eq!(project.random_seeds.get("show.primary"), Some(&8_675_309));
    assert_eq!(project.settings.theme.preset, "ultraviolet");
    assert_eq!(
        project.settings.midi_devices,
        vec!["v5-performance-controller"]
    );

    let graph = project
        .graph
        .as_ref()
        .expect("v5 fixture carries its graph");
    assert_eq!(graph.revision, GraphRevision(7));
    let plan = GraphCompiler::new(&builtin_registry(), CompileBudget::default())
        .compile(graph)
        .unwrap();
    assert_eq!(plan.nodes().len(), 11);
    assert_eq!(plan.edges().len(), 10);

    let round_trip_path = std::env::temp_dir().join(format!(
        "virtual-project-v5-golden-{}.virtual",
        std::process::id()
    ));
    save_project_atomic(&round_trip_path, &project).unwrap();
    let reloaded: ProjectFile = load_project(&round_trip_path).unwrap();
    assert_eq!(reloaded, project);
    fs::remove_file(round_trip_path).unwrap();
}

#[test]
fn v6_golden_project_preserves_packages_modulation_and_clock_rig() {
    let project = load_project(fixture_path("tests/fixtures/project-v6.virtual")).unwrap();
    assert_eq!(project.version, PROJECT_VERSION);
    let package = &project.decks[0].package;
    assert_eq!(package.package_id, "chromatic-split");
    assert!(!package.bypassed);
    assert_eq!(package.mix, 0.75);
    assert_eq!(package.parameters[0].id, "amount");
    assert_eq!(package.parameters[0].value, 0.025);
    let key = virtual_core::effect_parameter_key("chromatic-split", "amount");
    assert!(package.modulation[0].enabled);
    assert_eq!(package.modulation[0].source, 3);
    assert_eq!(package.modulation[0].parameter_key, key);
    assert_eq!(package.modulation[0].amount, -0.35);
    assert_eq!(
        project.midi_mappings[0].target,
        ControlTargetProject::DeckEffectParameter {
            deck: 0,
            parameter_key: key
        }
    );
    assert_eq!(
        project.settings.midi_clock.source,
        virtual_io::ClockSourceProject::MidiInput
    );
    assert_eq!(project.settings.midi_clock.input_device, "v6-clock-in");
    assert_eq!(project.settings.midi_clock.output_device, "v6-clock-out");
    assert!(project.settings.midi_clock.send);
    let plan = GraphCompiler::new(&builtin_registry(), CompileBudget::default())
        .compile(project.graph.as_ref().unwrap())
        .unwrap();
    assert_eq!(plan.nodes().len(), 11);
    let path = std::env::temp_dir().join(format!(
        "virtual-project-v6-golden-{}.virtual",
        std::process::id()
    ));
    save_project_atomic(&path, &project).unwrap();
    assert_eq!(load_project(&path).unwrap(), project);
    fs::remove_file(path).unwrap();
}

#[test]
fn v7_sequence_round_trips_and_v6_defaults_to_empty_arrangement() {
    let legacy = load_project(fixture_path("tests/fixtures/project-v6.virtual")).unwrap();
    assert!(legacy.sequence.clips.is_empty());
    let mut project = load_project(fixture_path("tests/fixtures/project-v7.virtual")).unwrap();
    assert_eq!(project.version, PROJECT_VERSION);
    assert_eq!(project.sequence.clips[0].source_in, 15);
    assert_eq!(project.sequence.markers[0].name, "Opening cue");
    assert_eq!(project.sequence.clips[0].link, 0);
    assert_eq!(project.sequence.clips.len(), 1);
    // Fields added after v7 default to an ordinary, fully editable arrangement.
    assert!(project.sequence.clips[0].enabled);
    assert!(
        project
            .sequence
            .tracks
            .iter()
            .all(|t| !t.locked && !t.muted)
    );
    assert_eq!(project.sequence.marked_range(), None);
    // The v7 clip named deck A slot 1; that file is now pool asset 1.
    assert_eq!(project.sequence.clips[0].asset, 1);
    assert_eq!(project.media.len(), 1);
    assert_eq!(
        project.media[0].path,
        project.decks[0].clips[0].clone().unwrap()
    );
    assert_eq!(project.media[0].name, "v6-a.mov");
    project.sequence.clips[0].link = 3;
    let path = std::env::temp_dir().join(format!(
        "virtual-v7-{}.virtual",
        virtual_io::new_project_id()
    ));
    save_project_atomic(&path, &project).unwrap();
    assert_eq!(load_project(&path).unwrap(), project);
    fs::remove_file(path).unwrap();
}

#[test]
fn v8_golden_project_routes_tracks_and_turns_linked_audio_into_audio_clips() {
    use virtual_core::sequence::AUDIO_TRACK_BASE;
    let raw: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/project-v8.virtual")).unwrap();
    assert_eq!(raw["version"], 8);
    assert_eq!(raw["sequence"]["clips"][1]["linked_audio"], true);
    assert!(raw["sequence"]["tracks"][0].get("deck").is_none());
    assert!(raw["sequence"].get("fps_denominator").is_none());
    let project = load_project(fixture_path("tests/fixtures/project-v8.virtual")).unwrap();
    assert_eq!(project.version, PROJECT_VERSION);
    let sequence = &project.sequence;
    // A whole rate, and V1–V4 keep playing through decks A–D.
    assert_eq!((sequence.fps, sequence.fps_denominator), (30, 1));
    let decks: Vec<_> = sequence.tracks.iter().map(|track| track.deck).collect();
    assert_eq!(decks, vec![Some(0), Some(1), Some(2), Some(3)]);
    assert!(sequence.tracks[1].locked && sequence.tracks[3].muted);
    assert_eq!(sequence.audio_tracks.len(), 4);
    // The flagged clip gained an audio clip on A3, cut and linked like its video.
    assert_eq!(sequence.clips.len(), 3);
    let (opening, video, audio) = (&sequence.clips[0], &sequence.clips[1], &sequence.clips[2]);
    assert_eq!(opening.link, 0);
    assert_eq!(audio.track, AUDIO_TRACK_BASE + 2);
    assert_ne!(video.link, 0);
    assert_eq!(audio.link, video.link);
    assert_eq!(
        (audio.asset, audio.start, audio.duration, audio.source_in),
        (video.asset, video.start, video.duration, video.source_in)
    );
    assert!(!audio.enabled && !audio.legacy_linked_audio && !video.legacy_linked_audio);
    assert_eq!(sequence.linked(video.id), vec![video.id, audio.id]);
    assert_eq!(sequence.marked_range(), Some((30, 200)));
    assert_eq!(project.media.len(), 2);
    assert!(project.other_sequences.is_empty());
    // Saved as the current version it reloads identically, without the old flag.
    let path = std::env::temp_dir().join(format!(
        "virtual-v8-{}.virtual",
        virtual_io::new_project_id()
    ));
    save_project_atomic(&path, &project).unwrap();
    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        written["sequence"]["clips"][1]
            .get("linked_audio")
            .is_none()
    );
    assert_eq!(written["sequence"]["tracks"][2]["deck"], 2);
    assert_eq!(load_project(&path).unwrap(), project);
    fs::remove_file(path).unwrap();
}

#[test]
fn v9_golden_project_loads_with_unity_audio_and_v10_round_trips() {
    let raw: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/project-v9.virtual")).unwrap();
    assert_eq!(raw["version"], 9);
    assert!(raw["sequence"]["clips"][0].get("gain_cb").is_none());
    let project = load_project(fixture_path("tests/fixtures/project-v9.virtual")).unwrap();
    assert_eq!(project.version, PROJECT_VERSION);
    // Audio fields added in version 10 read as unity gain, no fades, no solo.
    assert!(
        project
            .sequences()
            .flat_map(|sequence| &sequence.clips)
            .all(|clip| clip.gain_cb == 0 && clip.fade_in == 0 && clip.fade_out == 0)
    );
    assert!(
        project
            .sequence
            .audio_tracks
            .iter()
            .all(|t| !t.solo && t.gain_cb == 0)
    );
    // The active sequence is the second of two in bin order.
    assert_eq!(
        (project.other_sequences.len(), project.active_sequence),
        (1, 1)
    );
    let cut = &project.sequence;
    assert_eq!(cut.name, "Broadcast cut");
    let rate = cut.rate();
    assert_eq!((rate.numerator, rate.denominator), (30_000, 1001));
    assert_eq!(cut.timecode(1800), "00:01:00;02");
    // Five video tracks: V5 is unrouted and V4 shares deck A with V1.
    let decks: Vec<_> = cut.tracks.iter().map(|track| track.deck).collect();
    assert_eq!(decks, vec![Some(0), Some(1), Some(2), Some(0), None]);
    assert_eq!(cut.audio_tracks.len(), 2);
    assert_eq!(cut.playable_on_deck(0, 10).unwrap().name, "Title");
    // An L-cut pair stays linked although the two clips differ in length.
    let picture = cut
        .clips
        .iter()
        .find(|clip| clip.name == "Interview")
        .unwrap();
    let partners = cut.linked(picture.id);
    assert_eq!(partners.len(), 2);
    assert!(cut.clip(partners[1]).unwrap().duration > picture.duration);
    // A reversed half-speed clip, a ranged colour marker and a bin survive too.
    let cutaway = cut
        .clips
        .iter()
        .find(|clip| clip.name == "Cutaway")
        .unwrap();
    assert_eq!((cutaway.speed, cutaway.source_used()), (-50, 15));
    assert_eq!((cut.markers[0].duration, cut.markers[0].color), (90, 4));
    assert_eq!(project.media[1].bin, "Interviews");
    // Files written before those fields existed read as normal speed, no bin.
    assert_eq!(project.other_sequences[0].clips[0].speed, 100);
    assert_eq!(project.media[0].bin, "");
    assert_eq!(project.other_sequences[0].name, "Planned show");
    assert_eq!(project.other_sequences[0].fps_denominator, 1);
    // The current version keeps gain, fades, solo and track gain, and a
    // load and save rewrites nothing.
    let raw: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/project-v10.virtual")).unwrap();
    assert_eq!(raw["version"], 10);
    let project = load_project(fixture_path("tests/fixtures/project-v10.virtual")).unwrap();
    let sound = project
        .sequence
        .clips
        .iter()
        .find(|clip| virtual_core::sequence::is_audio(clip.track))
        .unwrap();
    assert_eq!(
        (sound.gain_cb, sound.fade_in, sound.fade_out),
        (-45, 12, 24)
    );
    assert!(project.sequence.audio_tracks[1].solo);
    assert_eq!(project.sequence.audio_tracks[1].gain_cb, 30);
    let path = std::env::temp_dir().join(format!(
        "virtual-v10-{}.virtual",
        virtual_io::new_project_id()
    ));
    save_project_atomic(&path, &project).unwrap();
    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for key in ["sequence", "other_sequences", "active_sequence", "media"] {
        assert_eq!(written[key], raw[key], "{key} changed in a round trip");
    }
    assert_eq!(load_project(&path).unwrap(), project);
    // A file from a newer app is refused, not opened with data dropped.
    let mut newer = raw.clone();
    newer["version"] = serde_json::json!(PROJECT_VERSION + 1);
    newer["sequence"]["future_field"] = serde_json::json!({"kept": false});
    fs::write(&path, serde_json::to_vec(&newer).unwrap()).unwrap();
    assert!(matches!(
        load_project(&path),
        Err(virtual_io::ProjectError::UnsupportedVersion(version)) if version == PROJECT_VERSION + 1
    ));
    // A sequence that points at a missing track or asset is refused too.
    let mut broken = raw.clone();
    broken["other_sequences"][0]["clips"][0]["track"] = serde_json::json!(9);
    fs::write(&path, serde_json::to_vec(&broken).unwrap()).unwrap();
    assert!(load_project(&path).is_err());
    fs::remove_file(path).unwrap();
}
