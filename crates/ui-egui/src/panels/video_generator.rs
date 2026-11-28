//! Timeline right-click ▸ Video generator…: choose one folder that holds one audio file and more
//! than one video. The videos are laid across that song.
//!
//! Automation ids: `timelineVideoGenerator.folder`, `timelineVideoGenerator.ok`, `timelineVideoGenerator.cancel`,
//! `timelineVideoGenerator.song`, `timelineVideoGenerator.file.<n>`,
//! `timelineVideoGenerator.transition`, `timelineVideoGenerator.transition.<id>`, `timelineVideoGenerator.note`,
//! `timelineVideoGenerator.note.<sixteenth|eighth|quarter>`,
//! `timelineVideoGenerator.previewPlay`,
//! `timelineVideoGenerator.previewPause`, `timelineVideoGenerator.previewEnergy`,
//! `timelineVideoGenerator.previewWaveform`,
//! `timelineVideoGenerator.previewThresholdBass`, `timelineVideoGenerator.previewThresholdMids`,
//! `timelineVideoGenerator.previewThresholdTreble`, `timelineVideoGenerator.previewRelease`,
//! `timelineVideoGenerator.previewClick`, `timelineVideoGenerator.previewMusic`.

use serde_json::json;

use crate::FilmcraftApp;
use crate::native_dialogs::FileDialog;

