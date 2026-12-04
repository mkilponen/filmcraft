//! Clip ▸ TouchDesigner…: modules on a grid. Each card is one module, and that module's
//! parameters sit under it. Drag a card to any cell. Cables choose which picture feeds which
//! module, so a video can pass through other modules before it reaches a second input. A small
//! preview loops the first selected clip through the graph as it is edited. The Clip card loops
//! that source, and the Out card loops the same moment after the chain's current settings.
//!
//! A piece keeps a stable id. Its parameters are stored as `td.l{id}.{param}` on the effect, so
//! they can be keyed later without the chain order having to stay put. An LFO or an envelope can
//! be assigned to one of those parameters. Its length is a note at the sequence tempo, and an
//! envelope's attack, decay and release are milliseconds inside that note.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use filmcraft_project::{EffectDef, EffectInstance, ItemId, ItemKind, Label, MediaClip, MediaRef, ParamKind, ParamValue, Project, ProjectItem, TrackKind};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// The editor's working copy. Nothing is written to the project until OK.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Draft {
    pub clips: Vec<u64>,
    pub links: Vec<DraftLink>,
    /// Picture cables. `from` is the clip (`0`), a module id, or a video input. `to` is a module id or Out.
    #[serde(default)]
    pub cables: Vec<filmcraft_project::effect::TdCable>,
    /// Video modules feeding a second image input.
    #[serde(default)]
    pub sources: Vec<filmcraft_project::effect::TdSource>,
    pub host: String,
    pub port: f64,
    /// Name of the setup loaded from the dialog, or the name the next Save will use.
    #[serde(default)]
    pub setup: String,
    #[serde(default)]
    pub clip_col: u16,
    #[serde(default)]
    pub clip_row: u16,
    #[serde(default)]
    pub out_col: u16,
    #[serde(default)]
    pub out_row: u16,
    /// Set once the cards have cells. A draft saved before that is seated in a row on open.
    #[serde(default)]
    pub laid_out: bool,
    /// A file to loop on the Clip card when this chain is not on a timeline clip yet.
    #[serde(default)]
    pub preview_path: String,
    #[serde(default)]
    pub preview_title: String,
    #[serde(default)]
    pub preview_info: Option<filmcraft_media::MediaInfo>,
    /// LFOs and envelopes assigned to module parameters.
    #[serde(default)]
    pub mods: Vec<filmcraft_project::effect::TdMod>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DraftLink {
    pub id: u32,
    pub module: u32,
    pub values: BTreeMap<String, ParamValue>,
    #[serde(default)]
    pub col: u16,
    #[serde(default)]
    pub row: u16,
    #[serde(default)]
    pub placed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaceNode {
    Clip,
    Out,
    Module(u32),
    Video(u32),
}

/// A cable the pointer is carrying. `FromOut` waits for an input. `ToIn` waits for an output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WireDrag {
    FromOut(u32, u8),
    ToIn(u32, u8),
}

struct PortHit {
    node: u32,
    slot: u8,
    rect: egui::Rect,
    center: egui::Pos2,
}

struct PortMap {
    outs: Vec<PortHit>,
    ins: Vec<PortHit>,
}

struct ColumnOp {
    remove: Option<usize>,
    remove_video: Option<u32>,
    /// The module whose type just changed to one with a second image input.
    spawn_for: Option<u32>,
    /// A card the pointer started dragging this pass.
    moving: Option<PlaceNode>,
    /// The cell under the pointer when a drag is released.
    drop_at: Option<(u16, u16)>,
    /// An empty cell that was clicked.
    place_at: Option<(u16, u16)>,
    /// A connector clicked or dragged this pass.
    arm: Option<WireDrag>,
    /// A connector that was clicked, before we know whether that click disconnects or pulls a cable.
    cut: Option<WireDrag>,
    ports: PortMap,
}

/// What Effect Controls and Properties show for the chain.
pub(crate) fn summary(e: &EffectInstance) -> String {
    let links = filmcraft_project::effect::chain_of(e);
    let names: Vec<String> = if links.is_empty() {
        let n = match e.param("process").map(|p| &p.value) {
            Some(ParamValue::Choice(n)) => *n,
            _ => 0,
        };
        filmcraft_project::effect::PROCESSES.get(n as usize).map(|s| crate::i18n::t(s).to_string()).into_iter().collect()
    } else {
        links.iter().filter_map(|l| filmcraft_project::effect::PROCESSES.get(l.module as usize).copied()).map(|s| crate::i18n::t(s).to_string()).collect()
    };
    if names.is_empty() { "TouchDesigner".to_string() } else { names.join(" → ") }
}

/// Open the editor for the selected video clips. The chain shown is the first clip's.
pub fn open(app: &mut FilmcraftApp) -> Result<Value, String> {
    let draft = load(app).ok_or_else(|| "select a video clip".to_string())?;
    app.ui.td_chain = Some(draft);
    app.dialog = Some(crate::Dialog::TouchDesigner);
    Ok(json!({"dialog": "touchDesigner"}))
}

/// Draw the editor. `false` means it has closed.
pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) -> bool {
    let Some(mut draft) = app.ui.td_chain.take() else { return false };
    let Some(def) = filmcraft_project::find_effect("touchdesigner") else {
        app.ui.status = "TouchDesigner effect is not available".to_string();
        return false;
    };
    let mut keep = true;
    let mut dismiss = false;
    let mut commit = false;
    let screen = ctx.content_rect().size();
    let wide = (screen.x - 24.0).max(0.0);
    let tall = (screen.y - 24.0).max(0.0);
    egui::Window::new(tl!("TouchDesigner"))
        .id(egui::Id::unique("TouchDesigner"))
        .open(&mut keep)
        .collapsible(false)
        .resizable(true)
        .default_size(egui::vec2(wide, tall))
        .min_size(egui::vec2(wide, tall))
        .max_size(egui::vec2(wide, tall))
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(crate::widgets::dialog_center(ctx))
        .show(ctx, |ui| {
            ui.set_min_size(egui::vec2(wide, tall - 36.0));
            let room = ui.available_height();
            editor(app, ui, def, &mut draft, room);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let cancel = ui.button(tl!("Cancel"));
                app.auto.add("tdChain.cancel", cancel.rect, "Cancel");
                if cancel.clicked() {
                    dismiss = true;
                }
                let ok = ui.button(tl!("OK"));
                app.auto.add("tdChain.ok", ok.rect, "OK");
                if ok.clicked() {
                    commit = true;
                }
            });
        });
    if dismiss || crate::widgets::escape_closes(ctx) {
        keep = false;
    }
    if commit {
        match app.session.execute("clip.touchDesigner", payload(&draft)) {
            Ok(_) => return false,
            Err(e) => {
                app.ui.status = e.to_string();
                app.ui.td_chain = Some(draft);
                return true;
            }
        }
    }
    if !keep {
        return false;
    }
    app.ui.td_chain = Some(draft);
    true
}

const PREVIEW_W: u32 = 200;
const PREVIEW_STEP: f64 = 1.0 / 12.0;

struct PreviewSample {
    item: filmcraft_project::ItemId,
    name: String,
    frame: i64,
    time: Tick,
    src_w: u32,
    src_h: u32,
    revision: u64,
    timeline: Tick,
    bpm: Option<f64>,
    /// Set when the picture comes from a file that is not in the open project yet.
    project: Option<Arc<Project>>,
}

fn preview_pane(app: &mut FilmcraftApp, ui: &mut egui::Ui, def: &EffectDef, draft: &Draft) {
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));
    ui.group(|ui| {
        ui.horizontal(|ui| {
            ui.label(tl!("Preview"));
            let now = ui.input(|i| i.time);
            let Some(sample) = loop_sample(app, ui.ctx(), draft, now) else {
                let waiting = if !draft.preview_path.is_empty() {
                    tl!("The picture appears once the file is ready.")
                } else if draft.clips.is_empty() {
                    tl!("The picture appears once this clip is on the timeline.")
                } else {
                    tl!("Select a video clip.")
                };
                ui.label(waiting);
                return;
            };
            let stamp = draft_stamp(draft);
            let mut source_key = crate::frames::FrameKey {
                target: crate::frames::Target::Item(sample.item),
                frame: sample.frame,
                size: PREVIEW_W,
                revision: sample.revision,
                draft: false,
            };
            let cached = app.frames.get(&source_key);
            if cached.is_none() {
                let scale = PREVIEW_W as f32 / sample.src_w.max(1) as f32;
                let project = sample.project.clone().unwrap_or_else(|| app.session.project.clone());
                app.frames.request(source_key, sample.time, scale, &project, 2);
            }
            let fitted = fit_size(sample.src_w, sample.src_h);
            let ctx = ui.ctx().clone();
            let pictures = source_pictures(app, draft, sample.time);
            source_key.revision ^= stamp ^ pictures_stamp(&pictures);
            let shown = cached.as_ref().map(|img| {
                upload_preview(
                    app,
                    &ctx,
                    "td-chain-preview",
                    source_key,
                    img,
                    &PreviewCook { def, draft, pictures: &pictures, timeline: sample.timeline, bpm: sample.bpm },
                )
            });
            paint_preview(ui, app, shown, fitted, &sample.name);
        });
    });
}

struct PreviewCook<'a> {
    def: &'a EffectDef,
    draft: &'a Draft,
    pictures: &'a [HeldPicture],
    timeline: Tick,
    bpm: Option<f64>,
}

fn upload_preview(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    name: &str,
    key: crate::frames::FrameKey,
    img: &crate::frames::Rgba,
    cook: &PreviewCook<'_>,
) -> egui::TextureId {
    if cook.draft.links.is_empty() {
        return app.texture_for(ctx, name, key, img);
    }
    let effect = effect_from_draft(cook.def, cook.draft);
    let held: Vec<HeldPicture> = cook.pictures.to_vec();
    app.texture_for_mapped(ctx, name, key, img, |img| {
        let views: Vec<filmcraft_render::CookPicture<'_>> =
            held.iter().map(|picture| filmcraft_render::CookPicture { node: picture.node, w: picture.w, h: picture.h, rgba: &picture.px }).collect();
        let px = filmcraft_render::cook_local_timed(&img.px, img.w, img.h, &effect, &views, cook.timeline, cook.bpm).unwrap_or_else(|| img.px.clone());
        crate::frames::Rgba { w: img.w, h: img.h, px }
    })
}

#[derive(Clone)]
struct HeldPicture {
    node: u32,
    w: usize,
    h: usize,
    px: Vec<u8>,
}

fn pictures_stamp(pictures: &[HeldPicture]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for picture in pictures {
        picture.node.hash(&mut hasher);
        picture.w.hash(&mut hasher);
        picture.h.hash(&mut hasher);
        picture.px.len().hash(&mut hasher);
    }
    hasher.finish()
}

fn source_pictures(app: &mut FilmcraftApp, draft: &Draft, time: Tick) -> Vec<HeldPicture> {
    let mut out = Vec::new();
    for source in &draft.sources {
        if source.item == 0 {
            continue;
        }
        let item = filmcraft_project::ItemId(source.item);
        let Some(pi) = app.session.project.item(item) else { continue };
        let (src_w, src_h) = match &pi.kind {
            filmcraft_project::ItemKind::Media(m) => m.info.video.as_ref().map(|video| (video.width, video.height)).unwrap_or((0, 0)),
            _ => continue,
        };
        if src_w == 0 || src_h == 0 {
            continue;
        }
        let rate = pi.frame_rate();
        let frame = rate.frame_at(time);
        let key =
            crate::frames::FrameKey { target: crate::frames::Target::Item(item), frame, size: PREVIEW_W, revision: app.item_revision(item), draft: false };
        if let Some(img) = app.frames.get(&key) {
            out.push(HeldPicture { node: source.id, w: img.w, h: img.h, px: img.px.clone() });
        } else {
            let scale = PREVIEW_W as f32 / src_w.max(1) as f32;
            let project = app.session.project.clone();
            app.frames.request(key, rate.tick_of(frame), scale, &project, 2);
        }
    }
    out
}

