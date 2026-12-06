//! A/B source preparation cards and the actual composition monitor.
use super::{UiAction, UiState};
use virtual_media::{ClipAddress, ClipBank, CrossfadeBus, DeckId, DeckTransport, FourDeckMixer};

/// One Source monitor transport request, applied after the panel is drawn.
enum SourceControl {
    Toggle,
    Step(i64),
    Seek(f64),
    GoIn,
    GoOut,
    Mark(bool),
}

const SOURCE_HEIGHT: f32 = 145.0;

/// The Source monitor plays the selected pool asset on its own decoder.
fn draw_source(ui: &mut egui::Ui, state: &mut UiState) {
    let palette = state.theme.palette();
    let fps = state.sequence.fps;
    let editable = !state.session_editor.armed && !state.session_editor.playing;
    let selected = state.media_pool.selected;
    let audition = &mut state.audition;
    let asset = selected.and_then(|id| state.media_pool.get_mut(id));
    let movie = asset
        .as_deref()
        .and_then(crate::audition::SourceAudition::playable)
        .cloned();
    let mut control = None;
    ui.horizontal(|ui| {
        ui.strong(format!(
            "SOURCE · {}",
            asset.as_ref().map_or("Select media", |a| a.name.as_str())
        ));
        if audition.focused && movie.is_some() {
            ui.colored_label(palette.accent, "keys → Source")
                .on_hover_text("Space, J/K/L, arrows, I and O act on the source. Click the timeline or press Esc to return.");
        }
    });
    let size = egui::vec2(ui.available_width(), SOURCE_HEIGHT);
    // The auditioned frame when there is one; the poster until it arrives.
    let texture = audition
        .texture
        .as_ref()
        .filter(|_| movie.is_some())
        .or_else(|| asset.as_ref().and_then(|a| a.poster.as_ref()));
    if let Some(texture) = texture {
        ui.add(
            egui::Image::new((texture.id(), texture.size_vec2()))
                .fit_to_exact_size(size)
                .maintain_aspect_ratio(true),
        );
    } else {
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        ui.painter().rect_filled(rect, 0.0, egui::Color32::BLACK);
    }
    if let Some(error) = &audition.error {
        ui.colored_label(palette.danger, format!("Preview failed: {error}"));
    }
    let Some(asset) = asset else {
        ui.small("Select media in Project to audition it and mark its range");
        return;
    };
    if let Some(problem) = asset.problem() {
        ui.colored_label(palette.warning, format!("Media is {problem}"));
    } else if asset.poster_error.is_some() && movie.is_none() {
        ui.colored_label(
            palette.warning,
            "Poster unavailable · retry in Project media",
        );
    }
    if let Some(movie) = &movie {
        ui.horizontal(|ui| {
            if ui
                .button("|◀")
                .on_hover_text("Go to In (Shift+I)")
                .clicked()
            {
                control = Some(SourceControl::GoIn);
            }
            if ui
                .button("◀")
                .on_hover_text("Back one frame (Left)")
                .clicked()
            {
                control = Some(SourceControl::Step(-1));
            }
            if ui
                .button(if audition.playing { "Pause" } else { "Play" })
                .on_hover_text("Play the source on its own decoder (Space). J/K/L shuttle.")
                .clicked()
            {
                control = Some(SourceControl::Toggle);
            }
            if ui
                .button("▶")
                .on_hover_text("Forward one frame (Right)")
                .clicked()
            {
                control = Some(SourceControl::Step(1));
            }
            if ui
                .button("▶|")
                .on_hover_text("Go to Out (Shift+O)")
                .clicked()
            {
                control = Some(SourceControl::GoOut);
            }
            let rate = movie
                .frame_rate
                .filter(|rate| rate.numerator > 0 && rate.denominator > 0)
                .map_or(f64::from(fps), |rate| {
                    f64::from(rate.numerator) / f64::from(rate.denominator)
                });
            ui.monospace(virtual_core::sequence::timecode(
                audition.frame(movie, fps),
                rate.round().max(1.0) as u32,
            ))
            .on_hover_text("Source position in source frames");
            if audition.playing && audition.rate != 1.0 {
                ui.weak(format!("{:+.0}×", audition.rate));
            }
        });
        if let Some(length) = asset.duration().filter(|length| *length > 0.0) {
            let mut position = audition.position;
            ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(40.0);
            if ui
                .add(egui::Slider::new(&mut position, 0.0..=length).show_value(false))
                .on_hover_text("Scrub the source")
                .changed()
            {
                control = Some(SourceControl::Seek(position));
            }
        }
    }
    let still = asset.still();
    ui.add_enabled_ui(editable, |ui| {
        ui.horizontal(|ui| {
            if still {
                // A still has no source timeline; Out is how long it is held.
                let mut hold = asset.mark_out.unwrap_or(super::session::STILL_SECONDS);
                ui.label("Hold (s)");
                if ui
                    .add(
                        egui::DragValue::new(&mut hold)
                            .speed(0.1)
                            .range(0.04..=3600.0),
                    )
                    .on_hover_text("Length of the clip Insert and Overwrite place")
                    .changed()
                {
                    asset.mark_out = Some(hold);
                }
                return;
            }
            if movie.is_some() {
                if ui
                    .button("Mark In")
                    .on_hover_text("In at this frame (I)")
                    .clicked()
                {
                    control = Some(SourceControl::Mark(true));
                }
                if ui
                    .button("Mark Out")
                    .on_hover_text("Out after this frame (O)")
                    .clicked()
                {
                    control = Some(SourceControl::Mark(false));
                }
            }
            let length = asset.duration().unwrap_or(21_600.0);
            let (mut start, end) = asset.range();
            let mut end = end.unwrap_or(start);
            ui.label("In (s)");
            if ui
                .add(
                    egui::DragValue::new(&mut start)
                        .speed(0.1)
                        .range(0.0..=(length - 0.01).max(0.0)),
                )
                .changed()
            {
                asset.mark_in = start;
                // Keep the range non-empty when In passes Out.
                if asset.mark_out.is_some_and(|out| out <= start) {
                    asset.mark_out = None;
                }
            }
            ui.label("Out (s)");
            if ui
                .add(
                    egui::DragValue::new(&mut end)
                        .speed(0.1)
                        .range(0.0..=length),
                )
                .changed()
                && end > asset.mark_in
            {
                asset.mark_out = Some(end);
            }
            let (start, end) = asset.range();
            if let Some(end) = end {
                ui.weak(format!(
                    "{:.2} s{}",
                    end - start,
                    if asset.duration().is_none() {
                        " · unverified"
                    } else {
                        ""
                    }
                ));
            } else {
                ui.weak("Duration unknown · set Out");
            }
        });
    });
    if let Some(movie) = asset.movie.as_ref().filter(|_| !still) {
        ui.small(if movie.has_audio {
            "Isolated preview · live decks untouched · source audio is not played"
        } else {
            "Isolated preview · live decks untouched · no audio stream"
        });
    }
    let (start, end) = asset.range();
    let id = asset.id;
    if let (Some(control), Some(movie)) = (control, &movie) {
        audition.focused = true;
        match control {
            SourceControl::Toggle => audition.toggle(movie, fps),
            SourceControl::Step(frames) => audition.step(frames, movie, fps),
            SourceControl::Seek(seconds) => {
                audition.stop();
                audition.seek(seconds, movie, fps);
            }
            SourceControl::GoIn => {
                audition.stop();
                audition.seek(start, movie, fps);
            }
            SourceControl::GoOut => {
                audition.stop();
                audition.seek(end.unwrap_or(f64::MAX), movie, fps);
            }
            SourceControl::Mark(mark_in) => state.mark_source(id, mark_in),
        }
    }
}