#[derive(Clone, Debug, PartialEq)]
struct Row {
    path: String,
    name: String,
    on: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Draft {
    folder: String,
    files: Vec<Row>,
    /// Effect id, or empty for hard cuts.
    transition: String,
    /// `sixteenth`, `eighth` or `quarter`.
    note: String,
    /// Path of the song under the row. Empty when none is attached.
    audio: String,
    error: Option<String>,
}

fn draft_id() -> egui::Id {
    egui::Id::unique("timeline-video-generator-draft")
}

/// Open the dialog. Nothing is imported until OK.
pub fn open(ctx: &egui::Context) {
    ctx.data_mut(|m| {
        m.insert_temp(
            draft_id(),
            Some(Draft { folder: String::new(), files: Vec::new(), transition: String::new(), note: "quarter".into(), audio: String::new(), error: None }),
        )
    });
}

pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(Some(mut d)) = ctx.data(|m| m.get_temp::<Option<Draft>>(draft_id())) else {
        super::song_preview::dismiss(app, ctx);
        return;
    };
    let mut close = false;
    let mut apply = false;
    let mut browse = false;
    let mut elems: Vec<(String, egui::Rect, String)> = Vec::new();
    let tempo = app.session.active_sequence().and_then(|q| q.settings.tempo_bpm);
    let form_w = (ctx.viewport_rect().width() * 0.8).max(360.0);
    egui::Window::new(tl!("Video generator"))
        .id(egui::Id::unique("Video generator"))
        .collapsible(false)
        .resizable(false)
        .min_width(form_w)
        .max_width(form_w)
        .default_width(form_w)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(crate::widgets::dialog_center(ctx))
        .show(ctx, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            // The buttons stay on screen. The rest scrolls when the form is taller than the window.
            let body = (ctx.content_rect().height() - 96.0).max(280.0);
            egui::ScrollArea::vertical().id_salt("video-generator-body").max_height(body).show(ui, |ui| {
                if tempo.is_none() {
                    ui.label(tl!("Set a timeline tempo first."));
                }
                settings_row(ui, &mut d, &mut elems);
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let folder = if d.folder.is_empty() { tl!("No folder chosen").to_string() } else { d.folder.clone() };
                    let label_w = (ui.available_width() - 320.0).max(80.0);
                    ui.add_sized(egui::vec2(label_w, 18.0), egui::Label::new(folder).wrap_mode(egui::TextWrapMode::Truncate));
                    let can = FileDialog::Folder { at: Some(d.folder.clone()) }.available(&app.hooks);
                    let r = ui.add_enabled(can, egui::Button::new(tl!("Choose Folder…")));
                    elems.push(("timelineVideoGenerator.folder".into(), r.rect, "Choose Folder…".into()));
                    if r.clicked() {
                        browse = true;
                    }
                    ui.add_space(12.0);
                    let song = if d.audio.is_empty() { tl!("No song in this folder").to_string() } else { file_name(&d.audio) };
                    let song_label = ui.label(song.clone());
                    elems.push(("timelineVideoGenerator.song".into(), song_label.rect, song));
                });
                match super::song_preview::row(app, ui, &d.audio, &mut elems) {
                    super::song_preview::RowEvent::Failed(err) => d.error = Some(err),
                    super::song_preview::RowEvent::Started => d.error = None,
                    super::song_preview::RowEvent::Idle => {}
                }
                if !d.files.is_empty() {
                    egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                        for (i, row) in d.files.iter().enumerate() {
                            let r = ui.label(&row.name);
                            elems.push((format!("timelineVideoGenerator.file.{i}"), r.rect, row.name.clone()));
                        }
                    });
                }
                if let Some(err) = &d.error {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(err).color(egui::Color32::from_rgb(0xc4, 0x50, 0x50)));
                }
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let cancel = ui.button(tl!("Cancel"));
                elems.push(("timelineVideoGenerator.cancel".into(), cancel.rect, "Cancel".into()));
                if cancel.clicked() {
                    close = true;
                }
                let ready = tempo.is_some() && d.files.len() >= 2 && !d.audio.is_empty();
                let ok = ui.add_enabled(ready, egui::Button::new(egui::RichText::new(tl!("OK")).color(egui::Color32::WHITE)).fill(app.tokens.accent));
                elems.push(("timelineVideoGenerator.ok".into(), ok.rect, "OK".into()));
                if ok.clicked() {
                    apply = true;
                }
            });
        });
    for (id, r, l) in elems {
        app.auto.add(&id, r, &l);
    }
    if crate::widgets::escape_closes(ctx) {
        close = true;
    }
    if browse && !close {
        let folder = d.folder.clone();
        let ctx = ctx.clone();
        app.pick_ui(FileDialog::Folder { at: Some(folder) }, move |app, paths| {
            let Some(path) = paths.into_iter().next() else { return };
            let listed = app.session.execute("mediaBrowser.list", json!({"path": path, "fileTypes": "all"}));
            let Some(Some(mut draft)) = ctx.data(|m| m.get_temp::<Option<Draft>>(draft_id())) else { return };
            match listed {
                Ok(v) => {
                    let (videos, audios) = media_of(&v);
                    draft.folder = path;
                    draft.files = videos;
                    draft.audio = if audios.len() == 1 { audios[0].path.clone() } else { String::new() };
                    draft.error = folder_error(draft.files.len(), audios.len());
                }
                Err(e) => draft.error = Some(e.to_string()),
            }
            ctx.data_mut(|m| m.insert_temp(draft_id(), Some(draft)));
        });
    }
    if apply && !close {
        let paths: Vec<String> = d.files.iter().filter(|f| f.on).map(|f| f.path.clone()).collect();
        let mut params = json!({"paths": paths});
        let mut cut_on_thresholds = false;
        params["bin"] = json!(app.import_bin().0);
        if !d.audio.is_empty() || !d.transition.is_empty() {
            params["transitionNote"] = json!(d.note);
        }
        if !d.transition.is_empty() {
            params["transition"] = json!(d.transition);
        }
        if !d.audio.is_empty() {
            params["audio"] = json!(d.audio);
            params["sync"] = json!(true);
            let thresholds = [app.ui.preview_threshold_bass, app.ui.preview_threshold_mids, app.ui.preview_threshold_treble];
            let frame = app.session.sequence_rate().frame_duration().0;
            let bpm = app.session.active_sequence().and_then(|sequence| sequence.settings.tempo_bpm);
            let cuts = super::song_preview::region_cut_ticks(ctx, &d.audio, thresholds, app.ui.preview_release_ms, frame, bpm).unwrap_or_default();
            params["regionCuts"] = json!(cuts);
            cut_on_thresholds = true;
        }
        match app.session.execute("timeline.videoGenerator", params) {
            Ok(v) => {
                let n = v["clips"].as_array().map(Vec::len).unwrap_or(0);
                let transitions = v["transitions"].as_u64().unwrap_or(0);
                app.ui.status = if cut_on_thresholds {
                    tlf!("{n} clips cut on the marks", n = n)
                } else if transitions > 0 {
                    tlf!("{n} clips laid, one quarter note each, with {transitions} transitions", n = n, transitions = transitions)
                } else {
                    tlf!("{n} clips laid, one quarter note each", n = n)
                };
                close = true;
            }
            Err(e) => d.error = Some(e.to_string()),
        }
    }
    if close {
        super::song_preview::dismiss(app, ctx);
    }
    ctx.data_mut(|m| m.insert_temp(draft_id(), if close { None } else { Some(d) }));
}