fn paint_preview(ui: &mut egui::Ui, app: &mut FilmcraftApp, texture: Option<egui::TextureId>, fitted: egui::Vec2, name: &str) {
    let (rect, response) = ui.allocate_exact_size(fitted, egui::Sense::hover());
    app.auto.add("tdChain.preview", response.rect, "Preview");
    ui.painter().rect_filled(rect, 2.0, egui::Color32::from_rgb(12, 14, 16));
    if let Some(id) = texture {
        ui.painter().image(id, rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
    }
    ui.add(egui::Label::new(name).truncate());
}

fn fit_size(w: u32, h: u32) -> egui::Vec2 {
    let max = egui::vec2(PREVIEW_W as f32, 112.0);
    let aspect = w.max(1) as f32 / h.max(1) as f32;
    if aspect >= max.x / max.y { egui::vec2(max.x, max.x / aspect) } else { egui::vec2(max.y * aspect, max.y) }
}

fn preview_sample(app: &FilmcraftApp, draft: &Draft, now: f64) -> Option<PreviewSample> {
    let (item, name, frame, time, src_w, src_h, timeline, bpm) = {
        let seq = app.session.active_sequence()?;
        let id = draft.clips.first().copied()?;
        let (_, it) = seq.find_item(filmcraft_project::ClipId(id))?;
        let stepped = stepped_loop(now, it.duration.seconds());
        let timeline = it.start + Tick::from_seconds_f64(stepped);
        let bpm = seq.settings.tempo_bpm.filter(|bpm| filmcraft_time::checked_tempo(*bpm).is_ok());
        let source = it.source_time_at(timeline);
        let item = it.item;
        let name = it.name.clone();
        let pi = app.session.project.item(item)?;
        let (src_w, src_h) = match &pi.kind {
            filmcraft_project::ItemKind::Media(m) => {
                let video = m.info.video.as_ref()?;
                (video.width, video.height)
            }
            filmcraft_project::ItemKind::Sequence(s) => (s.settings.width, s.settings.height),
            _ => return None,
        };
        let rate = pi.frame_rate();
        let frame = rate.frame_at(source);
        (item, name, frame, rate.tick_of(frame), src_w, src_h, timeline, bpm)
    };
    Some(PreviewSample { item, name, frame, time, src_w, src_h, revision: app.item_revision(item), timeline, bpm, project: None })
}

/// One clock for every looping picture: the playhead walks the clip, then starts again.
fn stepped_loop(now: f64, seconds: f64) -> f64 {
    let pos = if seconds > 1e-6 { now.rem_euclid(seconds) } else { 0.0 };
    (pos / PREVIEW_STEP).floor() * PREVIEW_STEP
}

fn loop_sample(app: &FilmcraftApp, ctx: &egui::Context, draft: &Draft, now: f64) -> Option<PreviewSample> {
    preview_sample(app, draft, now).or_else(|| file_sample(app, ctx, draft, now))
}

/// Ids sit above the generator's shelf and the media browser, so those caches stay apart.
const CARD_BASE: u64 = 1 << 46;
const CARD_CAP: usize = 32;

#[derive(Clone)]
struct CardShelf {
    ids: BTreeMap<String, u64>,
    project: Arc<Project>,
}

impl Default for CardShelf {
    fn default() -> Self {
        Self { ids: BTreeMap::new(), project: Arc::new(Project::default()) }
    }
}

fn file_sample(app: &FilmcraftApp, ctx: &egui::Context, draft: &Draft, now: f64) -> Option<PreviewSample> {
    if draft.preview_path.is_empty() {
        return None;
    }
    let info = draft.preview_info.as_ref()?;
    let (project, item, rate, width, height) = stage_file(ctx, &draft.preview_path, &draft.preview_title, info)?;
    let stepped = stepped_loop(now, info.duration.seconds());
    let source = Tick::from_seconds_f64(stepped);
    let last = info.duration.0.saturating_sub(1).max(0);
    let source = Tick(source.0.clamp(0, last));
    let frame = rate.frame_at(source);
    let bpm = app.session.active_sequence().and_then(|seq| seq.settings.tempo_bpm.filter(|bpm| filmcraft_time::checked_tempo(*bpm).is_ok()));
    let name = if draft.preview_title.is_empty() { draft.preview_path.clone() } else { draft.preview_title.clone() };
    Some(PreviewSample {
        item,
        name,
        frame,
        time: rate.tick_of(frame),
        src_w: width,
        src_h: height,
        revision: 0,
        timeline: source,
        bpm,
        project: Some(project),
    })
}

fn stage_file(
    ctx: &egui::Context,
    path: &str,
    title: &str,
    info: &filmcraft_media::MediaInfo,
) -> Option<(Arc<Project>, ItemId, filmcraft_time::FrameRate, u32, u32)> {
    let video = info.video.as_ref()?;
    let width = video.width.max(1);
    let height = video.height.max(1);
    let rate = video.frame_rate;
    let found = ctx.data_mut(|data| {
        let shelf = data.get_temp_mut_or_default::<CardShelf>(egui::Id::unique("td-card-shelf"));
        if let Some(id) = shelf.ids.get(path).copied() {
            return Some((shelf.project.clone(), ItemId(id)));
        }
        if shelf.ids.len() >= CARD_CAP {
            return None;
        }
        let id = CARD_BASE.saturating_add(shelf.ids.len() as u64);
        shelf.ids.insert(path.to_string(), id);
        let mut project = (*shelf.project).clone();
        project.items.insert(
            ItemId(id),
            ProjectItem {
                id: ItemId(id),
                name: title.to_string(),
                label: Label::Iris,
                custom_label_color: None,
                kind: ItemKind::Media(Box::new(MediaClip {
                    media: MediaRef::File { path: path.to_string() },
                    info: info.clone(),
                    interpret: Default::default(),
                    mark_in: None,
                    mark_out: None,
                    markers: Vec::new(),
                    offline: false,
                    proxy: None,
                    identity: None,
                })),
                metadata: Default::default(),
                created: 0,
                split: Default::default(),
            },
        );
        shelf.project = Arc::new(project);
        Some((shelf.project.clone(), ItemId(id)))
    })?;
    Some((found.0, found.1, rate, width, height))
}

/// The picture a Clip or Out card loops. Clip is the source. Out is that source through the chain.
fn card_picture(app: &mut FilmcraftApp, ui: &egui::Ui, def: &EffectDef, draft: &Draft, cooked: bool) -> Option<(egui::TextureId, f32, f32)> {
    let now = ui.input(|i| i.time);
    let sample = loop_sample(app, ui.ctx(), draft, now)?;
    let key = crate::frames::FrameKey {
        target: crate::frames::Target::Item(sample.item),
        frame: sample.frame,
        size: PREVIEW_W,
        revision: sample.revision,
        draft: false,
    };
    if app.frames.get(&key).is_none() {
        let scale = PREVIEW_W as f32 / sample.src_w.max(1) as f32;
        let project = sample.project.clone().unwrap_or_else(|| app.session.project.clone());
        app.frames.request(key, sample.time, scale, &project, 2);
    }
    let img = app.frames.get(&key)?;
    let ctx = ui.ctx().clone();
    let id = if cooked {
        let stamp = draft_stamp(draft);
        let pictures = source_pictures(app, draft, sample.time);
        let cooked_key = crate::frames::FrameKey { revision: key.revision ^ stamp ^ pictures_stamp(&pictures), ..key };
        upload_preview(app, &ctx, "td-card-out", cooked_key, &img, &PreviewCook { def, draft, pictures: &pictures, timeline: sample.timeline, bpm: sample.bpm })
    } else {
        app.texture_for(&ctx, "td-card-clip", key, &img)
    };
    Some((id, img.w as f32, img.h as f32))
}

/// Cover the card and let the painter clip whatever hangs past the edge.
fn cover_rect(area: egui::Rect, w: f32, h: f32) -> egui::Rect {
    let aspect = w.max(1.0) / h.max(1.0);
    let area_aspect = area.width().max(1.0) / area.height().max(1.0);
    let size = if aspect >= area_aspect { egui::vec2(area.height() * aspect, area.height()) } else { egui::vec2(area.width(), area.width() / aspect) };
    egui::Rect::from_center_size(area.center(), size)
}

fn effect_from_draft(def: &EffectDef, draft: &Draft) -> EffectInstance {
    let mut effect = def.instance();
    let links = td_links(draft);
    if let Some(param) = effect.param_mut("process")
        && let Some(first) = links.first()
    {
        param.value = ParamValue::Choice(first.module);
    }
    if let Some(param) = effect.param_mut(filmcraft_project::effect::CHAIN) {
        param.value = ParamValue::Text(filmcraft_project::effect::chain_json(&links));
    }
    if let Some(param) = effect.param_mut(filmcraft_project::effect::CABLES) {
        param.value = ParamValue::Text(filmcraft_project::effect::cables_json(&draft.cables));
    }
    if let Some(param) = effect.param_mut(filmcraft_project::effect::SOURCES) {
        param.value = ParamValue::Text(filmcraft_project::effect::sources_json(&draft.sources));
    }
    if let Some(param) = effect.param_mut(filmcraft_project::effect::GRID) {
        param.value = ParamValue::Text(filmcraft_project::effect::grid_json(&draft_grid(draft)));
    }
    if let Some(param) = effect.param_mut(filmcraft_project::effect::MODS) {
        param.value = ParamValue::Text(filmcraft_project::effect::mods_json(&draft.mods));
    }
    for link in &draft.links {
        for (key, value) in &link.values {
            effect.params.insert(filmcraft_project::effect::link_key(link.id, key), filmcraft_project::Param::new(value.clone()));
        }
    }
    effect
}

fn draft_stamp(draft: &Draft) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    payload(draft).to_string().hash(&mut hasher);
    hasher.finish()
}

const CELL_PAD: f32 = 14.0;
/// Room inside each card for the connector names, so they sit beside the controls.
const PORT_GUTTER: f32 = 72.0;
const CONTENT_W: f32 = 176.0;
const CELL_W: f32 = CONTENT_W + PORT_GUTTER * 2.0 + CELL_PAD * 2.0;
/// Clip and Out show the looping picture they refer to, with the label over it.
const END_CARD_H: f32 = 132.0;
const MIN_ROW: f32 = END_CARD_H + CELL_PAD * 2.0;
/// The module list scrolls inside this, and the row grows to hold it.
const MENU_H: f32 = 220.0;
const VIDEO_LIST_H: f32 = 140.0;