/// Session Source is an isolated audition player; Program is the live composition.
pub(super) fn draw_session(ui: &mut egui::Ui, state: &mut UiState) {
    ui.columns(2, |columns| {
        let source = columns[0].group(|ui| draw_source(ui, state)).response.rect;
        // A click picks which monitor the transport keys drive.
        let pressed = columns[0].input(|input| {
            input
                .pointer
                .any_pressed()
                .then(|| input.pointer.interact_pos())
                .flatten()
        });
        if let Some(position) = pressed {
            state.audition.focused = source.contains(position);
        }
        if state.audition.focused && state.audition.active() {
            columns[0].painter().rect_stroke(
                source,
                2.0,
                (1.5, state.theme.palette().accent),
                egui::StrokeKind::Inside,
            );
        }
        columns[1].group(|ui| {
            // Armed, Program is the live mix. Otherwise it is an isolated
            // render of the sequence at the playhead.
            let live = state.session_editor.armed;
            ui.strong(if live {
                "PROGRAM · LIVE COMPOSITION"
            } else {
                "PROGRAM · SEQUENCE PREVIEW"
            });
            let size = egui::vec2(ui.available_width(), 145.0);
            let preview = state.sequence_preview.texture.as_ref().filter(|_| !live);
            if let Some(texture) = preview {
                ui.add(
                    egui::Image::new((texture.id(), texture.size_vec2()))
                        .fit_to_exact_size(size)
                        .maintain_aspect_ratio(true),
                );
            } else if let Some(texture) = state.program_texture.filter(|_| live) {
                let aspect =
                    state.composition_extent[0] as f32 / state.composition_extent[1].max(1) as f32;
                ui.add(
                    egui::Image::new((texture, egui::vec2(size.x, size.x / aspect)))
                        .fit_to_exact_size(size)
                        .maintain_aspect_ratio(true),
                );
            } else {
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                ui.painter().rect_filled(rect, 0.0, egui::Color32::BLACK);
            }
            ui.monospace(state.sequence.timecode(state.session_editor.frame));
            if live {
                ui.small("Live composition · the timeline is driving the decks");
            } else {
                if let Some(error) = &state.sequence_preview.error {
                    ui.colored_label(state.theme.palette().warning, error);
                }
                ui.small("Isolated render of the playhead frame · live decks untouched · current mixer look, without master effects or modulation");
            }
        });
    });
}