const TRANSITION_IDS: &[&str] = &["", "cross_dissolve", "dip_to_black", "dip_to_white", "film_dissolve", "additive_dissolve", "wipe", "push", "slide"];

fn settings_row(ui: &mut egui::Ui, d: &mut Draft, elems: &mut Vec<(String, egui::Rect, String)>) {
    ui.horizontal(|ui| {
        ui.label(tl!("Transition"));
        let shown = transition_label(&d.transition);
        let combo = craft_ui::ComboBox::from_id_salt("video-generator-transition").width(180.0).selected_text(&shown).show_ui(ui, |ui| {
            for id in TRANSITION_IDS {
                let label = transition_label(id);
                let r = ui.selectable_label(d.transition == *id, &label);
                if r.clicked() {
                    d.transition = (*id).to_string();
                }
                let auto = if id.is_empty() { "timelineVideoGenerator.transition.none".to_string() } else { format!("timelineVideoGenerator.transition.{id}") };
                elems.push((auto, r.rect, label));
            }
            ui.min_rect()
        });
        elems.push(("timelineVideoGenerator.transition".into(), combo.response.rect, shown));
        ui.add_space(16.0);
        ui.label(tl!("Note"));
        let shown = note_label(&d.note);
        let combo = craft_ui::ComboBox::from_id_salt("video-generator-sync-note").width(130.0).selected_text(&shown).show_ui(ui, |ui| {
            for id in ["sixteenth", "eighth", "quarter"] {
                let label = note_label(id);
                let r = ui.selectable_label(d.note == id, &label);
                if r.clicked() {
                    d.note = id.to_string();
                }
                elems.push((format!("timelineVideoGenerator.note.{id}"), r.rect, label));
            }
            ui.min_rect()
        });
        elems.push(("timelineVideoGenerator.note".into(), combo.response.rect, shown));
    });
}

fn transition_label(id: &str) -> String {
    match id {
        "" => tl!("None"),
        "cross_dissolve" => tl!("Cross Dissolve"),
        "dip_to_black" => tl!("Dip to Black"),
        "dip_to_white" => tl!("Dip to White"),
        "film_dissolve" => tl!("Film Dissolve"),
        "additive_dissolve" => tl!("Additive Dissolve"),
        "wipe" => tl!("Wipe"),
        "push" => tl!("Push"),
        "slide" => tl!("Slide"),
        other => other,
    }
    .to_string()
}

fn note_label(id: &str) -> String {
    match id {
        "sixteenth" => tl!("16th note"),
        "eighth" => tl!("8th note"),
        "quarter" => tl!("Quarter note"),
        other => other,
    }
    .to_string()
}

fn media_of(listed: &serde_json::Value) -> (Vec<Row>, Vec<Row>) {
    let mut videos = Vec::new();
    let mut audios = Vec::new();
    if let Some(entries) = listed["entries"].as_array() {
        for entry in entries {
            if entry["isDir"] == true {
                continue;
            }
            let Some(path) = entry["path"].as_str() else { continue };
            let name = entry["name"].as_str().unwrap_or(path).to_string();
            let row = Row { path: path.to_string(), name, on: true };
            match entry["kind"].as_str() {
                Some("video") => videos.push(row),
                Some("audio") => audios.push(row),
                _ => {}
            }
        }
    }
    videos.sort_by_key(|row| row.name.to_lowercase());
    audios.sort_by_key(|row| row.name.to_lowercase());
    (videos, audios)
}

fn folder_error(videos: usize, audios: usize) -> Option<String> {
    if videos >= 2 && audios == 1 {
        None
    } else {
        Some(
            tlf!(
                "This folder has {videos} videos and {audios} audio files. It needs one audio file and more than one video.",
                videos = videos,
                audios = audios
            )
            .to_string(),
        )
    }
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().and_then(|name| name.to_str()).unwrap_or(path).to_string()
}