fn draw_chain(app: &mut FilmcraftApp, ui: &mut egui::Ui, def: &EffectDef, draft: &mut Draft, window_h: f32) {
    ensure_layout(draft);
    pin_ends(draft);
    tidy_cables(draft);
    let drag_id = ui.make_persistent_id("td-cable-drag");
    let move_id = ui.make_persistent_id("td-node-drag");
    let drag_at_start: Option<WireDrag> = ui.data(|d| d.get_temp(drag_id)).unwrap_or(None);
    let mut drag = drag_at_start;
    let mut moving: Option<PlaceNode> = ui.data(|d| d.get_temp(move_id)).unwrap_or(None);
    let mut op = ColumnOp {
        remove: None,
        remove_video: None,
        spawn_for: None,
        moving: None,
        drop_at: None,
        place_at: None,
        arm: None,
        cut: None,
        ports: PortMap { outs: Vec::new(), ins: Vec::new() },
    };
    let mut add_module = false;
    let mut add_video = false;
    let released = ui.input(|i| i.pointer.any_released());
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let (cols, _) = grid_span(draft);
    let view_w = ui.available_width().max(1.0);
    // `window_h` is the space left under the preset bar. Keep the preview, host and OK on screen.
    let view_h = (window_h - 230.0).max(240.0);
    let (section, _) = ui.allocate_exact_size(egui::vec2(view_w, view_h), egui::Sense::hover());
    ui.painter().rect_filled(section, 8.0, board_color(app.tokens.kind));
    let mut board = ui.new_child(egui::UiBuilder::new().max_rect(section.shrink(8.0)).id_salt("td-board"));
    board.set_clip_rect(board.clip_rect().intersect(section));
    let scroll_h = (board.available_height() - 36.0).max(120.0);
    egui::ScrollArea::both().id_salt("td-grid").max_width(board.available_width()).max_height(scroll_h).auto_shrink([false, false]).show(&mut board, |ui| {
        let geom = grid_geom(ui, def, draft);
        let rows = geom.rows();
        let grid = egui::vec2(cols as f32 * CELL_W, geom.total());
        let (area, _) = ui.allocate_exact_size(grid, egui::Sense::hover());
        paint_grid(ui.painter(), area, cols, &geom);
        if let (Some(_), Some(pos)) = (moving, pointer)
            && let Some((col, row)) = cell_at(area, pos, &geom)
        {
            let mark = cell_rect(area, col, row, &geom);
            ui.painter().rect_filled(mark, 4.0, egui::Color32::from_rgba_unmultiplied(176, 196, 214, 48));
        }
        let cell = |col: u16, row: u16| cell_rect(area, col, row, &geom);
        for row in 0..rows {
            for col in 0..cols {
                let col = u16::try_from(col).unwrap_or(0);
                let row = u16::try_from(row).unwrap_or(0);
                if node_at(draft, col, row).is_some() {
                    continue;
                }
                let rect = cell(col, row);
                let response = ui.interact(rect, ui.make_persistent_id(("td-empty", col, row)), egui::Sense::click());
                if response.hovered() {
                    ui.painter().rect_filled(rect.shrink(6.0), 4.0, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 18));
                }
                if response.clicked() {
                    op.place_at = Some((col, row));
                }
            }
        }
        {
            let slot = card_slot(cell(draft.clip_col, draft.clip_row), END_CARD_H);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(slot).id_salt("td-cell-clip"));
            end_card(&mut child, app, EndView { def, draft }, &mut op, "Clip", filmcraft_project::effect::CLIP_PORT, true);
        }
        for i in 0..draft.links.len() {
            let col = draft.links[i].col;
            let row = draft.links[i].row;
            let link_id = draft.links[i].id;
            let open_id = module_open_id(ui, link_id);
            let open = ui.data(|d| d.get_temp(open_id)).unwrap_or(false);
            let slot = card_slot(cell(col, row), module_card_height(def, draft.links[i].module, open));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(slot).id_salt(("td-cell", link_id)));
            column(&mut child, app, def, &mut draft.links[i], i, &mut op, open_id);
        }
        for i in 0..draft.sources.len() {
            let col = draft.sources[i].col;
            let row = draft.sources[i].row;
            let source_id = draft.sources[i].id;
            let open_id = video_open_id(ui, source_id);
            let open = ui.data(|d| d.get_temp(open_id)).unwrap_or(false);
            let slot = card_slot(cell(col, row), video_card_height(open));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(slot).id_salt(("td-cell-src", source_id)));
            source_card(&mut child, app, &mut draft.sources[i], &mut op, open_id);
        }
        {
            let slot = card_slot(cell(draft.out_col, draft.out_row), END_CARD_H);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(slot).id_salt("td-cell-out"));
            end_card(&mut child, app, EndView { def, draft }, &mut op, "Out", filmcraft_project::effect::OUT_PORT, false);
        }
        if let Some(node) = op.moving {
            moving = Some(node);
        }
        if released && let Some(pos) = pointer {
            op.drop_at = cell_at(area, pos, &geom);
        }
        if op.arm.is_none() {
            op.arm = resolve_port_click(draft, drag_at_start, op.cut);
        }
        drag = settle_wire(app, draft, drag_at_start, op.arm, released, pointer, &op.ports);
        if let Some(wire) = drag
            && let Some(pos) = pointer
        {
            paint_live_wire(ui.painter(), wire, pos, &op.ports);
        }
        paint_cables(ui.painter(), &draft.cables, &op.ports);
        paint_port_dots(ui.painter(), &op.ports);
    });
    board.horizontal(|ui| {
        let plus = ui.add_enabled(draft.links.len() < filmcraft_project::effect::MAX_LINKS, egui::Button::new("+"));
        app.auto.add("tdChain.add", plus.rect, "Add module");
        if plus.clicked() {
            add_module = true;
        }
        let video = ui.add_enabled(draft.sources.len() < filmcraft_project::effect::MAX_LINKS, egui::Button::new(tl!("Video")));
        app.auto.add("tdChain.addVideo", video.rect, "Add video");
        if video.clicked() {
            add_video = true;
        }
    });
    if draft.links.is_empty() {
        board.label(tl!("No modules. OK leaves the clip unprocessed."));
    }
    if released && moving.is_some() {
        drag = None;
    }
    if let Some((col, row)) = op.place_at {
        if drag.is_some() {
            drag = None;
        } else {
            add_module_at(app, def, draft, col, row);
        }
    }
    ui.data_mut(|d| d.insert_temp(drag_id, drag));
    if released
        && let Some(node) = moving.take()
        && let Some((col, row)) = op.drop_at
    {
        move_node(draft, node, col, row);
    }
    ui.data_mut(|d| d.insert_temp(move_id, moving));
    if let Some(i) = op.remove
        && i < draft.links.len()
    {
        let id = draft.links[i].id;
        draft.cables.retain(|cable| cable.from != id && cable.to != id);
        draft.links.remove(i);
    }
    if let Some(id) = op.remove_video {
        draft.cables.retain(|cable| cable.from != id && cable.to != id);
        draft.sources.retain(|source| source.id != id);
    }
    if let Some(id) = op.spawn_for {
        spawn_video(draft, id);
    }
    if add_module {
        add_module_card(app, def, draft);
    }
    if add_video {
        add_video_card(app, draft);
    }
    pin_ends(draft);
}

fn column(ui: &mut egui::Ui, app: &mut FilmcraftApp, def: &EffectDef, link: &mut DraftLink, index: usize, op: &mut ColumnOp, open_id: egui::Id) {
    let card = ui.max_rect().shrink(14.0);
    let family = filmcraft_project::effect::module_family(link.module);
    paint_card(ui, card, family.map(family_color), None);
    drag_card(ui, app, card, &format!("tdChain.{}.move", link.id), PlaceNode::Module(link.id), op);
    edge_ports(ui, app, op, card, link.id, filmcraft_project::effect::module_inputs(link.module), false);
    edge_ports(ui, app, op, card, link.id, filmcraft_project::effect::module_outputs(link.module), true);
    let inner = card_body(card);
    let mut body = ui.new_child(egui::UiBuilder::new().max_rect(inner).id_salt(("td-mod", link.id)));
    body.set_clip_rect(body.clip_rect().intersect(inner));
    body.style_mut().interaction.selectable_labels = false;
    body.horizontal(|ui| {
        drag_handle(ui, PlaceNode::Module(link.id), op);
        let remove = ui.button("×");
        app.auto.add(&format!("tdChain.{}.remove", link.id), remove.rect, "Remove");
        if remove.clicked() {
            op.remove = Some(index);
        }
        if let Some(family) = family {
            ui.colored_label(family_color(family), family.label());
        }
    });
    if module_picker(&mut body, app, link, open_id) {
        link.values = defaults(def, link.module);
        if filmcraft_project::effect::module_inputs(link.module).len() >= 2 {
            op.spawn_for = Some(link.id);
        }
    }
    let list_open = body.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    if !list_open {
        body.separator();
        edit_params(&mut body, app, def, link);
    }
}

/// The module button, then every module name in a vertical list directly under it.
fn module_picker(ui: &mut egui::Ui, app: &mut FilmcraftApp, link: &mut DraftLink, open_id: egui::Id) -> bool {
    let before = link.module;
    let name = filmcraft_project::effect::PROCESSES.get(link.module as usize).copied().unwrap_or("TouchDesigner");
    let mut open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    let mark = if open { "▴" } else { "▾" };
    let button = ui.add_sized([168.0, 22.0], egui::Button::new(format!("{}  {mark}", crate::i18n::t(name))).truncate());
    app.auto.add(&format!("tdChain.{}.module", link.id), button.rect, name);
    if button.clicked() {
        open = !open;
    }
    if open {
        let width = ui.available_width().max(168.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, MENU_H), egui::Sense::hover());
        // Cables are painted after the cards. The menu is on a higher layer, with its own fill,
        // so the list stays readable on top of the grid.
        let layer_id = egui::LayerId::new(egui::Order::Foreground, open_id);
        // A UiBuilder layer is not an Area. Without this, the pointer still belongs to the
        // window behind the list, and the scroll wheel never reaches the menu.
        ui.ctx().memory_mut(|mem| {
            mem.areas_mut()
                .set_state(layer_id, egui::AreaState { pivot_pos: Some(rect.min), size: Some(rect.size()), interactable: true, ..Default::default() });
        });
        let mut menu = ui.new_child(egui::UiBuilder::new().max_rect(rect).layer_id(layer_id).id_salt(("td-module-menu", link.id)));
        menu.painter().rect_filled(rect, 4.0, ui.visuals().window_fill);
        menu.painter().rect_stroke(rect, 4.0, ui.visuals().widgets.noninteractive.bg_stroke, egui::StrokeKind::Inside);
        egui::ScrollArea::vertical().id_salt(("td-chain-module-list", link.id)).max_height(MENU_H).show(&mut menu, |ui| {
            ui.set_min_width((width - 8.0).max(0.0));
            for family in filmcraft_project::effect::TdFamily::ALL {
                let modules: Vec<(usize, &str)> = filmcraft_project::effect::PROCESSES
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|(i, _)| filmcraft_project::effect::module_family(*i as u32) == Some(family))
                    .collect();
                if modules.is_empty() {
                    continue;
                }
                ui.colored_label(family_color(family), family.label());
                for (i, module) in modules {
                    let inputs = filmcraft_project::effect::module_inputs(i as u32).len();
                    let label = format!("{} ({inputs})", crate::i18n::t(module));
                    ui.horizontal(|ui| {
                        let (swatch, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().rect_filled(swatch, 2.0, family_color(family));
                        let row = ui.selectable_label(link.module == i as u32, &label);
                        app.auto.add(&format!("tdChain.{}.module.{i}", link.id), row.rect, &label);
                        if row.clicked() {
                            link.module = i as u32;
                            open = false;
                        }
                    });
                }
            }
        });
    }
    ui.data_mut(|d| d.insert_temp(open_id, open));
    link.module != before
}

fn edit_params(ui: &mut egui::Ui, app: &mut FilmcraftApp, def: &EffectDef, link: &mut DraftLink) {
    let Some(name) = filmcraft_project::effect::PROCESSES.get(link.module as usize).copied() else { return };
    let params: Vec<&filmcraft_project::ParamDef> = def.params.iter().filter(|p| p.group == Some(name)).collect();
    for pd in params {
        let value = link.values.entry(pd.id.to_string()).or_insert_with(|| pd.default.clone());
        if std::mem::discriminant(value) != std::mem::discriminant(&pd.default) {
            *value = pd.default.clone();
        }
        ui.label(crate::i18n::t(pd.label));
        edit_one(ui, app, pd, value, link.id);
        ui.add_space(4.0);
    }
}

fn edit_one(ui: &mut egui::Ui, app: &mut FilmcraftApp, pd: &filmcraft_project::ParamDef, value: &mut ParamValue, link: u32) {
    let id = format!("tdChain.{link}.{}", pd.id);
    match (&pd.kind, value) {
        (ParamKind::Float { min, max, unit, decimals, .. }, ParamValue::Float(v)) => {
            let speed = if min <= max { ((*max - *min) / 100.0).max(0.01) } else { 0.1 };
            let mut drag = crate::widgets::number_drag(v).speed(speed).max_decimals(*decimals as usize);
            if min <= max {
                drag = drag.range(*min..=*max);
            }
            if !unit.is_empty() {
                drag = drag.suffix(format!(" {unit}"));
            }
            let r = ui.add(drag);
            app.auto.add(&id, r.rect, pd.label);
        }
        (ParamKind::Bool, ParamValue::Bool(v)) => {
            let r = ui.checkbox(v, "");
            app.auto.add(&id, r.rect, pd.label);
        }
        (ParamKind::Choice(opts), ParamValue::Choice(v)) => {
            let current = opts.get(*v as usize).copied().unwrap_or("");
            let combo =
                craft_ui::ComboBox::from_id_salt(("td-chain-choice", link, pd.id)).selected_text(crate::i18n::t(current)).width(160.0).show_ui(ui, |ui| {
                    for (i, opt) in opts.iter().copied().enumerate() {
                        ui.selectable_value(v, i as u32, crate::i18n::t(opt));
                    }
                });
            app.auto.add(&id, combo.response.rect, pd.label);
        }
        (ParamKind::Color, ParamValue::Color(c)) => {
            let mut rgb = [c[0], c[1], c[2]];
            let r = ui.color_edit_button_rgb(&mut rgb);
            c[0] = rgb[0];
            c[1] = rgb[1];
            c[2] = rgb[2];
            app.auto.add(&id, r.rect, pd.label);
        }
        _ => {}
    }
}

/// A chain with one module and no timeline clip, for a preview that has not been laid yet.
pub fn blank_draft() -> Option<Draft> {
    let def = filmcraft_project::find_effect("touchdesigner")?;
    let links = vec![DraftLink { id: 1, module: 0, values: defaults(def, 0), col: 0, row: 0, placed: false }];
    let stored: Vec<filmcraft_project::effect::TdLink> = links
        .iter()
        .map(|link| filmcraft_project::effect::TdLink { id: link.id, module: link.module, col: link.col, row: link.row, placed: link.placed })
        .collect();
    Some(Draft {
        clips: Vec::new(),
        links,
        cables: filmcraft_project::effect::implicit_cables(&stored),
        sources: Vec::new(),
        host: filmcraft_project::effect::DEFAULT_HOST.to_string(),
        port: f64::from(filmcraft_project::effect::DEFAULT_PORT),
        setup: String::new(),
        clip_col: 0,
        clip_row: 0,
        out_col: 0,
        out_row: 0,
        laid_out: false,
        mods: Vec::new(),
        preview_path: String::new(),
        preview_title: String::new(),
        preview_info: None,
    })
}

