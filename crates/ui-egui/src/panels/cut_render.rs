//! Clip ▸ Cut 10s and Render…: confirm, choose a folder, then render the selected clip as
//! 10-second pieces plus a shorter last piece. The timeline clip is not cut.
//!
//! Automation ids: `cutRender.folder`, `cutRender.path`, `cutRender.summary`, `cutRender.ok`,
//! `cutRender.cancel`.

use serde_json::json;

use crate::FilmcraftApp;
use crate::native_dialogs::FileDialog;
use filmcraft_time::TICKS_PER_SECOND;

#[derive(Clone)]
struct Draft {
    folder: String,
    clips: Vec<u64>,
    error: Option<String>,
}

fn draft_id() -> egui::Id {
    egui::Id::unique("cut-render-draft")
}

/// Open the confirm dialog for the clips selected now. Nothing is rendered until OK.
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<serde_json::Value, String> {
    let clips: Vec<u64> = app.session.state.selection.iter().map(|c| c.0).collect();
    if clips.is_empty() {
        return Err("select a clip".into());
    }
    ctx.data_mut(|m| m.insert_temp(draft_id(), Some(Draft { folder: String::new(), clips, error: None })));
    app.dialog = Some(crate::Dialog::CutAndRender);
    Ok(json!({"dialog": "cutAndRender"}))
}

/// Draw the dialog. `false` means it has closed.
pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) -> bool {
    let Some(Some(mut d)) = ctx.data(|m| m.get_temp::<Option<Draft>>(draft_id())) else {
        return false;
    };
    let mut close = false;
    let mut keep = true;
    let mut apply = false;
    let mut browse = false;
    let mut elems: Vec<(String, egui::Rect, String)> = Vec::new();
    let preview = filmcraft_engine::cut_render::preview(&app.session, &d.clips);
    egui::Window::new(tl!("Cut 10s and Render"))
        .id(egui::Id::unique("Cut 10s and Render"))
        .open(&mut keep)
        .collapsible(false)
        .resizable(false)
        .min_width(460.0)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(crate::widgets::dialog_center(ctx))
        .show(ctx, |ui| {
            ui.set_min_width(460.0);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.label(tl!(
                "Each selected clip is cut into 10-second pieces, plus a shorter last piece when the length is not a multiple of 10 seconds. The pieces are rendered into the folder you choose. The clip stays whole on the timeline."
            ));
            ui.add_space(8.0);
            match &preview {
                Ok(plan) => {
                    let text = piece_text(plan);
                    let r = ui.label(text.clone());
                    elems.push(("cutRender.summary".into(), r.rect, text));
                }
                Err(e) => {
                    let text = e.to_string();
                    let r = ui.label(egui::RichText::new(text.clone()).color(egui::Color32::from_rgb(0xc4, 0x50, 0x50)));
                    elems.push(("cutRender.summary".into(), r.rect, text));
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let shown = if d.folder.is_empty() { tl!("No folder chosen").to_string() } else { d.folder.clone() };
                let label_w = (ui.available_width() - 150.0).max(80.0);
                let label = ui.add_sized(egui::vec2(label_w, 18.0), egui::Label::new(shown.clone()).truncate());
                elems.push(("cutRender.path".into(), label.rect, shown));
                let can = FileDialog::Folder { at: Some(d.folder.clone()) }.available(&app.hooks);
                let r = ui.add_enabled(can, egui::Button::new(tl!("Choose Folder…")));
                elems.push(("cutRender.folder".into(), r.rect, "Choose Folder…".into()));
                if r.clicked() {
                    browse = true;
                }
            });
            if let Some(err) = &d.error {
                ui.add_space(6.0);
                ui.label(egui::RichText::new(err).color(egui::Color32::from_rgb(0xc4, 0x50, 0x50)));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let cancel = ui.button(tl!("Cancel"));
                elems.push(("cutRender.cancel".into(), cancel.rect, "Cancel".into()));
                if cancel.clicked() {
                    close = true;
                }
                let ready = preview.is_ok() && !d.folder.trim().is_empty();
                let ok = ui.add_enabled(ready, egui::Button::new(egui::RichText::new(tl!("OK")).color(egui::Color32::WHITE)).fill(app.tokens.accent));
                elems.push(("cutRender.ok".into(), ok.rect, "OK".into()));
                if ok.clicked() {
                    apply = true;
                }
            });
        });
    for (id, rect, label) in elems {
        app.auto.add(&id, rect, &label);
    }
    if !keep || crate::widgets::escape_closes(ctx) {
        close = true;
    }
    if browse && !close {
        let ctx = ctx.clone();
        app.pick_ui(FileDialog::Folder { at: Some(d.folder.clone()) }, move |_app, paths| {
            let Some(path) = paths.into_iter().next() else { return };
            let Some(Some(mut draft)) = ctx.data(|m| m.get_temp::<Option<Draft>>(draft_id())) else { return };
            draft.folder = path;
            draft.error = None;
            ctx.data_mut(|m| m.insert_temp(draft_id(), Some(draft)));
        });
    }
    if apply && !close {
        let folder = d.folder.clone();
        let clips = d.clips.clone();
        match app.session.execute("clip.cutAndRender", json!({"folder": folder, "clips": clips})) {
            Ok(v) => {
                let n = v["files"].as_array().map(Vec::len).unwrap_or(0);
                app.ui.status = tlf!("Rendering {n} pieces", n);
                close = true;
            }
            Err(e) => d.error = Some(e.to_string()),
        }
    }
    ctx.data_mut(|m| m.insert_temp(draft_id(), if close { None } else { Some(d) }));
    !close
}

fn piece_text(plan: &filmcraft_engine::cut_render::CutPreview) -> String {
    if plan.files <= 8 {
        let parts: Vec<String> = plan.durations.iter().copied().map(seconds_label).collect();
        if plan.clips > 1 { tlf!("{clips} clips: {pieces}", clips = plan.clips, pieces = parts.join(" + ")) } else { parts.join(" + ") }
    } else if plan.clips > 1 {
        tlf!("{clips} clips, {files} files", clips = plan.clips, files = plan.files)
    } else {
        tlf!("{files} files", files = plan.files)
    }
}

fn seconds_label(ticks: i64) -> String {
    if ticks <= 0 {
        return "0s".into();
    }
    let whole = ticks / TICKS_PER_SECOND;
    let frac = ticks % TICKS_PER_SECOND;
    if frac == 0 {
        format!("{whole}s")
    } else {
        let tenths = frac.saturating_mul(10) / TICKS_PER_SECOND;
        format!("{whole}.{tenths}s")
    }
}