pub(super) fn draw(
    ui: &mut egui::Ui,
    state: &mut UiState,
    mixer: &mut FourDeckMixer,
    bank: &mut ClipBank,
    transports: &mut [DeckTransport; 4],
    actions: &mut Vec<UiAction>,
) {
    ui.columns(3, |columns| {
        for (column, bus, label) in [
            (0, CrossfadeBus::Left, "A · SOURCE"),
            (1, CrossfadeBus::Right, "B · SOURCE"),
        ] {
            let ui = &mut columns[column];
            ui.group(|ui| {
                ui.strong(label);
                let candidates: Vec<_> = DeckId::ALL
                    .into_iter()
                    .filter(|d| mixer.deck(*d).bus == bus)
                    .collect();
                let selected = mixer.selected();
                let deck = candidates
                    .iter()
                    .copied()
                    .find(|d| *d == selected)
                    .or_else(|| candidates.first().copied());
                if let Some(deck) = deck {
                    ui.horizontal(|ui| {
                        for candidate in &candidates {
                            if ui
                                .selectable_label(
                                    selected == *candidate,
                                    format!("Layer {}", candidate.label()),
                                )
                                .clicked()
                            {
                                mixer.select(*candidate);
                            }
                        }
                    });
                    let address = ClipAddress {
                        deck,
                        slot: bank.selected(deck),
                    };
                    let size = egui::vec2(ui.available_width().min(480.0), 115.0);
                    if let Some(texture) = state.thumbnail(address, bank.path(address)) {
                        ui.add(
                            egui::Image::new((texture.id(), texture.size_vec2()))
                                .fit_to_exact_size(size)
                                .maintain_aspect_ratio(true),
                        );
                    } else {
                        ui.allocate_space(size);
                    }
                    ui.small("Source poster · not an isolated live bus monitor");
                    let movie = bank.movie(address);
                    ui.label(movie.map_or("Select a source clip", |m| m.display_name.as_str()));
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(movie.is_some(), egui::Button::new("Launch selected"))
                            .clicked()
                        {
                            actions.push(UiAction::Launch(address));
                        }
                        let t = &mut transports[deck.index()];
                        if ui
                            .button(if t.playing {
                                "Pause layer"
                            } else {
                                "Play layer"
                            })
                            .clicked()
                        {
                            t.playing = !t.playing;
                        }
                    });
                    let mut playback = bank.playback(address).unwrap_or_default();
                    let before = playback;
                    ui.add_enabled_ui(!state.show_mode && movie.is_some(), |ui| {
                        ui.horizontal(|ui| {
                            ui.label("In s");
                            ui.add(
                                egui::DragValue::new(&mut playback.in_point)
                                    .speed(0.1)
                                    .range(0.0..=21_600.0),
                            );
                            let mut out = playback.out_point.unwrap_or_else(|| {
                                movie
                                    .and_then(|m| m.duration)
                                    .map_or(10.0, |d| d.as_seconds())
                            });
                            ui.label("Out s");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut out)
                                        .speed(0.1)
                                        .range(0.0..=21_600.0),
                                )
                                .changed()
                            {
                                playback.out_point = Some(out);
                            }
                        });
                    });
                    if playback != before {
                        bank.set_playback(address, playback);
                    }
                } else {
                    ui.weak("Assign a layer to this bus in its deck inspector.");
                }
                if ui
                    .button(if column == 0 { "Cut to A" } else { "Cut to B" })
                    .clicked()
                {
                    state.crossfader = column as f32;
                }
            });
        }
        columns[2].group(|ui| {
            ui.strong("PROGRAM · LIVE COMPOSITION");
            let width = ui.available_width().min(480.0);
            if let Some(texture) = state.program_texture {
                let aspect =
                    state.composition_extent[0] as f32 / state.composition_extent[1].max(1) as f32;
                ui.add(
                    egui::Image::new((texture, egui::vec2(width, width / aspect)))
                        .fit_to_exact_size(egui::vec2(width, width / aspect)),
                );
            }
            ui.small(format!(
                "{} × {} · output {}",
                state.composition_extent[0],
                state.composition_extent[1],
                if state.output_enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            ));
            ui.weak("Composition before output mapping / calibration overlays");
        });
    });
}