/// The chain, its modulators, and the host, drawn into the current layout. The caller keeps `draft`.
pub fn embed(app: &mut FilmcraftApp, ui: &mut egui::Ui, draft: &mut Draft) {
    let Some(def) = filmcraft_project::find_effect("touchdesigner") else {
        ui.label(tl!("TouchDesigner effect is not available"));
        return;
    };
    // A set height: the generator sits in a scroll area, whose leftover height is not a window.
    editor(app, ui, def, draft, 480.0);
}

fn editor(app: &mut FilmcraftApp, ui: &mut egui::Ui, def: &EffectDef, draft: &mut Draft, chain_room: f32) {
    setup_bar(ui, app, draft);
    ui.add_space(4.0);
    ui.label(tl!("Drag a module to move it. Click an output or an input to pull a cable, then click the other end. Click a connected end to disconnect it. Click an empty cell to add a module."));
    if draft.clips.len() > 1 {
        let n = draft.clips.len();
        ui.label(tlf!("{n} clips", n));
    }
    ui.add_space(6.0);
    modulator_pane(app, ui, def, draft);
    ui.add_space(6.0);
    let chain_w = ui.available_width().max(1.0);
    ui.allocate_ui_with_layout(egui::vec2(chain_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_width(chain_w);
        draw_chain(app, ui, def, draft, chain_room);
        ui.add_space(6.0);
        preview_pane(app, ui, def, draft);
    });
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label(tl!("Host"));
        let host = ui.add(egui::TextEdit::singleline(&mut draft.host).desired_width(140.0));
        app.auto.add("tdChain.host", host.rect, "Host");
        ui.label(tl!("Port"));
        let port = ui.add(crate::widgets::number_drag(&mut draft.port).range(1.0..=65535.0).speed(1.0));
        app.auto.add("tdChain.port", port.rect, "Port");
    });
}

fn load(app: &FilmcraftApp) -> Option<Draft> {
    let seq = app.session.active_sequence()?;
    let mut clips = Vec::new();
    let mut source: Option<EffectInstance> = None;
    let mut when = Tick::ZERO;
    for id in &app.session.state.selection {
        let Some((track, it)) = seq.find_item(*id) else { continue };
        if seq.track(track).is_none_or(|tr| tr.kind != TrackKind::Video) {
            continue;
        }
        clips.push(id.0);
        if source.is_none() {
            when = effect_time(it, app.session.playhead());
            source = it.effects.iter().find(|e| e.effect == "touchdesigner").cloned();
        }
    }
    if clips.is_empty() {
        return None;
    }
    let def = filmcraft_project::find_effect("touchdesigner")?;
    let (links, host, port) = match &source {
        Some(e) => (links_from(e, when), host_of(e), port_of(e, when)),
        None => (
            vec![DraftLink { id: 1, module: 0, values: defaults(def, 0), col: 0, row: 0, placed: false }],
            filmcraft_project::effect::DEFAULT_HOST.to_string(),
            f64::from(filmcraft_project::effect::DEFAULT_PORT),
        ),
    };
    let stored_links: Vec<filmcraft_project::effect::TdLink> = links
        .iter()
        .map(|link| filmcraft_project::effect::TdLink { id: link.id, module: link.module, col: link.col, row: link.row, placed: link.placed })
        .collect();
    let sources = source.as_ref().map(filmcraft_project::effect::sources_of).unwrap_or_default();
    let cables = match &source {
        Some(e) => cables_from(e, &stored_links, &sources),
        None => filmcraft_project::effect::implicit_cables(&stored_links),
    };
    let grid = source.as_ref().map(filmcraft_project::effect::grid_of).unwrap_or_default();
    let laid_out = grid.placed || links.iter().any(|link| link.placed) || sources.iter().any(|source| source.placed);
    Some(Draft {
        clips,
        links,
        cables,
        sources,
        host,
        port,
        setup: String::new(),
        clip_col: grid.clip_col,
        clip_row: grid.clip_row,
        out_col: grid.out_col,
        out_row: grid.out_row,
        laid_out,
        mods: source.as_ref().map(|e| filmcraft_project::effect::sanitize_mods(&stored_links, &filmcraft_project::effect::mods_of(e))).unwrap_or_default(),
        preview_path: String::new(),
        preview_title: String::new(),
        preview_info: None,
    })
}

fn setup_bar(ui: &mut egui::Ui, app: &mut FilmcraftApp, draft: &mut Draft) {
    let names: Vec<String> = app.session.prefs.touchdesigner.setups.iter().map(|setup| setup.name.clone()).collect();
    let mut picked: Option<String> = None;
    let mut clear_name = false;
    let mut save = false;
    let mut reset = false;
    let mut delete = false;
    ui.horizontal(|ui| {
        ui.label(tl!("Preset"));
        let shown = if draft.setup.trim().is_empty() { tl!("None").to_string() } else { draft.setup.trim().to_string() };
        let combo = craft_ui::ComboBox::from_id_salt("td-setups").selected_text(shown).width(200.0).height(280.0).show_ui(ui, |ui| {
            if ui.selectable_label(draft.setup.trim().is_empty(), tl!("None")).clicked() {
                clear_name = true;
            }
            for name in &names {
                if ui.selectable_label(draft.setup.eq_ignore_ascii_case(name), name.as_str()).clicked() {
                    picked = Some(name.clone());
                }
            }
        });
        app.auto.add("tdChain.setup", combo.response.rect, "Preset");
        let name = ui.add(egui::TextEdit::singleline(&mut draft.setup).desired_width(160.0).hint_text(tl!("Name")));
        app.auto.add("tdChain.setup.name", name.rect, "Name");
        let save_button = ui.button(tl!("Save"));
        app.auto.add("tdChain.setup.save", save_button.rect, "Save");
        save = save_button.clicked();
        let reset_button = ui.button(tl!("Reset"));
        app.auto.add("tdChain.setup.reset", reset_button.rect, "Reset");
        reset = reset_button.clicked();
        let can_delete = names.iter().any(|n| n.eq_ignore_ascii_case(draft.setup.trim()));
        let delete_button = ui.add_enabled(can_delete, egui::Button::new(tl!("Delete")));
        app.auto.add("tdChain.setup.delete", delete_button.rect, "Delete");
        delete = delete_button.clicked();
    });
    if let Some(name) = picked {
        load_named(app, draft, &name);
    } else if clear_name {
        draft.setup.clear();
    }
    if save {
        save_current(app, draft);
    } else if reset {
        reset_choices(draft);
    } else if delete {
        delete_named(app, draft);
    }
}

fn load_named(app: &mut FilmcraftApp, draft: &mut Draft, name: &str) {
    let Some(setup) = app.session.prefs.touchdesigner.setups.iter().find(|setup| setup.name.eq_ignore_ascii_case(name)).cloned() else {
        app.ui.status = format!("no saved preset `{name}`");
        return;
    };
    match filmcraft_project::effect::prepare_setup(setup) {
        Ok(setup) => {
            let clips = std::mem::take(&mut draft.clips);
            apply_setup(draft, &setup);
            draft.clips = clips;
        }
        Err(error) => app.ui.status = error.to_string(),
    }
}

fn save_current(app: &mut FilmcraftApp, draft: &mut Draft) {
    let setup = filmcraft_project::effect::TdSetup {
        name: draft.setup.clone(),
        links: draft
            .links
            .iter()
            .map(|link| filmcraft_project::effect::TdSetupLink {
                id: link.id,
                module: link.module,
                values: link.values.clone(),
                col: link.col,
                row: link.row,
                placed: link.placed,
            })
            .collect(),
        cables: draft.cables.clone(),
        sources: draft.sources.clone(),
        grid: draft_grid(draft),
        host: draft.host.clone(),
        port: draft.port,
        mods: draft.mods.clone(),
    };
    let mut prefs = app.session.prefs.clone();
    match filmcraft_project::effect::store_setup(&mut prefs.touchdesigner.setups, setup) {
        Ok(()) => {
            let Some(name) = prefs.touchdesigner.setups.last().map(|setup| setup.name.clone()) else { return };
            match app.session.set_prefs(prefs) {
                Ok(()) => {
                    draft.setup = name.clone();
                    app.ui.status = tlf!("Saved preset “{name}”", name);
                }
                Err(error) => app.ui.status = format!("saving preferences: {error}"),
            }
        }
        Err(error) => app.ui.status = error.to_string(),
    }
}

fn delete_named(app: &mut FilmcraftApp, draft: &mut Draft) {
    let name = draft.setup.trim().to_string();
    if name.is_empty() {
        return;
    }
    let mut prefs = app.session.prefs.clone();
    if !filmcraft_project::effect::delete_setup(&mut prefs.touchdesigner.setups, &name) {
        app.ui.status = format!("no saved preset `{name}`");
        return;
    }
    match app.session.set_prefs(prefs) {
        Ok(()) => {
            draft.setup.clear();
            app.ui.status = tlf!("Deleted preset “{active}”", active = name);
        }
        Err(error) => app.ui.status = format!("saving preferences: {error}"),
    }
}

fn reset_choices(draft: &mut Draft) {
    let clips = std::mem::take(&mut draft.clips);
    apply_setup(draft, &filmcraft_project::effect::default_setup());
    draft.clips = clips;
}

fn apply_setup(draft: &mut Draft, setup: &filmcraft_project::effect::TdSetup) {
    draft.setup = setup.name.clone();
    draft.links = setup
        .links
        .iter()
        .map(|link| DraftLink { id: link.id, module: link.module, values: link.values.clone(), col: link.col, row: link.row, placed: link.placed })
        .collect();
    draft.cables = setup.cables.clone();
    draft.sources = setup.sources.clone();
    draft.clip_col = setup.grid.clip_col;
    draft.clip_row = setup.grid.clip_row;
    draft.out_col = setup.grid.out_col;
    draft.out_row = setup.grid.out_row;
    draft.laid_out = setup.grid.placed || draft.links.iter().any(|link| link.placed) || draft.sources.iter().any(|source| source.placed);
    draft.host = setup.host.clone();
    draft.port = setup.port;
    draft.mods = setup.mods.clone();
}

fn cables_from(
    e: &EffectInstance,
    links: &[filmcraft_project::effect::TdLink],
    sources: &[filmcraft_project::effect::TdSource],
) -> Vec<filmcraft_project::effect::TdCable> {
    match filmcraft_project::effect::cables_of(e) {
        None => filmcraft_project::effect::implicit_cables(links),
        Some(cables) => filmcraft_project::effect::sanitize_cables(links, sources, &cables),
    }
}

fn links_from(e: &EffectInstance, t: Tick) -> Vec<DraftLink> {
    let stored = filmcraft_project::effect::chain_of(e);
    if stored.is_empty() {
        let module = match e.param("process").map(|p| &p.value) {
            Some(ParamValue::Choice(n)) if filmcraft_project::effect::PROCESSES.get(*n as usize).is_some() => *n,
            _ => 0,
        };
        return vec![DraftLink { id: 1, module, values: values_from(e, 1, module, true, t), col: 0, row: 0, placed: false }];
    }
    stored
        .into_iter()
        .map(|l| DraftLink { values: values_from(e, l.id, l.module, false, t), id: l.id, module: l.module, col: l.col, row: l.row, placed: l.placed })
        .collect()
}

fn values_from(e: &EffectInstance, id: u32, module: u32, migrated: bool, t: Tick) -> BTreeMap<String, ParamValue> {
    let Some(def) = e.def() else { return BTreeMap::new() };
    let Some(name) = filmcraft_project::effect::PROCESSES.get(module as usize).copied() else { return BTreeMap::new() };
    let mut out = BTreeMap::new();
    for pd in def.params.iter().filter(|p| p.group == Some(name)) {
        let scoped = filmcraft_project::effect::link_key(id, pd.id);
        let value = if let Some(p) = e.param(&scoped) {
            p.value_at(t)
        } else if migrated {
            e.param(pd.id).map(|p| p.value_at(t)).unwrap_or_else(|| pd.default.clone())
        } else {
            pd.default.clone()
        };
        out.insert(pd.id.to_string(), value);
    }
    out
}

fn host_of(e: &EffectInstance) -> String {
    match e.param("host").map(|p| &p.value) {
        Some(ParamValue::Text(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => filmcraft_project::effect::DEFAULT_HOST.to_string(),
    }
}

fn port_of(e: &EffectInstance, t: Tick) -> f64 {
    let port = e.f64_at("port", t);
    if port.is_finite() && (1.0..=65535.0).contains(&port) { port } else { f64::from(filmcraft_project::effect::DEFAULT_PORT) }
}

fn defaults(def: &EffectDef, module: u32) -> BTreeMap<String, ParamValue> {
    let Some(name) = filmcraft_project::effect::PROCESSES.get(module as usize).copied() else { return BTreeMap::new() };
    def.params.iter().filter(|p| p.group == Some(name)).map(|p| (p.id.to_string(), p.default.clone())).collect()
}

fn fresh_id(links: &[DraftLink], sources: &[filmcraft_project::effect::TdSource]) -> Option<u32> {
    let mut id = links.iter().map(|l| l.id).chain(sources.iter().map(|s| s.id)).max().unwrap_or(0).saturating_add(1).max(1);
    for _ in 0..=filmcraft_project::effect::MAX_LINKS {
        if id != 0 && id != filmcraft_project::effect::OUT_PORT && links.iter().all(|l| l.id != id) && sources.iter().all(|s| s.id != id) {
            return Some(id);
        }
        id = id.saturating_add(1);
        if id == 0 {
            id = 1;
        }
    }
    None
}

fn effect_time(item: &filmcraft_project::TrackItem, at: Tick) -> Tick {
    let end = (item.end() - Tick(1)).max(item.start);
    item.effect_time_at(at.clamp(item.start, end))
}

pub(crate) fn payload(draft: &Draft) -> Value {
    let links: Vec<Value> = draft
        .links
        .iter()
        .map(|l| {
            let mut params = serde_json::Map::new();
            for (k, v) in &l.values {
                params.insert(k.clone(), param_json(v));
            }
            json!({"id": l.id, "module": l.module, "col": l.col, "row": l.row, "placed": l.placed, "params": Value::Object(params)})
        })
        .collect();
    let cables: Vec<Value> =
        draft.cables.iter().map(|cable| json!({"from": cable.from, "from_port": cable.from_port, "to": cable.to, "to_port": cable.to_port})).collect();
    let sources: Vec<Value> = draft
        .sources
        .iter()
        .map(|source| json!({"id": source.id, "item": source.item, "col": source.col, "row": source.row, "placed": source.placed}))
        .collect();
    let grid = draft_grid(draft);
    let mods = serde_json::to_value(&draft.mods).unwrap_or(Value::Array(Vec::new()));
    json!({"clips": draft.clips, "links": links, "cables": cables, "sources": sources, "grid": {"clip_col": grid.clip_col, "clip_row": grid.clip_row, "out_col": grid.out_col, "out_row": grid.out_row, "placed": grid.placed}, "mods": mods, "host": draft.host.trim(), "port": draft.port})
}

fn draft_grid(draft: &Draft) -> filmcraft_project::effect::TdGrid {
    filmcraft_project::effect::TdGrid {
        clip_col: draft.clip_col,
        clip_row: draft.clip_row,
        out_col: draft.out_col,
        out_row: draft.out_row,
        placed: draft.laid_out,
    }
}

struct EndView<'a> {
    def: &'a EffectDef,
    draft: &'a Draft,
}

fn end_card(ui: &mut egui::Ui, app: &mut FilmcraftApp, view: EndView<'_>, op: &mut ColumnOp, label: &str, id: u32, output: bool) {
    let card = ui.max_rect().shrink(14.0);
    let film = card_picture(app, ui, view.def, view.draft, !output);
    let on_film = film.is_some();
    paint_card(ui, card, None, film);
    if !output {
        drag_card(ui, app, card, "tdChain.out.move", PlaceNode::Out, op);
    }
    let y = card.center().y;
    let x = if output { card.right() } else { card.left() };
    place_port(ui, app, op, egui::pos2(x, y), PortSpec { node: id, slot: 0, name: label, output, label_below: false });
    let inner = card_body(card);
    let mut body = ui.new_child(egui::UiBuilder::new().max_rect(inner).id_salt(("td-end", id)));
    if output {
        body.vertical_centered(|ui| {
            ui.add_space((inner.height() * 0.35).max(0.0));
            end_label(ui, label, on_film);
        });
    } else {
        body.horizontal(|ui| {
            drag_handle(ui, PlaceNode::Out, op);
            end_label(ui, label, on_film);
        });
    }
}

fn end_label(ui: &mut egui::Ui, label: &str, on_film: bool) {
    let text = crate::i18n::t(label);
    if on_film {
        ui.label(egui::RichText::new(text).color(egui::Color32::WHITE));
    } else {
        ui.label(text);
    }
}

fn source_card(ui: &mut egui::Ui, app: &mut FilmcraftApp, source: &mut filmcraft_project::effect::TdSource, op: &mut ColumnOp, open_id: egui::Id) {
    let card = ui.max_rect().shrink(14.0);
    paint_card(ui, card, None, None);
    drag_card(ui, app, card, &format!("tdChain.source.{}.move", source.id), PlaceNode::Video(source.id), op);
    edge_ports(ui, app, op, card, source.id, &["Out"], true);
    let inner = card_body(card);
    let mut body = ui.new_child(egui::UiBuilder::new().max_rect(inner).id_salt(("td-src", source.id)));
    body.set_clip_rect(body.clip_rect().intersect(inner));
    body.style_mut().interaction.selectable_labels = false;
    body.horizontal(|ui| {
        drag_handle(ui, PlaceNode::Video(source.id), op);
        let remove = ui.button("×");
        app.auto.add(&format!("tdChain.source.{}.remove", source.id), remove.rect, "Remove");
        if remove.clicked() {
            op.remove_video = Some(source.id);
        }
        ui.label(tl!("Video"));
    });
    body.separator();
    video_picker(&mut body, app, source, open_id);
}

fn drag_card(ui: &mut egui::Ui, app: &mut FilmcraftApp, card: egui::Rect, auto_id: &str, node: PlaceNode, op: &mut ColumnOp) {
    let response = ui.interact(card, ui.make_persistent_id(("td-card-drag", auto_id)), egui::Sense::drag());
    app.auto.add(auto_id, response.rect, "Move");
    if response.drag_started() || response.dragged() {
        op.moving = Some(node);
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
}

fn drag_handle(ui: &mut egui::Ui, node: PlaceNode, op: &mut ColumnOp) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(22.0, 18.0), egui::Sense::drag());
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "⠿", egui::FontId::proportional(14.0), ui.visuals().text_color());
    if response.drag_started() || response.dragged() {
        op.moving = Some(node);
    }
}

fn card_body(card: egui::Rect) -> egui::Rect {
    card.shrink2(egui::vec2(PORT_GUTTER, 8.0))
}

fn edge_ports(ui: &mut egui::Ui, app: &mut FilmcraftApp, op: &mut ColumnOp, card: egui::Rect, node: u32, names: &[&str], output: bool) {
    for (index, name) in names.iter().copied().enumerate() {
        let slot = u8::try_from(index).unwrap_or(0);
        let y = edge_y(card, names.len(), index);
        let x = if output { card.right() } else { card.left() };
        place_port(ui, app, op, egui::pos2(x, y), PortSpec { node, slot, name, output, label_below: false });
    }
}

fn edge_y(card: egui::Rect, count: usize, index: usize) -> f32 {
    let n = count.max(1) as f32;
    card.top() + card.height() * (index as f32 + 1.0) / (n + 1.0)
}

struct PortSpec<'a> {
    node: u32,
    slot: u8,
    name: &'a str,
    output: bool,
    label_below: bool,
}

fn place_port(ui: &mut egui::Ui, app: &mut FilmcraftApp, op: &mut ColumnOp, center: egui::Pos2, spec: PortSpec<'_>) {
    let grab = if spec.output {
        egui::Rect::from_min_max(center + egui::vec2(-PORT_GUTTER, -14.0), center + egui::vec2(14.0, 14.0))
    } else {
        egui::Rect::from_min_max(center + egui::vec2(-14.0, -14.0), center + egui::vec2(PORT_GUTTER, 14.0))
    };
    let id = ui.make_persistent_id(("td-port", spec.node, spec.slot, spec.output));
    let response = ui.interact(grab, id, egui::Sense::click_and_drag()).on_hover_text(spec.name);
    paint_port_dot(ui.painter(), center, spec.output);
    let which = if spec.output { "out" } else { "in" };
    app.auto.add(&format!("tdChain.{}.{which}.{}", spec.node, spec.slot), response.rect, spec.name);
    let hit = PortHit { node: spec.node, slot: spec.slot, rect: grab, center };
    if spec.output {
        op.ports.outs.push(hit);
    } else {
        op.ports.ins.push(hit);
    }
    let end = if spec.output { WireDrag::FromOut(spec.node, spec.slot) } else { WireDrag::ToIn(spec.node, spec.slot) };
    if response.clicked() {
        op.cut = Some(end);
    } else if response.drag_started() {
        op.arm = Some(end);
    }
    let (anchor, pos) = if spec.label_below {
        (egui::Align2::LEFT_TOP, center + egui::vec2(10.0, 8.0))
    } else if spec.output {
        (egui::Align2::RIGHT_CENTER, center + egui::vec2(-12.0, 0.0))
    } else {
        (egui::Align2::LEFT_CENTER, center + egui::vec2(12.0, 0.0))
    };
    ui.painter().text(pos, anchor, crate::i18n::t(spec.name), egui::FontId::proportional(10.0), egui::Color32::from_rgb(176, 184, 190));
}

fn board_color(kind: crate::theme::ThemeKind) -> egui::Color32 {
    match kind {
        crate::theme::ThemeKind::Light => egui::Color32::from_rgb(214, 220, 226),
        crate::theme::ThemeKind::Medium => egui::Color32::from_rgb(38, 46, 54),
        crate::theme::ThemeKind::Dark => egui::Color32::from_rgb(16, 24, 32),
    }
}

fn family_color(family: filmcraft_project::effect::TdFamily) -> egui::Color32 {
    use filmcraft_project::effect::TdFamily;
    match family {
        TdFamily::Top => egui::Color32::from_rgb(176, 104, 214),
        TdFamily::Chop => egui::Color32::from_rgb(64, 186, 112),
        TdFamily::Sop => egui::Color32::from_rgb(72, 148, 224),
        TdFamily::Dat => egui::Color32::from_rgb(214, 176, 64),
        TdFamily::Mat => egui::Color32::from_rgb(206, 122, 78),
    }
}

fn mix_toward(base: egui::Color32, accent: egui::Color32) -> egui::Color32 {
    let mix = |from: u8, to: u8| ((u16::from(from) * 4 + u16::from(to)) / 5) as u8;
    egui::Color32::from_rgb(mix(base.r(), accent.r()), mix(base.g(), accent.g()), mix(base.b(), accent.b()))
}

fn paint_card(ui: &egui::Ui, card: egui::Rect, accent: Option<egui::Color32>, film: Option<(egui::TextureId, f32, f32)>) {
    let fill = accent.map(|color| mix_toward(ui.visuals().extreme_bg_color, color)).unwrap_or(ui.visuals().extreme_bg_color);
    ui.painter().rect_filled(card, 6.0, fill);
    if let Some((id, w, h)) = film {
        let painter = ui.painter().with_clip_rect(card);
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        painter.image(id, cover_rect(card, w, h), uv, egui::Color32::WHITE);
        painter.rect_filled(card, 6.0, egui::Color32::from_rgba_unmultiplied(8, 10, 14, 120));
    }
    let stroke = accent.map(|color| egui::Stroke::new(2.0, color)).unwrap_or(ui.visuals().widgets.noninteractive.bg_stroke);
    ui.painter().rect_stroke(card, 6.0, stroke, egui::StrokeKind::Inside);
    if let Some(color) = accent {
        let bar = egui::Rect::from_min_size(card.min + egui::vec2(3.0, 3.0), egui::vec2((card.width() - 6.0).max(0.0), 4.0));
        ui.painter().rect_filled(bar, 2.0, color);
    }
}

fn paint_grid(painter: &egui::Painter, area: egui::Rect, cols: usize, geom: &GridGeom) {
    let stroke = egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 28));
    let bottom = area.top() + geom.total();
    for col in 0..=cols {
        let x = area.left() + col as f32 * CELL_W;
        painter.line_segment([egui::pos2(x, area.top()), egui::pos2(x, bottom)], stroke);
    }
    let mut y = area.top();
    for h in geom.heights.iter().chain(std::iter::once(&0.0)) {
        painter.line_segment([egui::pos2(area.left(), y), egui::pos2(area.right(), y)], stroke);
        y += h;
    }
}

fn paint_port_dot(painter: &egui::Painter, center: egui::Pos2, output: bool) {
    let fill = if output { egui::Color32::from_rgb(232, 164, 74) } else { egui::Color32::from_rgb(70, 190, 185) };
    painter.circle_filled(center, 7.0, fill);
    painter.circle_stroke(center, 7.0, egui::Stroke::new(1.5, egui::Color32::from_rgb(16, 22, 26)));
}

fn paint_port_dots(painter: &egui::Painter, ports: &PortMap) {
    for hit in &ports.ins {
        paint_port_dot(painter, hit.center, false);
    }
    for hit in &ports.outs {
        paint_port_dot(painter, hit.center, true);
    }
}

fn tidy_cables(draft: &mut Draft) {
    let links = td_links(draft);
    draft.cables = filmcraft_project::effect::sanitize_cables(&links, &draft.sources, &draft.cables);
}

fn video_picker(ui: &mut egui::Ui, app: &mut FilmcraftApp, source: &mut filmcraft_project::effect::TdSource, open_id: egui::Id) {
    let mut open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    let videos = imported_videos(app);
    let chosen = videos.iter().find(|(item, _)| *item == source.item).map(|(_, title)| title.clone());
    let title = chosen.unwrap_or_else(|| "Choose a video".to_string());
    let mark = if open { "▴" } else { "▾" };
    let button = ui.add_sized([168.0, 22.0], egui::Button::new(format!("{}  {mark}", crate::i18n::t(&title))).truncate());
    app.auto.add(&format!("tdChain.source.{}.pick", source.id), button.rect, &title);
    if button.clicked() {
        open = !open;
    }
    if videos.is_empty() {
        ui.label(tl!("No imported videos."));
    } else if open {
        egui::ScrollArea::vertical().id_salt(("td-videos", source.id)).max_height(VIDEO_LIST_H).show(ui, |ui| {
            for (item, name) in videos {
                let row = ui.selectable_label(source.item == item, name.as_str());
                app.auto.add(&format!("tdChain.source.{}.{}", source.id, item), row.rect, &name);
                if row.clicked() {
                    source.item = item;
                    open = false;
                }
            }
        });
    }
    ui.data_mut(|d| d.insert_temp(open_id, open));
}

fn imported_videos(app: &FilmcraftApp) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    collect_videos(&app.session.project.root, &app.session.project, 0, &mut out);
    out
}

fn collect_videos(bin: &filmcraft_project::Bin, project: &filmcraft_project::Project, depth: usize, out: &mut Vec<(u64, String)>) {
    if depth > 32 || out.len() >= 64 {
        return;
    }
    for child in &bin.children {
        if out.len() >= 64 {
            return;
        }
        match child {
            filmcraft_project::BinEntry::Item(id) => {
                let Some(item) = project.item(*id) else { continue };
                let filmcraft_project::ItemKind::Media(media) = &item.kind else { continue };
                if media.info.video.is_some() {
                    out.push((id.0, item.name.clone()));
                }
            }
            filmcraft_project::BinEntry::Bin(inner) => collect_videos(inner, project, depth.saturating_add(1), out),
        }
    }
}

fn td_links(draft: &Draft) -> Vec<filmcraft_project::effect::TdLink> {
    draft
        .links
        .iter()
        .map(|link| filmcraft_project::effect::TdLink { id: link.id, module: link.module, col: link.col, row: link.row, placed: link.placed })
        .collect()
}

struct GridGeom {
    heights: Vec<f32>,
}

impl GridGeom {
    fn rows(&self) -> usize {
        self.heights.len()
    }

    fn total(&self) -> f32 {
        self.heights.iter().sum()
    }

    fn row_h(&self, row: u16) -> f32 {
        self.heights.get(usize::from(row)).copied().unwrap_or(MIN_ROW)
    }
}

fn module_open_id(ui: &egui::Ui, id: u32) -> egui::Id {
    ui.make_persistent_id(("td-chain-module-open", id))
}

fn video_open_id(ui: &egui::Ui, id: u32) -> egui::Id {
    ui.make_persistent_id(("td-video-open", id))
}

/// One row is as tall as the tallest card in it. An empty row stays short enough to click.
fn grid_geom(ui: &egui::Ui, def: &EffectDef, draft: &Draft) -> GridGeom {
    let (_, rows) = grid_span(draft);
    let mut heights = vec![MIN_ROW; rows];
    grow_row(&mut heights, draft.clip_row, END_CARD_H);
    grow_row(&mut heights, draft.out_row, END_CARD_H);
    for link in &draft.links {
        let open = ui.data(|d| d.get_temp(module_open_id(ui, link.id))).unwrap_or(false);
        grow_row(&mut heights, link.row, module_card_height(def, link.module, open));
    }
    for source in &draft.sources {
        let open = ui.data(|d| d.get_temp(video_open_id(ui, source.id))).unwrap_or(false);
        grow_row(&mut heights, source.row, video_card_height(open));
    }
    GridGeom { heights }
}

fn grow_row(heights: &mut [f32], row: u16, card_h: f32) {
    let Some(slot) = heights.get_mut(usize::from(row)) else { return };
    *slot = slot.max(card_h + CELL_PAD * 2.0);
}

fn module_card_height(def: &EffectDef, module: u32, menu_open: bool) -> f32 {
    let name = filmcraft_project::effect::PROCESSES.get(module as usize).copied();
    let params = name.map(|name| def.params.iter().filter(|p| p.group == Some(name)).count()).unwrap_or(0);
    let mut content = 24.0 + 4.0 + 22.0;
    if menu_open {
        content += 4.0 + MENU_H;
    } else if params > 0 {
        content += 12.0 + params as f32 * 56.0;
    }
    let ports = filmcraft_project::effect::module_inputs(module).len().max(filmcraft_project::effect::module_outputs(module).len()).max(1);
    (content + 24.0).max(32.0 * (ports as f32 + 1.0))
}

fn video_card_height(list_open: bool) -> f32 {
    let mut content = 24.0 + 8.0 + 22.0;
    if list_open {
        content += 4.0 + VIDEO_LIST_H;
    }
    content + 24.0
}

fn card_slot(cell: egui::Rect, card_h: f32) -> egui::Rect {
    let h = (card_h + CELL_PAD * 2.0).min(cell.height()).max(0.0);
    egui::Rect::from_min_size(cell.min, egui::vec2(cell.width(), h))
}

fn grid_span(draft: &Draft) -> (usize, usize) {
    let mut col = draft.clip_col.max(draft.out_col);
    let mut row = draft.clip_row.max(draft.out_row);
    for link in &draft.links {
        col = col.max(link.col);
        row = row.max(link.row);
    }
    for source in &draft.sources {
        col = col.max(source.col);
        row = row.max(source.row);
    }
    let cols = usize::from(col).saturating_add(2).min(usize::from(filmcraft_project::effect::MAX_COLS));
    let rows = usize::from(row).saturating_add(2).min(usize::from(filmcraft_project::effect::MAX_ROWS));
    (cols.max(1), rows.max(1))
}

fn cell_rect(area: egui::Rect, col: u16, row: u16, geom: &GridGeom) -> egui::Rect {
    let y = geom.heights.iter().take(usize::from(row)).sum::<f32>();
    egui::Rect::from_min_size(area.min + egui::vec2(f32::from(col) * CELL_W, y), egui::vec2(CELL_W, geom.row_h(row)))
}

fn cell_at(area: egui::Rect, pos: egui::Pos2, geom: &GridGeom) -> Option<(u16, u16)> {
    if !area.contains(pos) {
        return None;
    }
    let col = ((pos.x - area.left()) / CELL_W).floor();
    if !(0.0..f32::from(filmcraft_project::effect::MAX_COLS)).contains(&col) {
        return None;
    }
    let mut y = area.top();
    let mut found = None;
    for (index, h) in geom.heights.iter().enumerate() {
        if pos.y >= y && pos.y < y + h {
            found = Some(index);
            break;
        }
        y += h;
    }
    let row = found.unwrap_or(geom.rows().saturating_sub(1));
    let col = u16::try_from(col as i64).unwrap_or(0);
    let row = u16::try_from(row).unwrap_or(0);
    Some((col.min(filmcraft_project::effect::MAX_COLS.saturating_sub(1)), row.min(filmcraft_project::effect::MAX_ROWS.saturating_sub(1))))
}

fn node_cell(draft: &Draft, node: PlaceNode) -> (u16, u16) {
    match node {
        PlaceNode::Clip => (draft.clip_col, draft.clip_row),
        PlaceNode::Out => (draft.out_col, draft.out_row),
        PlaceNode::Module(id) => draft.links.iter().find(|link| link.id == id).map(|link| (link.col, link.row)).unwrap_or((0, 0)),
        PlaceNode::Video(id) => draft.sources.iter().find(|source| source.id == id).map(|source| (source.col, source.row)).unwrap_or((0, 0)),
    }
}

fn set_node_cell(draft: &mut Draft, node: PlaceNode, col: u16, row: u16) {
    match node {
        PlaceNode::Clip => {
            draft.clip_col = col;
            draft.clip_row = row;
        }
        PlaceNode::Out => {
            draft.out_col = col;
            draft.out_row = row;
        }
        PlaceNode::Module(id) => {
            if let Some(link) = draft.links.iter_mut().find(|link| link.id == id) {
                link.col = col;
                link.row = row;
                link.placed = true;
            }
        }
        PlaceNode::Video(id) => {
            if let Some(source) = draft.sources.iter_mut().find(|source| source.id == id) {
                source.col = col;
                source.row = row;
                source.placed = true;
            }
        }
    }
}

fn node_at(draft: &Draft, col: u16, row: u16) -> Option<PlaceNode> {
    if draft.clip_col == col && draft.clip_row == row {
        return Some(PlaceNode::Clip);
    }
    if draft.out_col == col && draft.out_row == row {
        return Some(PlaceNode::Out);
    }
    if let Some(link) = draft.links.iter().find(|link| link.col == col && link.row == row) {
        return Some(PlaceNode::Module(link.id));
    }
    draft.sources.iter().find(|source| source.col == col && source.row == row).map(|source| PlaceNode::Video(source.id))
}

fn move_node(draft: &mut Draft, node: PlaceNode, col: u16, row: u16) {
    if matches!(node, PlaceNode::Clip) || corner(draft, col, row) {
        return;
    }
    let previous = node_cell(draft, node);
    if previous == (col, row) {
        return;
    }
    if let Some(other) = node_at(draft, col, row)
        && other != node
    {
        set_node_cell(draft, other, previous.0, previous.1);
    }
    set_node_cell(draft, node, col, row);
    draft.laid_out = true;
}

fn occupied(draft: &Draft) -> BTreeSet<(u16, u16)> {
    let mut cells = BTreeSet::new();
    cells.insert((draft.clip_col, draft.clip_row));
    cells.insert((draft.out_col, draft.out_row));
    for link in &draft.links {
        cells.insert((link.col, link.row));
    }
    for source in &draft.sources {
        cells.insert((source.col, source.row));
    }
    cells
}

fn first_free(draft: &Draft) -> Option<(u16, u16)> {
    let taken = occupied(draft);
    for row in 0..filmcraft_project::effect::MAX_ROWS {
        for col in 0..filmcraft_project::effect::MAX_COLS {
            if !taken.contains(&(col, row)) {
                return Some((col, row));
            }
        }
    }
    None
}

fn first_free_near(draft: &Draft, col: u16, row: u16) -> Option<(u16, u16)> {
    let taken = occupied(draft);
    let mut spots = vec![(col, row), (col.saturating_add(1), row), (col, row.saturating_add(1))];
    if col > 0 {
        spots.push((col - 1, row));
    }
    for (col, row) in spots {
        if col < filmcraft_project::effect::MAX_COLS && row < filmcraft_project::effect::MAX_ROWS && !taken.contains(&(col, row)) {
            return Some((col, row));
        }
    }
    first_free(draft)
}

fn corner(draft: &Draft, col: u16, row: u16) -> bool {
    col == draft.clip_col && row == draft.clip_row
}

/// Clip stays in the top-left cell. Out keeps the cell it was dragged to.
fn pin_ends(draft: &mut Draft) {
    draft.clip_col = 0;
    draft.clip_row = 0;
    evict(draft, 0, 0);
    if draft.out_col == draft.clip_col && draft.out_row == draft.clip_row {
        let Some((col, row)) = open_cell(draft) else { return };
        draft.out_col = col;
        draft.out_row = row;
    }
}

fn evict(draft: &mut Draft, col: u16, row: u16) {
    let squatting: Vec<PlaceNode> = draft
        .links
        .iter()
        .filter(|link| link.col == col && link.row == row)
        .map(|link| PlaceNode::Module(link.id))
        .chain(draft.sources.iter().filter(|source| source.col == col && source.row == row).map(|source| PlaceNode::Video(source.id)))
        .collect();
    for node in squatting {
        let Some((free_col, free_row)) = open_cell(draft) else { break };
        set_node_cell(draft, node, free_col, free_row);
    }
}

fn open_cell(draft: &Draft) -> Option<(u16, u16)> {
    let taken = occupied(draft);
    for row in 0..filmcraft_project::effect::MAX_ROWS {
        for col in 0..filmcraft_project::effect::MAX_COLS {
            if corner(draft, col, row) || taken.contains(&(col, row)) {
                continue;
            }
            return Some((col, row));
        }
    }
    None
}

/// A click on a free connector pulls a cable. A click on a connector that already has one drops that cable.
/// A click that finishes a cable already on the pointer is left for [`settle_wire`].
fn resolve_port_click(draft: &mut Draft, previous: Option<WireDrag>, clicked: Option<WireDrag>) -> Option<WireDrag> {
    let end = clicked?;
    if previous.is_some_and(|prev| wire_same(prev, end) || wire_join(prev, end).is_some()) {
        return Some(end);
    }
    if cable_on(draft, end) {
        disconnect_end(draft, end);
        return None;
    }
    Some(end)
}

fn cable_on(draft: &Draft, end: WireDrag) -> bool {
    match end {
        WireDrag::FromOut(node, slot) => draft.cables.iter().any(|cable| cable.from == node && cable.from_port == slot),
        WireDrag::ToIn(node, slot) => draft.cables.iter().any(|cable| cable.to == node && cable.to_port == slot),
    }
}

fn disconnect_end(draft: &mut Draft, end: WireDrag) {
    match end {
        WireDrag::FromOut(node, slot) => draft.cables.retain(|cable| !(cable.from == node && cable.from_port == slot)),
        WireDrag::ToIn(node, slot) => draft.cables.retain(|cable| !(cable.to == node && cable.to_port == slot)),
    }
}

fn settle_wire(
    app: &mut FilmcraftApp,
    draft: &mut Draft,
    previous: Option<WireDrag>,
    arm: Option<WireDrag>,
    released: bool,
    pointer: Option<egui::Pos2>,
    ports: &PortMap,
) -> Option<WireDrag> {
    if let Some(arm) = arm {
        return match previous {
            Some(prev) if wire_same(prev, arm) => None,
            Some(prev) if let Some((from, from_port, to, to_port)) = wire_join(prev, arm) => {
                connect_cable(app, draft, from, from_port, to, to_port);
                None
            }
            _ => Some(arm),
        };
    }
    let (Some(prev), Some(pos), true) = (previous, pointer, released) else { return previous };
    match prev {
        WireDrag::FromOut(from, from_port) => {
            if let Some((to, to_port)) = hit_port(&ports.ins, pos) {
                connect_cable(app, draft, from, from_port, to, to_port);
                None
            } else {
                Some(prev)
            }
        }
        WireDrag::ToIn(to, to_port) => {
            if let Some((from, from_port)) = hit_port(&ports.outs, pos) {
                connect_cable(app, draft, from, from_port, to, to_port);
                None
            } else {
                Some(prev)
            }
        }
    }
}

fn wire_same(left: WireDrag, right: WireDrag) -> bool {
    matches!(
        (left, right),
        (WireDrag::FromOut(a, b), WireDrag::FromOut(c, d)) | (WireDrag::ToIn(a, b), WireDrag::ToIn(c, d)) if a == c && b == d
    )
}

fn wire_join(left: WireDrag, right: WireDrag) -> Option<(u32, u8, u32, u8)> {
    match (left, right) {
        (WireDrag::FromOut(from, from_port), WireDrag::ToIn(to, to_port)) | (WireDrag::ToIn(to, to_port), WireDrag::FromOut(from, from_port)) => {
            Some((from, from_port, to, to_port))
        }
        _ => None,
    }
}

fn connect_cable(app: &mut FilmcraftApp, draft: &mut Draft, from: u32, from_port: u8, to: u32, to_port: u8) {
    if filmcraft_project::effect::cable_would_cycle(&draft.cables, from, to) {
        app.ui.status = "That cable would loop".to_string();
        return;
    }
    draft.cables.retain(|cable| !(cable.to == to && cable.to_port == to_port));
    draft.cables.push(filmcraft_project::effect::TdCable { from, from_port, to, to_port });
}

fn paint_live_wire(painter: &egui::Painter, wire: WireDrag, pos: egui::Pos2, ports: &PortMap) {
    let (from, to) = match wire {
        WireDrag::FromOut(node, slot) => {
            let Some(origin) = port_center(&ports.outs, node, slot) else { return };
            (origin, pos)
        }
        WireDrag::ToIn(node, slot) => {
            let Some(origin) = port_center(&ports.ins, node, slot) else { return };
            (pos, origin)
        }
    };
    paint_cable(painter, from, to);
}

fn add_module_at(app: &mut FilmcraftApp, def: &EffectDef, draft: &mut Draft, col: u16, row: u16) {
    if node_at(draft, col, row).is_some() || corner(draft, col, row) {
        return;
    }
    if draft.links.len() >= filmcraft_project::effect::MAX_LINKS {
        app.ui.status = "The grid is full".to_string();
        return;
    }
    let Some(id) = fresh_id(&draft.links, &draft.sources) else { return };
    draft.links.push(DraftLink { id, module: 0, values: defaults(def, 0), col, row, placed: true });
}

fn ensure_layout(draft: &mut Draft) {
    if draft.laid_out {
        return;
    }
    let any = draft.links.iter().any(|link| link.placed) || draft.sources.iter().any(|source| source.placed);
    if !any {
        draft.clip_col = 0;
        draft.clip_row = 0;
        for (i, link) in draft.links.iter_mut().enumerate() {
            link.col = u16::try_from(i.saturating_add(1)).unwrap_or(0).min(filmcraft_project::effect::MAX_COLS.saturating_sub(1));
            link.row = 0;
            link.placed = true;
        }
        draft.out_col = u16::try_from(draft.links.len().saturating_add(1)).unwrap_or(1).min(filmcraft_project::effect::MAX_COLS.saturating_sub(1));
        draft.out_row = 0;
    }
    let feeds: Vec<(u32, u32)> = draft
        .sources
        .iter()
        .filter(|source| !source.placed)
        .filter_map(|source| {
            let to = draft.cables.iter().find(|cable| cable.from == source.id).map(|cable| cable.to)?;
            Some((source.id, to))
        })
        .collect();
    for (id, to) in feeds {
        let near = draft.links.iter().find(|link| link.id == to).map(|link| (link.col, link.row.saturating_add(1)));
        let Some((col, row)) = near.and_then(|(col, row)| first_free_near(draft, col, row)).or_else(|| first_free(draft)) else { break };
        if let Some(source) = draft.sources.iter_mut().find(|source| source.id == id) {
            source.col = col;
            source.row = row;
            source.placed = true;
        }
    }
    let loose: Vec<u32> = draft.sources.iter().filter(|source| !source.placed).map(|source| source.id).collect();
    for id in loose {
        let Some((col, row)) = first_free(draft) else { break };
        if let Some(source) = draft.sources.iter_mut().find(|source| source.id == id) {
            source.col = col;
            source.row = row;
            source.placed = true;
        }
    }
    let multi: Vec<u32> = draft.links.iter().filter(|link| filmcraft_project::effect::module_inputs(link.module).len() >= 2).map(|link| link.id).collect();
    for id in multi {
        spawn_video(draft, id);
    }
    draft.laid_out = true;
}

fn add_module_card(app: &mut FilmcraftApp, def: &EffectDef, draft: &mut Draft) {
    if draft.links.len() >= filmcraft_project::effect::MAX_LINKS {
        return;
    }
    let Some((col, row)) = first_free(draft) else {
        app.ui.status = "The grid is full".to_string();
        return;
    };
    let Some(id) = fresh_id(&draft.links, &draft.sources) else { return };
    draft.links.push(DraftLink { id, module: 0, values: defaults(def, 0), col, row, placed: true });
}

fn add_video_card(app: &mut FilmcraftApp, draft: &mut Draft) {
    if draft.sources.len() >= filmcraft_project::effect::MAX_LINKS {
        return;
    }
    let Some((col, row)) = first_free(draft) else {
        app.ui.status = "The grid is full".to_string();
        return;
    };
    let Some(id) = fresh_id(&draft.links, &draft.sources) else { return };
    draft.sources.push(filmcraft_project::effect::TdSource { id, item: 0, col, row, placed: true });
}

fn spawn_video(draft: &mut Draft, link_id: u32) {
    if filmcraft_project::effect::incoming_at(&draft.cables, link_id, 1).is_some() {
        return;
    }
    let Some(link) = draft.links.iter().find(|link| link.id == link_id) else { return };
    if filmcraft_project::effect::module_inputs(link.module).len() < 2 || draft.sources.len() >= filmcraft_project::effect::MAX_LINKS {
        return;
    }
    let prefer = (link.col, link.row.saturating_add(1));
    let Some((col, row)) = first_free_near(draft, prefer.0, prefer.1) else { return };
    let Some(id) = fresh_id(&draft.links, &draft.sources) else { return };
    draft.sources.push(filmcraft_project::effect::TdSource { id, item: 0, col, row, placed: true });
    draft.cables.push(filmcraft_project::effect::TdCable::into_input(id, link_id, 1));
}

fn hit_port(ports: &[PortHit], pos: egui::Pos2) -> Option<(u32, u8)> {
    ports.iter().find(|hit| hit.rect.expand(8.0).contains(pos)).map(|hit| (hit.node, hit.slot))
}

fn port_center(ports: &[PortHit], node: u32, slot: u8) -> Option<egui::Pos2> {
    ports.iter().find(|hit| hit.node == node && hit.slot == slot).map(|hit| hit.center)
}

fn paint_cables(painter: &egui::Painter, cables: &[filmcraft_project::effect::TdCable], ports: &PortMap) {
    for cable in cables {
        let Some(from) = port_center(&ports.outs, cable.from, cable.from_port) else { continue };
        let Some(to) = port_center(&ports.ins, cable.to, cable.to_port) else { continue };
        paint_cable(painter, from, to);
    }
}

fn paint_cable(painter: &egui::Painter, from: egui::Pos2, to: egui::Pos2) {
    let dx = to.x - from.x;
    let dy = to.y - from.y;
    let (c1, c2) = if dx.abs() >= dy.abs() {
        let bend = (dx.abs() * 0.45).clamp(12.0, 72.0);
        let sign = if dx >= 0.0 { 1.0 } else { -1.0 };
        (egui::pos2(from.x + bend * sign, from.y), egui::pos2(to.x - bend * sign, to.y))
    } else {
        let bend = (dy.abs() * 0.45).clamp(12.0, 72.0);
        let sign = if dy >= 0.0 { 1.0 } else { -1.0 };
        (egui::pos2(from.x, from.y + bend * sign), egui::pos2(to.x, to.y - bend * sign))
    };
    let shape = egui::epaint::CubicBezierShape::from_points_stroke(
        [from, c1, c2, to],
        false,
        egui::Color32::TRANSPARENT,
        egui::Stroke::new(2.5, egui::Color32::from_rgb(70, 190, 185)),
    );
    painter.add(egui::Shape::CubicBezier(shape));
}

fn modulator_pane(app: &mut FilmcraftApp, ui: &mut egui::Ui, def: &EffectDef, draft: &mut Draft) {
    let links = td_links(draft);
    draft.mods = filmcraft_project::effect::sanitize_mods(&links, &draft.mods);
    let bpm = app.session.active_sequence().and_then(|seq| seq.settings.tempo_bpm).filter(|bpm| filmcraft_time::checked_tempo(*bpm).is_ok());
    let targets = float_targets(def, draft);
    let can_add = !targets.is_empty() && draft.mods.len() < filmcraft_project::effect::MAX_MODS;
    let mut add_lfo = false;
    let mut add_env = false;
    ui.group(|ui| {
        ui.horizontal(|ui| {
            ui.label(tl!("Modulators"));
            if bpm.is_none() {
                ui.weak(tl!("Set a timeline tempo"));
            }
            let lfo = ui.add_enabled(can_add, egui::Button::new(tl!("Add LFO")));
            app.auto.add("tdChain.mod.addLfo", lfo.rect, "Add LFO");
            add_lfo = lfo.clicked();
            let env = ui.add_enabled(can_add, egui::Button::new(tl!("Add Envelope")));
            app.auto.add("tdChain.mod.addEnvelope", env.rect, "Add Envelope");
            add_env = env.clicked();
        });
        ui.label(tl!("Assign an LFO or an envelope to a module parameter. The length is a note at the timeline tempo. Envelope stages are milliseconds."));
        let mut remove: Option<usize> = None;
        egui::ScrollArea::vertical().id_salt("td-mods").max_height(156.0).show(ui, |ui| {
            for index in 0..draft.mods.len() {
                if edit_mod(ui, app, draft, index, &targets, bpm) {
                    remove = Some(index);
                }
            }
        });
        if let Some(index) = remove {
            draft.mods.remove(index);
        }
    });
    if add_lfo {
        add_mod(app, draft, &targets, filmcraft_project::effect::TdModKind::Lfo);
    } else if add_env {
        add_mod(app, draft, &targets, filmcraft_project::effect::TdModKind::Envelope);
    }
}

fn add_mod(app: &mut FilmcraftApp, draft: &mut Draft, targets: &[(u32, String, String)], kind: filmcraft_project::effect::TdModKind) {
    let Some((link, param, _)) = targets.first() else {
        app.ui.status = "add a module first".to_string();
        return;
    };
    let Some(id) = fresh_mod_id(&draft.mods) else {
        app.ui.status = "too many modulators".to_string();
        return;
    };
    let made = match kind {
        filmcraft_project::effect::TdModKind::Lfo => filmcraft_project::effect::TdMod::lfo(id, *link, param.clone()),
        filmcraft_project::effect::TdModKind::Envelope => filmcraft_project::effect::TdMod::envelope(id, *link, param.clone()),
    };
    draft.mods.push(made);
}

fn fresh_mod_id(mods: &[filmcraft_project::effect::TdMod]) -> Option<u32> {
    let mut id = mods.iter().map(|m| m.id).max().unwrap_or(0).saturating_add(1).max(1);
    for _ in 0..=filmcraft_project::effect::MAX_MODS {
        if id != 0 && mods.iter().all(|m| m.id != id) {
            return Some(id);
        }
        id = id.saturating_add(1);
        if id == 0 {
            id = 1;
        }
    }
    None
}

fn float_targets(def: &EffectDef, draft: &Draft) -> Vec<(u32, String, String)> {
    let mut out = Vec::new();
    for link in &draft.links {
        let Some(module) = filmcraft_project::effect::PROCESSES.get(link.module as usize).copied() else { continue };
        for pd in def.params.iter().filter(|p| p.group == Some(module) && matches!(p.kind, ParamKind::Float { .. })) {
            let label = format!("{} {} · {}", crate::i18n::t(module), link.id, crate::i18n::t(pd.label));
            out.push((link.id, pd.id.to_string(), label));
        }
    }
    out
}

/// Draw one modulator. `true` means the row's remove button was pressed.
fn edit_mod(ui: &mut egui::Ui, app: &mut FilmcraftApp, draft: &mut Draft, index: usize, targets: &[(u32, String, String)], bpm: Option<f64>) -> bool {
    let Some(mut next) = draft.mods.get(index).cloned() else { return false };
    let mut remove = false;
    ui.separator();
    ui.horizontal(|ui| {
        let kind_label = match next.kind {
            filmcraft_project::effect::TdModKind::Lfo => tl!("LFO"),
            filmcraft_project::effect::TdModKind::Envelope => tl!("Envelope"),
        };
        let kind = craft_ui::ComboBox::from_id_salt(("td-mod-kind", next.id)).selected_text(kind_label).width(110.0).show_ui(ui, |ui| {
            ui.selectable_value(&mut next.kind, filmcraft_project::effect::TdModKind::Lfo, tl!("LFO"));
            ui.selectable_value(&mut next.kind, filmcraft_project::effect::TdModKind::Envelope, tl!("Envelope"));
        });
        app.auto.add(&format!("tdChain.mod.{}.kind", next.id), kind.response.rect, "Kind");
        let current = targets.iter().find(|(link, param, _)| *link == next.link && param == &next.param).map(|(_, _, label)| label.clone());
        let shown = current.unwrap_or_else(|| tl!("Assign").to_string());
        let target = craft_ui::ComboBox::from_id_salt(("td-mod-target", next.id)).selected_text(shown).width(220.0).show_ui(ui, |ui| {
            for (link, param, label) in targets {
                if ui.selectable_label(next.link == *link && next.param == *param, label).clicked() {
                    next.link = *link;
                    next.param.clone_from(param);
                }
            }
        });
        app.auto.add(&format!("tdChain.mod.{}.target", next.id), target.response.rect, "Assign");
        ui.label(tl!("Depth"));
        let depth = ui.add(crate::widgets::number_drag(&mut next.depth).range(0.0..=100.0).speed(1.0).suffix(" %"));
        app.auto.add(&format!("tdChain.mod.{}.depth", next.id), depth.rect, "Depth");
        let button = ui.button(tl!("Remove"));
        app.auto.add(&format!("tdChain.mod.{}.remove", next.id), button.rect, "Remove");
        remove = button.clicked();
    });
    ui.horizontal(|ui| {
        match next.kind {
            filmcraft_project::effect::TdModKind::Lfo => {
                ui.label(tl!("Wave"));
                let wave = filmcraft_project::effect::WAVES.get(next.wave as usize).copied().unwrap_or("Sine");
                let combo = craft_ui::ComboBox::from_id_salt(("td-mod-wave", next.id)).selected_text(crate::i18n::t(wave)).width(110.0).show_ui(ui, |ui| {
                    for (i, name) in filmcraft_project::effect::WAVES.iter().copied().enumerate() {
                        ui.selectable_value(&mut next.wave, i as u32, crate::i18n::t(name));
                    }
                });
                app.auto.add(&format!("tdChain.mod.{}.wave", next.id), combo.response.rect, "Wave");
                ui.label(tl!("Rate"));
            }
            filmcraft_project::effect::TdModKind::Envelope => {
                ui.label(tl!("Length"));
            }
        }
        let note = filmcraft_project::effect::NOTES.get(next.note as usize).copied().unwrap_or("1/4");
        let combo = craft_ui::ComboBox::from_id_salt(("td-mod-note", next.id)).selected_text(note).width(90.0).show_ui(ui, |ui| {
            for (i, name) in filmcraft_project::effect::NOTES.iter().copied().enumerate() {
                ui.selectable_value(&mut next.note, i as u32, name);
            }
        });
        app.auto.add(&format!("tdChain.mod.{}.note", next.id), combo.response.rect, "Length");
        note_readout(ui, next.note, bpm);
    });
    if next.kind == filmcraft_project::effect::TdModKind::Envelope {
        ui.horizontal(|ui| {
            stage(ui, app, &format!("tdChain.mod.{}.attack", next.id), tl!("Attack"), &mut next.attack_ms);
            stage(ui, app, &format!("tdChain.mod.{}.decay", next.id), tl!("Decay"), &mut next.decay_ms);
            ui.label(tl!("Sustain"));
            let sustain = ui.add(crate::widgets::number_drag(&mut next.sustain).range(0.0..=100.0).speed(1.0).suffix(" %"));
            app.auto.add(&format!("tdChain.mod.{}.sustain", next.id), sustain.rect, "Sustain");
            stage(ui, app, &format!("tdChain.mod.{}.release", next.id), tl!("Release"), &mut next.release_ms);
        });
        if let Some(ms) = bpm.and_then(|bpm| filmcraft_project::effect::note_ms(next.note, bpm)) {
            let stages = next.attack_ms + next.decay_ms + next.release_ms;
            if stages > ms + 0.5 {
                ui.weak(tl!("Stages are shortened to fit the note."));
            }
        }
    }
    if let Some(slot) = draft.mods.get_mut(index) {
        *slot = next;
    }
    remove
}

fn stage(ui: &mut egui::Ui, app: &mut FilmcraftApp, id: &str, label: &str, value: &mut f64) {
    ui.label(label);
    let drag = ui.add(crate::widgets::number_drag(value).range(0.0..=filmcraft_project::effect::MAX_STAGE_MS).speed(1.0).suffix(" ms"));
    app.auto.add(id, drag.rect, label);
}

fn note_readout(ui: &mut egui::Ui, note: u32, bpm: Option<f64>) {
    let Some(bpm) = bpm else {
        ui.weak(tl!("Set a timeline tempo"));
        return;
    };
    let Some(ms) = filmcraft_project::effect::note_ms(note, bpm) else { return };
    let ms = ms.round() as i64;
    let bpm = (bpm * 10.0).round() / 10.0;
    ui.weak(tlf!("{ms} ms at {bpm} BPM", ms, bpm));
}

#[cfg(test)]
mod tests {
    use super::{Draft, WireDrag, cable_on, cover_rect, disconnect_end, resolve_port_click, stepped_loop};

    fn draft(cables: Vec<(u32, u8, u32, u8)>) -> Draft {
        Draft {
            clips: vec![1],
            links: Vec::new(),
            cables: cables.into_iter().map(|(from, from_port, to, to_port)| filmcraft_project::effect::TdCable { from, from_port, to, to_port }).collect(),
            sources: Vec::new(),
            host: String::new(),
            port: 1.0,
            setup: String::new(),
            clip_col: 0,
            clip_row: 0,
            out_col: 1,
            out_row: 0,
            laid_out: true,
            mods: Vec::new(),
            preview_path: String::new(),
            preview_title: String::new(),
            preview_info: None,
        }
    }

    #[test]
    fn a_click_on_a_connected_end_drops_that_cable() {
        let mut graph = draft(vec![(1, 0, 2, 0), (1, 0, 3, 1), (4, 0, 5, 0)]);
        assert!(resolve_port_click(&mut graph, None, Some(WireDrag::ToIn(2, 0))).is_none());
        assert!(!cable_on(&graph, WireDrag::ToIn(2, 0)));
        assert!(cable_on(&graph, WireDrag::ToIn(3, 1)));
        assert!(resolve_port_click(&mut graph, None, Some(WireDrag::FromOut(1, 0))).is_none());
        assert!(!cable_on(&graph, WireDrag::FromOut(1, 0)));
        assert!(cable_on(&graph, WireDrag::ToIn(5, 0)));
        assert_eq!(resolve_port_click(&mut graph, None, Some(WireDrag::ToIn(9, 0))), Some(WireDrag::ToIn(9, 0)));
        assert_eq!(graph.cables.len(), 1);
        disconnect_end(&mut graph, WireDrag::ToIn(5, 0));
        assert!(graph.cables.is_empty());
    }

    #[test]
    fn a_click_that_finishes_a_pulled_cable_is_not_a_disconnect() {
        let mut graph = draft(vec![(4, 0, 2, 0)]);
        let end = Some(WireDrag::ToIn(2, 0));
        assert_eq!(resolve_port_click(&mut graph, Some(WireDrag::FromOut(1, 0)), end), end);
        assert!(cable_on(&graph, WireDrag::ToIn(2, 0)));
    }

    #[test]
    fn the_card_loops_inside_the_clip() {
        assert!((stepped_loop(0.0, 2.0)).abs() < 1e-9);
        assert!((stepped_loop(2.0, 2.0)).abs() < 1e-9);
        let mid = stepped_loop(2.1, 2.0);
        assert!(mid >= 0.0 && mid < 2.0);
        let steps = mid / super::PREVIEW_STEP;
        let frac = steps - steps.floor();
        assert!(frac < 1e-6);
    }

    #[test]
    fn a_wide_picture_covers_the_short_card() {
        let card = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(100.0, 50.0));
        let dest = cover_rect(card, 200.0, 50.0);
        assert!(dest.width() > card.width());
        assert!((dest.height() - card.height()).abs() < 0.1);
        assert!((dest.center().x - card.center().x).abs() < 0.1);
        assert!((dest.center().y - card.center().y).abs() < 0.1);
    }
}

fn param_json(v: &ParamValue) -> Value {
    match v {
        ParamValue::Float(x) => json!(x),
        ParamValue::Bool(b) => json!(b),
        ParamValue::Choice(c) => json!(c),
        ParamValue::Color(c) => json!([c[0], c[1], c[2], c[3]]),
        ParamValue::Text(s) => json!(s),
        _ => Value::Null,
    }
}
