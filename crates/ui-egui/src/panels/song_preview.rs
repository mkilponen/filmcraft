//! Preview track on the Video generator form. Play and pause read the song in the chosen folder
//! and play it on the audio output. A waveform of the whole song sits above the controls. While
//! it plays, a frequency analyser draws bass, mids, and treble. Each column is the average of
//! the bars in that region, and those are the same three regions the threshold sliders use.
//!
//! The analyser gain is the song's own peak, so the loudest of those three columns fills the
//! meter. Each column has a vertical threshold beside it, like a band on a multiband compressor.
//! Where bass, mids, or treble rise through that line, the waveform marks a cut. Each band has
//! its own release: how many milliseconds that band waits before another rise on the same band
//! counts. Each runs from 10 to 2000 and starts at 100. The release slider stands beside that
//! band's threshold, and both are vertical. A mark can be dragged. Double-click removes a mark, and
//! double-click on an empty part of the waveform adds one. A mark from bass, mids, or treble is
//! drawn in that slider's color, and a mark added by double-click is white. Dragging a mark
//! keeps its color. Those marks are the cuts the form makes. Submitting does not shuffle them.
//! Under the waveform, a clip row shows the videos OK will lay on the timeline. Each block runs
//! from one mark to the next. Each block shows a thumbnail of its video. A picture above the
//! clips plays the edit with the song: the frame under the playhead, and the same frame in that
//! block. A source shorter than that gap stops early. Moving, adding, or
//! removing a mark redraws the row. The song's start and end are the outer edges. A lock on a
//! block keeps that video. Recycle vids chooses a new video for every block that is not locked,
//! and the corner refresh does that for one block. A locked block's refresh does nothing.
//! While the form is open, Space plays or stops this preview and does not start the timeline.
//! Notes is a mode on the waveform. A click in the middle of a note halves it, so a quarter
//! becomes two eighths, an eighth two sixteenths, and so on down to a 32nd. A click in the outer
//! quarter of a note, beside the cut it shares with its neighbour, joins the two. The song's
//! start and end stay put, and a piece shorter than one frame is not made.
//! Align to is a brush. Its note length is 1/16 through 4 bars, and a bar is four beats. Dragging
//! across the waveform places a cut on every one of those notes under the stroke, and drops cuts
//! inside that stretch that do not sit on the grid. Cuts outside the stroke stay. The song's
//! start and end are not cuts, and two cuts stay at least one frame apart. The waveform sits on a dark ground, with the tempo
//! grid behind it, and a mark can sit only on a 16th note of that tempo. Playback plays a short
//! tick as it crosses a mark, and the band that caused the hit flashes that threshold's grip.
//! The green playback line can be dragged to move through the song. Click and
//! Music are separate volumes for that tick and the song.
//! The waveform is tall enough to read. Holding Option and scrolling zooms it toward the pointer.
//!
//! The whole file is read once, capped so a long song cannot allocate without bound
//! (`open_path` reads the file, then the decoded buffer is capped). The device callback only
//! copies samples. Closing the form, or choosing another song, stops the preview.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use egui::{Color32, Rect, Sense, pos2, vec2};
use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaRef, Project, ProjectItem};
use filmcraft_time::Tick;

use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::theme::Tokens;

const BANDS: usize = 24;
/// `open_path` reads the whole file. Larger than this is refused before the read.
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Decoded samples (all channels) stay under this, then the preview keeps a mono mix.
const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;
/// Same edges as the track-energy bands in `filmcraft-audio-dsp`.
const BASS_HZ: f32 = 200.0;
const TREBLE_HZ: f32 = 4_000.0;
/// Playback position on the preview. Green, so it stays apart from the cut marks.
const PLAYBACK: Color32 = Color32::from_rgb(0x3c, 0xdc, 0x6e);

/// What the play button did this frame.
pub enum RowEvent {
    Idle,
    Started,
    Failed(String),
}

#[derive(Clone)]
struct Preview {
    path: String,
    samples: Arc<Vec<f32>>,
    rate: u32,
    cursor: Arc<AtomicU64>,
    ended: Arc<AtomicBool>,
    playing: bool,
    bands: [f32; BANDS],
    /// The song has been read, or the read failed and should not be tried again until the path changes.
    analysed: bool,
    /// Multiplier that lifts the loudest bass, mid, or treble moment up to the top of the meter.
    gain: f32,
    /// One hop of the song: sample index, then raw bass, mid, and treble levels before `gain`.
    hops: Vec<(u64, [f32; 3])>,
    /// Min and max of each waveform column, in −1..1. Many columns, so the paint can pick one per pixel.
    wave: Vec<(f32, f32)>,
    /// Sample index of each cut currently shown, including marks the pointer has dragged.
    cuts: Vec<u64>,
    /// Which of bass, mids, and treble made each cut in `cuts`. All false means the user added it.
    cut_bands: Vec<[bool; 3]>,
    /// Threshold percents, each band's release in milliseconds, and the tempo, that produced
    /// `cuts`. `-1` until the first build. A drag keeps this, so the mark stays where it was put
    /// until a slider moves.
    cut_from: [i32; 7],
    /// Sample index of each kept hit, per band. Playback flashes that band's slider as it passes one.
    band_hits: [Vec<u64>; 3],
    /// Playhead sample already checked for a flash.
    seen: u64,
    /// egui time when each band last flashed. Non-finite means it has not flashed.
    flashed: [f64; 3],
    /// Index into `cuts` while a mark is being dragged.
    drag: Option<usize>,
    /// The green playback line is being dragged.
    scrub: bool,
    /// Clicks on the waveform split a note in half or join two notes, instead of seeking.
    note_edit: bool,
    /// Dragging the waveform places a cut on every note of `align_note`.
    align_paint: bool,
    /// Index into the TouchDesigner note list. A quarter note until the user picks another.
    align_note: u8,
    /// Sample where the current Align-to stroke began.
    align_from: Option<u64>,
    /// Left edge of the visible waveform, as a fraction of the song.
    view_origin: f32,
    /// Width of the visible waveform, as a fraction of the song. 1 shows the whole song.
    view_span: f32,
    /// The same cuts, shared with the audio callback that plays the tick.
    heard: Arc<Mutex<Vec<u64>>>,
    /// Music and click gains, shared with the audio callback. Each is 0..1.
    gains: Gains,
}

impl Preview {
    fn idle() -> Self {
        Self {
            path: String::new(),
            samples: Arc::new(Vec::new()),
            rate: 48_000,
            cursor: Arc::new(AtomicU64::new(0)),
            ended: Arc::new(AtomicBool::new(false)),
            playing: false,
            bands: [0.0; BANDS],
            analysed: false,
            gain: 1.0,
            hops: Vec::new(),
            wave: Vec::new(),
            cuts: Vec::new(),
            cut_bands: Vec::new(),
            cut_from: [-1; 7],
            band_hits: [Vec::new(), Vec::new(), Vec::new()],
            seen: 0,
            flashed: [f64::NEG_INFINITY; 3],
            drag: None,
            scrub: false,
            note_edit: false,
            align_paint: false,
            align_note: 2,
            align_from: None,
            view_origin: 0.0,
            view_span: 1.0,
            heard: Arc::new(Mutex::new(Vec::new())),
            gains: Gains::full(),
        }
    }

    fn view(&self) -> View {
        View { origin: self.view_origin, span: self.view_span }
    }
}

impl Default for Preview {
    fn default() -> Self {
        Self::idle()
    }
}

fn preview_id() -> egui::Id {
    egui::Id::unique("timeline-video-generator-preview")
}

/// Stop the preview and drop its samples. Does nothing when the form never started one, so a
/// closed form does not silence the timeline.
pub fn dismiss(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(mut preview) = ctx.data(|m| m.get_temp::<Preview>(preview_id())) else { return };
    if preview.playing {
        halt(app, &mut preview);
    }
    ctx.data_mut(|m| m.remove_temp::<Preview>(preview_id()));
}

/// One video the clip row may lay. `path` identifies the source list, so a new folder clears locks.
pub struct VideoSlot<'a> {
    pub name: &'a str,
    pub path: &'a str,
    /// Source length in ticks. Absent, or not positive, the clip fills the gap up to the next mark.
    pub ticks: Option<i64>,
    /// Probe of the file. Absent until the generator has read it. Used only to draw a picture.
    pub info: Option<&'a filmcraft_media::MediaInfo>,
}

/// Draw the preview under the song name. `path` is the song file, empty when the folder has none.
/// `videos` are the sources OK may lay. The clip row under the waveform follows the marks, and
/// each block can keep or replace its source.
pub fn row(app: &mut FilmcraftApp, ui: &mut egui::Ui, path: &str, elems: &mut Vec<(String, egui::Rect, String)>, videos: &[VideoSlot<'_>]) -> RowEvent {
    let mut preview = ui.ctx().data(|m| m.get_temp::<Preview>(preview_id())).unwrap_or_else(Preview::idle);
    let mut event = RowEvent::Idle;
    if let Some(err) = sync_song(app, &mut preview, path) {
        event = RowEvent::Failed(err);
    }
    if preview.playing && (preview.ended.load(Ordering::Relaxed) || app.playback.playing || app.source_playback.clock.playing) {
        // The timeline or the Source monitor took the output, or the song finished.
        let finished = preview.ended.load(Ordering::Relaxed);
        if finished {
            halt(app, &mut preview);
        } else {
            preview.playing = false;
        }
    }
    if preview.playing {
        let at = usize::try_from(preview.cursor.load(Ordering::Relaxed)).unwrap_or(0);
        let fresh = measured_bands(&preview, at);
        for (shown, next) in preview.bands.iter_mut().zip(fresh) {
            *shown = (*shown * 0.45 + next * 0.55).clamp(0.0, 1.0);
        }
    }
    publish_gains(&preview.gains, app.ui.preview_music_volume, app.ui.preview_click_volume);

    ui.add_space(8.0);
    let width = ui.available_width().max(1.0);
    let picture = if !videos.is_empty() && !preview.samples.is_empty() {
        let h = 180.0_f32;
        let w = (h * 16.0 / 9.0).min(width);
        let (row, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
        let rect = Rect::from_center_size(row.center(), vec2(w, h));
        elems.push(("timelineVideoGenerator.previewPicture".into(), rect, "Preview".into()));
        Some(rect)
    } else {
        None
    };
    let wave_h = (ui.ctx().viewport_rect().height() * 0.28).clamp(180.0, 360.0);
    let (wave, wave_resp) = ui.allocate_exact_size(vec2(width, wave_h), Sense::click_and_drag());
    elems.push(("timelineVideoGenerator.previewWaveform".into(), wave, "Waveform".into()));
    let frame = app.session.sequence_rate().frame_duration().0;
    let bpm = app.session.active_sequence().and_then(|sequence| sequence.settings.tempo_bpm);
    let thresholds = [app.ui.preview_threshold_bass, app.ui.preview_threshold_mids, app.ui.preview_threshold_treble];
    let release = [app.ui.preview_release_bass, app.ui.preview_release_mids, app.ui.preview_release_treble];
    refresh_cuts(&mut preview, thresholds, release, frame, bpm);
    let now = ui.input(|i| i.time);
    if preview.playing {
        note_flashes(&mut preview, now);
    } else {
        preview.seen = preview.cursor.load(Ordering::Relaxed);
    }
    let note_edit = preview.note_edit;
    let seek_playhead = if preview.align_paint {
        paint_align(&mut preview, &wave_resp, wave, frame, bpm);
        false
    } else {
        waveform_pointer(&mut preview, &wave_resp, wave, frame, bpm, note_edit)
    };
    if preview.drag.is_none() && !preview.scrub {
        waveform_zoom(ui, &wave_resp, wave, &mut preview);
    }
    paint_waveform(ui, wave, &preview, &app.tokens, bpm);
    paint_note_hover(ui, wave, &preview, &wave_resp, frame, bpm);
    paint_align_hover(ui, wave, &preview, &wave_resp, frame, bpm);
    let hover_x = wave_resp.hover_pos().or(wave_resp.interact_pointer_pos()).map(|p| p.x).unwrap_or(f32::MAX);
    let cut_at = nearest_cut(&preview, wave, hover_x, 10.0).and_then(|index| preview.cuts.get(index).copied());
    let cut_x = cut_at.map(|sample| mark_x(wave, sample, preview.samples.len().max(1) as f32, preview.view()));
    let on_head = playhead_x(&preview, wave).is_some_and(|x| grabs_playhead(x, hover_x, cut_x, 10.0));
    if preview.note_edit || preview.align_paint {
        if wave_resp.hovered() {
            let _ = wave_resp.clone().on_hover_cursor(egui::CursorIcon::Crosshair);
        }
    } else if on_head || preview.scrub || preview.drag.is_some() || cut_at.is_some() {
        let _ = wave_resp.clone().on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal);
    }
    if seek_playhead && let Some(pointer) = wave_resp.interact_pointer_pos() {
        seek(&mut preview, wave, pointer.x);
    }
    if !videos.is_empty() && !preview.samples.is_empty() {
        let mut board = ui.ctx().data(|m| m.get_temp::<ClipBoard>(board_id())).unwrap_or_else(ClipBoard::fresh);
        let key = source_key(videos);
        if board.sources_key != key {
            board.choices.clear();
            board.setups.clear();
            board.open = None;
            board.sources_key = key;
        }
        let len = preview.samples.len() as u64;
        let bounds = span_bounds(&preview.cuts, len, frame_samples(frame, preview.rate));
        let map = reconcile_choices(&mut board.choices, &bounds, videos.len());
        keep_setups(&mut board, &map);
        if let Some(rect) = picture {
            paint_edit(app, ui, rect, &preview, &board, videos, frame);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(tl!("Clips"));
            let recycle = ui.button(tl!("Recycle vids"));
            elems.push(("timelineVideoGenerator.recycleVids".into(), recycle.rect, "Recycle vids".into()));
            let _ = recycle.clone().on_hover_text(tl!("Choose a new video for every clip that is not locked."));
            if recycle.clicked() {
                recycle_unlocked(&mut board.choices, videos.len(), &mut board.rng);
            }
        });
        let (strip, strip_resp) = ui.allocate_exact_size(vec2(width, 64.0), Sense::click());
        elems.push(("timelineVideoGenerator.previewClips".into(), strip, "Clips".into()));
        paint_clip_strip(app, ui, strip, &strip_resp, &mut StripPaint { preview: &preview, frame, videos, board: &mut board, elems });
        if let Some(slot) = board.open {
            show_clip_td(app, ui, &mut board, videos, slot);
        }
        ui.ctx().data_mut(|m| m.insert_temp(board_id(), board));
    }
    ui.add_space(6.0);
    let (bar, bar_resp) = ui.allocate_exact_size(vec2(width, 10.0), Sense::click_and_drag());
    elems.push(("timelineVideoGenerator.previewPosition".into(), bar, "Position".into()));
    paint_position(ui, bar, &preview, &app.tokens);
    if (bar_resp.clicked() || bar_resp.dragged())
        && !preview.samples.is_empty()
        && let Some(pointer) = bar_resp.interact_pointer_pos()
    {
        seek(&mut preview, bar, pointer.x);
    }
    if bar_resp.hovered() || bar_resp.dragged() {
        let _ = bar_resp.on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal);
    }
    ui.horizontal(|ui| {
        ui.label(tl!("Preview track"));
        let can_play = !path.is_empty() && !preview.playing;
        if icon_button(
            ui,
            &app.tokens,
            elems,
            Button { icon: Icon::Play, label: tl!("Play"), enabled: can_play, lit: false, id: "timelineVideoGenerator.previewPlay" },
        ) && can_play
        {
            event = begin(app, &mut preview, path);
        }
        if icon_button(
            ui,
            &app.tokens,
            elems,
            Button { icon: Icon::Pause, label: tl!("Pause"), enabled: preview.playing, lit: preview.playing, id: "timelineVideoGenerator.previewPause" },
        ) && preview.playing
        {
            halt(app, &mut preview);
        }
        let notes = ui.add_enabled(bpm.is_some(), egui::Button::new(tl!("Notes")).selected(preview.note_edit).min_size(vec2(28.0, 28.0)));
        let hint = if bpm.is_some() {
            tl!("Click the middle of a note to halve it. Click the border between two notes to join them.")
        } else {
            tl!("Set a project tempo to edit note density.")
        };
        let _ = notes.clone().on_hover_text(hint);
        elems.push(("timelineVideoGenerator.previewNotes".into(), notes.rect, "Notes".into()));
        if notes.clicked() {
            preview.note_edit = !preview.note_edit;
            if preview.note_edit {
                preview.align_paint = false;
                preview.align_from = None;
            }
        }
        let align = ui.add_enabled(bpm.is_some(), egui::Button::new(tl!("Align to")).selected(preview.align_paint).min_size(vec2(28.0, 28.0)));
        let align_hint = if bpm.is_some() {
            tl!("Drag across the waveform. Each note of the chosen length under the stroke gets a cut.")
        } else {
            tl!("Set a project tempo to align cuts to notes.")
        };
        let _ = align.clone().on_hover_text(align_hint);
        elems.push(("timelineVideoGenerator.previewAlign".into(), align.rect, "Align to".into()));
        if align.clicked() {
            preview.align_paint = !preview.align_paint;
            preview.align_from = None;
            if preview.align_paint {
                preview.note_edit = false;
            }
        }
        align_note_picker(ui, &mut preview, elems, bpm.is_some());
        let now = clock(preview.cursor.load(Ordering::Relaxed), preview.rate);
        let end = clock(preview.samples.len() as u64, preview.rate);
        let time = format!("{now} / {end}");
        let label = ui.label(time.clone());
        elems.push(("timelineVideoGenerator.previewTime".into(), label.rect, time));
    });
    energy_strip(ui, app, &preview, elems);
    publish_gains(&preview.gains, app.ui.preview_music_volume, app.ui.preview_click_volume);
    let flashing = preview.flashed.iter().any(|started| flash_strength(*started, now) > 0.0);
    if preview.playing || flashing {
        ui.ctx().request_repaint();
    }
    ui.ctx().data_mut(|m| m.insert_temp(preview_id(), preview));
    event
}

/// Tick offsets from the start of `path` where bass, mids, or treble rise through a threshold.
/// `thresholds` are 0–100. `None` when that song has not been read yet.
pub fn region_cut_ticks(ctx: &egui::Context, path: &str, thresholds: [f32; 3], release_ms: [f32; 3], frame: i64, bpm: Option<f64>) -> Option<Vec<i64>> {
    let preview = ctx.data(|m| m.get_temp::<Preview>(preview_id()))?;
    if preview.path != path || !preview.analysed || preview.samples.is_empty() || preview.rate == 0 {
        return None;
    }
    let lines = unit_thresholds(thresholds);
    let cuts = if preview.cut_from == cut_key(thresholds, release_ms, bpm) {
        preview.cuts.clone()
    } else {
        let hits = cut_hits(&preview.hops, preview.gain, lines, release_gaps(release_ms, preview.rate));
        let hits = on_grid(hits, preview.rate, bpm, preview.samples.len() as u64);
        spaced_hits(&hits, preview.rate, frame).into_iter().map(|hit| hit.sample).collect()
    };
    Some(spaced_ticks(&cuts, preview.rate, frame))
}

struct Button<'a> {
    icon: Icon,
    label: &'a str,
    enabled: bool,
    lit: bool,
    id: &'a str,
}

fn icon_button(ui: &mut egui::Ui, tokens: &Tokens, elems: &mut Vec<(String, egui::Rect, String)>, button: Button<'_>) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
    elems.push((button.id.into(), rect, button.label.into()));
    if button.enabled && response.hovered() {
        ui.painter().rect_filled(rect, 4.0, tokens.hover);
    }
    let color = if button.lit {
        tokens.accent
    } else if !button.enabled {
        tokens.text_faint
    } else if response.hovered() {
        tokens.tab_text_active
    } else {
        tokens.icon
    };
    icons::paint(ui.painter(), Rect::from_center_size(rect.center(), vec2(18.0, 18.0)), button.icon, color);
    let _ = response.clone().on_hover_text(button.label);
    button.enabled && response.clicked()
}

/// Bass under 200 Hz, mids, and treble from 4 kHz. The same edges as the full analyser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Region {
    Bass,
    Mids,
    Treble,
}

fn region_color(region: Region, tokens: &Tokens) -> Color32 {
    match region {
        Region::Bass => Color32::from_rgb(0xa8, 0x6b, 0xe0),
        Region::Mids => tokens.accent,
        Region::Treble => Color32::from_rgb(0x7e, 0xb6, 0xe0),
    }
}

impl Region {
    fn from_hz(hz: f32) -> Self {
        if hz < BASS_HZ {
            Self::Bass
        } else if hz < TREBLE_HZ {
            Self::Mids
        } else {
            Self::Treble
        }
    }
}

/// Average of the analyser columns in each region: bass, mids, treble.
fn region_levels(bands: &[f32; BANDS], rate: u32) -> [f32; 3] {
    let centers = band_centers(rate.max(2));
    let mut sum = [0.0f32; 3];
    let mut count = [0u32; 3];
    for (i, level) in bands.iter().enumerate() {
        let hz = centers.get(i).copied().unwrap_or(0.0);
        let region = match Region::from_hz(hz) {
            Region::Bass => 0,
            Region::Mids => 1,
            Region::Treble => 2,
        };
        if let Some(total) = sum.get_mut(region) {
            *total += level.clamp(0.0, 1.0);
        }
        if let Some(n) = count.get_mut(region) {
            *n = n.saturating_add(1);
        }
    }
    let mut out = [0.0f32; 3];
    for i in 0..3 {
        let n = count.get(i).copied().unwrap_or(0);
        if n > 0
            && let Some(level) = out.get_mut(i)
        {
            *level = sum.get(i).copied().unwrap_or(0.0) / n as f32;
        }
    }
    out
}

fn paint_position(ui: &egui::Ui, bar: Rect, preview: &Preview, tokens: &Tokens) {
    ui.painter().rect_filled(bar, 2.0, tokens.meter_bg);
    let len = preview.samples.len() as f64;
    let at = preview.cursor.load(Ordering::Relaxed) as f64;
    let t = if len > 0.0 { (at / len).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let x = bar.min.x + bar.width() * t;
    if x > bar.min.x {
        ui.painter().rect_filled(Rect::from_min_max(bar.min, pos2(x, bar.max.y)), 2.0, PLAYBACK.gamma_multiply(0.55));
    }
    let view = preview.view();
    if view.span < 0.999 {
        let left = bar.min.x + bar.width() * view.origin;
        let right = bar.min.x + bar.width() * (view.origin + view.span).min(1.0);
        ui.painter().vline(left, bar.y_range(), egui::Stroke::new(1.0, tokens.plot_grid));
        ui.painter().vline(right, bar.y_range(), egui::Stroke::new(1.0, tokens.plot_grid));
    }
    ui.painter().line_segment([pos2(x, bar.min.y), pos2(x, bar.max.y)], egui::Stroke::new(1.0, PLAYBACK));
}

fn seek(preview: &mut Preview, bar: Rect, pointer_x: f32) {
    let width = bar.width();
    if width <= 0.0 || preview.samples.is_empty() {
        return;
    }
    let t = (pointer_x - bar.min.x) / width;
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    let at = (f64::from(t) * preview.samples.len() as f64) as u64;
    let at = at.min(preview.samples.len() as u64);
    preview.cursor.store(at, Ordering::Relaxed);
    preview.seen = at;
    preview.ended.store(false, Ordering::Relaxed);
    let index = usize::try_from(at).unwrap_or(0);
    preview.bands = measured_bands(preview, index);
}

fn begin(app: &mut FilmcraftApp, preview: &mut Preview, path: &str) -> RowEvent {
    let rate = app.audio.as_ref().map(|audio| audio.sample_rate()).unwrap_or(0);
    if rate == 0 {
        return RowEvent::Failed("audio output is not ready".into());
    }
    if preview.samples.is_empty() || preview.rate != rate {
        match load_mono(path, rate) {
            Ok(samples) => store_song(preview, samples, rate),
            Err(err) => return RowEvent::Failed(err),
        }
    }
    let len = preview.samples.len() as u64;
    if len == 0 {
        return RowEvent::Failed("the song is empty".into());
    }
    if preview.ended.load(Ordering::Relaxed) || preview.cursor.load(Ordering::Relaxed) >= len {
        preview.cursor.store(0, Ordering::Relaxed);
        preview.seen = 0;
        preview.ended.store(false, Ordering::Relaxed);
    }
    app.stop_source();
    app.stop();
    let fill = fill_song(preview.samples.clone(), preview.cursor.clone(), preview.ended.clone(), preview.heard.clone(), preview.gains.clone(), preview.rate);
    let Some(audio) = app.audio.as_mut() else {
        return RowEvent::Failed("audio output is not ready".into());
    };
    match audio.start(fill) {
        Ok(_) => {
            preview.playing = true;
            RowEvent::Started
        }
        Err(err) => RowEvent::Failed(err),
    }
}

fn halt(app: &mut FilmcraftApp, preview: &mut Preview) {
    preview.playing = false;
    if let Some(audio) = app.audio.as_mut() {
        audio.stop();
    }
}

/// Play or stop the preview. Space uses this while the video generator is open, before the
/// timeline's own Space binding. An empty path does nothing.
pub fn toggle(app: &mut FilmcraftApp, ctx: &egui::Context, path: &str) -> RowEvent {
    if path.is_empty() {
        return RowEvent::Idle;
    }
    let mut preview = ctx.data(|m| m.get_temp::<Preview>(preview_id())).unwrap_or_else(Preview::idle);
    if preview.path != path {
        if preview.playing {
            halt(app, &mut preview);
        }
        preview = Preview::idle();
        preview.path = path.to_string();
    }
    let event = if preview.playing {
        halt(app, &mut preview);
        RowEvent::Idle
    } else {
        begin(app, &mut preview, path)
    };
    ctx.data_mut(|m| m.insert_temp(preview_id(), preview));
    event
}

fn fill_song(
    samples: Arc<Vec<f32>>,
    cursor: Arc<AtomicU64>,
    ended: Arc<AtomicBool>,
    heard: Arc<Mutex<Vec<u64>>>,
    gains: Gains,
    rate: u32,
) -> Box<dyn FnMut(&mut [f32], usize) + Send> {
    Box::new(move |buf, channels| {
        buf.fill(0.0);
        let channels = channels.max(1);
        let frames = buf.len() / channels;
        let len = samples.len() as u64;
        let start = cursor.load(Ordering::Relaxed);
        if start >= len || frames == 0 {
            if start >= len {
                ended.store(true, Ordering::Relaxed);
            }
            return;
        }
        let cuts = heard.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let music = load_gain(&gains.music);
        let click = load_gain(&gains.click);
        let mut pos = start;
        for frame in 0..frames {
            let index = usize::try_from(pos).unwrap_or(usize::MAX);
            let mut sample = samples.get(index).copied().unwrap_or(0.0);
            if !sample.is_finite() {
                sample = 0.0;
            }
            sample = mix_click(sample, pos, &cuts, rate, music, click);
            for channel in 0..channels {
                if let Some(slot) = frame.checked_mul(channels).and_then(|base| base.checked_add(channel)).and_then(|at| buf.get_mut(at)) {
                    *slot = sample;
                }
            }
            if pos < len {
                pos = pos.saturating_add(1);
            }
        }
        // A seek stores a new cursor while this buffer is copied. Leave that cursor alone.
        let _ = cursor.compare_exchange(start, pos, Ordering::Relaxed, Ordering::Relaxed);
        if pos >= len {
            ended.store(true, Ordering::Relaxed);
        }
    })
}

fn clock(samples: u64, rate: u32) -> String {
    if rate == 0 {
        return "0:00".into();
    }
    let secs = samples / u64::from(rate);
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn sync_song(app: &mut FilmcraftApp, preview: &mut Preview, path: &str) -> Option<String> {
    if preview.path != path {
        if preview.playing {
            halt(app, preview);
        }
        *preview = Preview::idle();
        preview.path = path.to_string();
    }
    if preview.analysed || path.is_empty() {
        return None;
    }
    let rate = analysis_rate(app);
    match load_mono(path, rate) {
        Ok(samples) => {
            store_song(preview, samples, rate);
            None
        }
        Err(err) => {
            preview.analysed = true;
            Some(err)
        }
    }
}

fn analysis_rate(app: &FilmcraftApp) -> u32 {
    let rate = app.audio.as_ref().map(|audio| audio.sample_rate()).unwrap_or(0);
    if rate == 0 { 48_000 } else { rate }
}

fn store_song(preview: &mut Preview, samples: Arc<Vec<f32>>, rate: u32) {
    preview.samples = samples;
    preview.rate = rate.max(1);
    preview.cursor.store(0, Ordering::Relaxed);
    preview.ended.store(false, Ordering::Relaxed);
    preview.bands = [0.0; BANDS];
    let (gain, hops, wave) = analyse(preview.samples.as_slice(), preview.rate);
    preview.gain = gain;
    preview.hops = hops;
    preview.wave = wave;
    preview.cuts.clear();
    preview.cut_bands.clear();
    preview.cut_from = [-1; 7];
    preview.band_hits = [Vec::new(), Vec::new(), Vec::new()];
    preview.seen = 0;
    preview.flashed = [f64::NEG_INFINITY; 3];
    preview.drag = None;
    preview.scrub = false;
    preview.analysed = true;
    publish_cuts(preview);
}

fn measured_bands(preview: &Preview, at: usize) -> [f32; BANDS] {
    let mut fresh = [0.0f32; BANDS];
    filmcraft_audio_dsp::band_levels(&preview.samples, at, preview.rate, &mut fresh);
    fresh
}

/// How many samples the analyser steps between cut measurements.
const HOP: usize = 2048;
const WAVE_COLUMNS: usize = 8192;
const MAX_HOPS: usize = 200_000;

fn analyse(samples: &[f32], rate: u32) -> (f32, Vec<(u64, [f32; 3])>, Vec<(f32, f32)>) {
    let mut hops = Vec::new();
    let mut peak = 0.0f32;
    if rate >= 2 && !samples.is_empty() {
        let mut at = HOP.min(samples.len());
        while hops.len() < MAX_HOPS {
            let mut bands = [0.0f32; BANDS];
            filmcraft_audio_dsp::band_levels(samples, at, rate, &mut bands);
            let regions = region_levels(&bands, rate);
            peak = peak.max(regions[0]).max(regions[1]).max(regions[2]);
            let sample = u64::try_from(at).unwrap_or(u64::MAX);
            hops.push((sample, regions));
            if at >= samples.len() {
                break;
            }
            let next = at.saturating_add(HOP).min(samples.len());
            if next == at {
                break;
            }
            at = next;
        }
    }
    (display_gain(peak), hops, waveform(samples, WAVE_COLUMNS))
}

/// One gain for the whole song. The loudest of the three columns reaches the top of the meter.
fn display_gain(peak: f32) -> f32 {
    if !peak.is_finite() || peak <= 1.0e-3 || peak >= 1.0 { 1.0 } else { (1.0 / peak).min(64.0) }
}

fn scale(level: f32, gain: f32) -> f32 {
    let shown = level * gain;
    if shown.is_finite() { shown.clamp(0.0, 1.0) } else { 0.0 }
}

fn unit_thresholds(values: [f32; 3]) -> [f32; 3] {
    values.map(|value| if value.is_finite() { value.clamp(0.0, 100.0) / 100.0 } else { 0.5 })
}

#[cfg(test)]
fn cut_samples(hops: &[(u64, [f32; 3])], gain: f32, thresholds: [f32; 3], release: [u64; 3]) -> Vec<u64> {
    cut_hits(hops, gain, thresholds, release).into_iter().map(|hit| hit.sample).collect()
}

#[derive(Clone, Copy)]
struct Hit {
    sample: u64,
    bands: [bool; 3],
}

/// One hit per hop where a region rises through its threshold, and which bands rose.
/// The first hop only arms the line, so a song that is already loud does not cut at the first
/// sample. `release` is the least number of samples before that same band may register another rise,
/// one gap for bass, one for mids, and one for treble.
fn cut_hits(hops: &[(u64, [f32; 3])], gain: f32, thresholds: [f32; 3], release: [u64; 3]) -> Vec<Hit> {
    let mut above = [false; 3];
    let mut last_hit: [Option<u64>; 3] = [None, None, None];
    if let Some((_, levels)) = hops.first() {
        for (i, level) in levels.iter().enumerate() {
            let Some(flag) = above.get_mut(i) else { continue };
            let line = thresholds.get(i).copied().unwrap_or(1.0);
            *flag = scale(*level, gain) >= line;
        }
    }
    let mut hits = Vec::new();
    for (sample, levels) in hops.iter().skip(1) {
        let mut bands = [false; 3];
        let mut crossed = false;
        for (i, level) in levels.iter().enumerate() {
            let Some(flag) = above.get_mut(i) else { continue };
            let line = thresholds.get(i).copied().unwrap_or(1.0);
            let now = scale(*level, gain) >= line;
            let previous = last_hit.get(i).copied().flatten();
            let gap = release.get(i).copied().unwrap_or(0);
            let ready = previous.is_none_or(|at| sample.saturating_sub(at) >= gap);
            if now && !*flag && ready {
                if let Some(slot) = bands.get_mut(i) {
                    *slot = true;
                }
                if let Some(until) = last_hit.get_mut(i) {
                    *until = Some(*sample);
                }
                crossed = true;
            }
            *flag = now;
        }
        if crossed {
            hits.push(Hit { sample: *sample, bands });
        }
    }
    hits
}

fn release_gaps(ms: [f32; 3], rate: u32) -> [u64; 3] {
    ms.map(|ms| release_samples(ms, rate))
}

/// Milliseconds of release as a sample count. A value that is not a number uses the 100 ms start.
fn release_samples(ms: f32, rate: u32) -> u64 {
    let ms = if ms.is_finite() { ms.clamp(10.0, 2000.0) } else { 100.0 };
    let count = (f64::from(ms) * f64::from(rate.max(1)) / 1000.0).round();
    if count.is_finite() && count > 0.0 { count as u64 } else { 1 }
}

fn spaced_hits(hits: &[Hit], rate: u32, frame: i64) -> Vec<Hit> {
    if rate == 0 || frame <= 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut last = 0i64;
    for hit in hits {
        let units = i64::try_from(hit.sample).unwrap_or(i64::MAX);
        let tick = filmcraft_time::Tick::from_units(units, i64::from(rate)).0;
        if tick <= last || tick.saturating_sub(last) < frame {
            continue;
        }
        out.push(*hit);
        last = tick;
    }
    out
}

/// How long a threshold grip stays lit after its band's hit, in seconds.
const FLASH_SECONDS: f64 = 0.015;

fn flash_strength(started: f64, now: f64) -> f32 {
    if !started.is_finite() || !now.is_finite() || now < started {
        return 0.0;
    }
    let age = now - started;
    if age >= FLASH_SECONDS { 0.0 } else { (1.0 - age / FLASH_SECONDS) as f32 }
}

fn crossed_since(hits: &[u64], prev: u64, pos: u64) -> bool {
    if pos < prev {
        return false;
    }
    let start = hits.partition_point(|hit| *hit <= prev);
    let end = hits.partition_point(|hit| *hit <= pos);
    start < end
}

fn note_flashes(preview: &mut Preview, now: f64) {
    let pos = preview.cursor.load(Ordering::Relaxed);
    let prev = preview.seen;
    if pos >= prev {
        for (band, hits) in preview.band_hits.iter().enumerate() {
            if crossed_since(hits, prev, pos)
                && let Some(slot) = preview.flashed.get_mut(band)
            {
                *slot = now;
            }
        }
    }
    preview.seen = pos;
}

/// Drop a mark that would leave a clip shorter than one frame.
fn spaced_ticks(samples: &[u64], rate: u32, frame: i64) -> Vec<i64> {
    if rate == 0 || frame <= 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut last = 0i64;
    for sample in samples {
        let units = i64::try_from(*sample).unwrap_or(i64::MAX);
        let tick = filmcraft_time::Tick::from_units(units, i64::from(rate)).0;
        if tick <= last || tick.saturating_sub(last) < frame {
            continue;
        }
        out.push(tick);
        last = tick;
    }
    out
}

fn percent(values: [f32; 3]) -> [i32; 3] {
    values.map(|value| if value.is_finite() { value.round().clamp(0.0, 100.0) as i32 } else { 50 })
}

fn cut_key(thresholds: [f32; 3], release_ms: [f32; 3], bpm: Option<f64>) -> [i32; 7] {
    let [bass, mids, treble] = percent(thresholds);
    let [bass_release, mid_release, treble_release] = release_ms.map(|ms| if ms.is_finite() { ms.round().clamp(10.0, 2000.0) as i32 } else { 100 });
    let tempo = bpm.filter(|value| value.is_finite()).map(|value| (value * 100.0).round().clamp(0.0, 99_900.0) as i32).unwrap_or(-1);
    [bass, mids, treble, bass_release, mid_release, treble_release, tempo]
}

fn refresh_cuts(preview: &mut Preview, thresholds: [f32; 3], release_ms: [f32; 3], frame: i64, bpm: Option<f64>) {
    let key = cut_key(thresholds, release_ms, bpm);
    if preview.drag.is_some() || preview.cut_from == key {
        return;
    }
    preview.cut_from = key;
    preview.band_hits = [Vec::new(), Vec::new(), Vec::new()];
    if !preview.analysed || preview.hops.is_empty() {
        preview.cuts.clear();
        preview.cut_bands.clear();
        commit_cuts(preview);
        return;
    }
    let hits = cut_hits(&preview.hops, preview.gain, unit_thresholds(thresholds), release_gaps(release_ms, preview.rate));
    let hits = on_grid(hits, preview.rate, bpm, preview.samples.len() as u64);
    let kept = spaced_hits(&hits, preview.rate, frame);
    preview.cuts = Vec::with_capacity(kept.len());
    preview.cut_bands = Vec::with_capacity(kept.len());
    for hit in kept {
        preview.cuts.push(hit.sample);
        preview.cut_bands.push(hit.bands);
    }
    commit_cuts(preview);
}

/// Keep band colors lined up with the cuts, then share the sample list with the tick.
fn commit_cuts(preview: &mut Preview) {
    preview.cut_bands.truncate(preview.cuts.len());
    preview.cut_bands.resize(preview.cuts.len(), [false; 3]);
    preview.band_hits = [Vec::new(), Vec::new(), Vec::new()];
    for (sample, bands) in preview.cuts.iter().zip(preview.cut_bands.iter()) {
        for (band, on) in bands.iter().enumerate() {
            if *on && let Some(list) = preview.band_hits.get_mut(band) {
                list.push(*sample);
            }
        }
    }
    publish_cuts(preview);
}

fn publish_cuts(preview: &Preview) {
    let mut heard = preview.heard.lock().unwrap_or_else(PoisonError::into_inner);
    *heard = preview.cuts.clone();
}

/// True when the pointer clicked the waveform away from a mark, which seeks.
fn waveform_pointer(preview: &mut Preview, resp: &egui::Response, area: Rect, frame: i64, bpm: Option<f64>, note_edit: bool) -> bool {
    let pointer = resp.interact_pointer_pos();
    if note_edit {
        // One click, one edit. A drag does not seek or move a mark while this mode is on.
        if resp.clicked()
            && !resp.double_clicked()
            && let Some(pointer) = pointer
        {
            edit_note_at(preview, area, pointer.x, frame, bpm);
        }
        preview.drag = None;
        preview.scrub = false;
        return false;
    }
    if resp.drag_started()
        && let Some(pointer) = pointer
    {
        let start = pointer - resp.drag_delta();
        let cut = nearest_cut(preview, area, start.x, 10.0);
        let cut_x =
            cut.and_then(|index| preview.cuts.get(index).copied()).map(|sample| mark_x(area, sample, preview.samples.len().max(1) as f32, preview.view()));
        if playhead_x(preview, area).is_some_and(|x| grabs_playhead(x, start.x, cut_x, 10.0)) {
            preview.scrub = true;
            preview.drag = None;
        } else {
            preview.scrub = false;
            preview.drag = cut;
        }
    }
    if resp.dragged()
        && preview.scrub
        && let Some(pointer) = pointer
    {
        seek(preview, area, pointer.x);
    }
    if resp.dragged()
        && !preview.scrub
        && let (Some(index), Some(pointer)) = (preview.drag, pointer)
    {
        let sample = sample_at(area, pointer.x, preview.samples.len(), preview.view());
        let gap = frame_samples(frame, preview.rate);
        let len = preview.samples.len() as u64;
        let step = bpm.and_then(|bpm| samples_per_sixteenth(preview.rate, bpm));
        let placed = place_mark(&preview.cuts, index, sample, gap, len, step);
        if let Some(placed) = placed
            && let Some(slot) = preview.cuts.get_mut(index)
        {
            *slot = placed;
        }
        if placed.is_some() {
            commit_cuts(preview);
        }
    }
    if resp.drag_stopped() {
        preview.drag = None;
        preview.scrub = false;
    }
    if resp.double_clicked()
        && let Some(pointer) = pointer
    {
        let x = pointer.x;
        if let Some(index) = nearest_cut(preview, area, x, 10.0) {
            if let Some(cuts) = without_cut(&preview.cuts, index) {
                if index < preview.cut_bands.len() {
                    preview.cut_bands.remove(index);
                }
                preview.cuts = cuts;
                commit_cuts(preview);
            }
        } else if let Some(sample) = mark_for_insert(
            &preview.cuts,
            sample_at(area, x, preview.samples.len(), preview.view()),
            frame_samples(frame, preview.rate),
            preview.samples.len() as u64,
            bpm.and_then(|bpm| samples_per_sixteenth(preview.rate, bpm)),
        ) && let Some(cuts) = inserted_cut(&preview.cuts, sample, frame_samples(frame, preview.rate), preview.samples.len() as u64)
        {
            let idx = cuts.partition_point(|cut| *cut < sample);
            if preview.cut_bands.len().saturating_add(1) == cuts.len() {
                preview.cut_bands.insert(idx.min(preview.cut_bands.len()), [false; 3]);
            }
            preview.cuts = cuts;
            commit_cuts(preview);
        }
        preview.drag = None;
        preview.scrub = false;
        return false;
    }
    resp.clicked() && preview.drag.is_none() && !preview.scrub && nearest_cut(preview, area, pointer.map(|p| p.x).unwrap_or(f32::MAX), 10.0).is_none()
}

/// The green line is the playback drag when it is the closer grab, and when it sits on a cut mark.
fn grabs_playhead(play_x: f32, pointer_x: f32, cut_x: Option<f32>, slack: f32) -> bool {
    let play = (play_x - pointer_x).abs();
    if !play.is_finite() || play > slack {
        return false;
    }
    match cut_x {
        Some(cut) => play <= (cut - pointer_x).abs(),
        None => true,
    }
}

fn playhead_x(preview: &Preview, area: Rect) -> Option<f32> {
    if preview.samples.is_empty() {
        return None;
    }
    let x = mark_x(area, preview.cursor.load(Ordering::Relaxed), preview.samples.len().max(1) as f32, preview.view());
    let span = area.x_range();
    if x < span.min || x > span.max { None } else { Some(x) }
}

/// The slice of the song the waveform shows. `span` of 1 is the whole song.
#[derive(Clone, Copy)]
struct View {
    origin: f32,
    span: f32,
}

/// Option-scroll zooms the waveform toward the pointer and keeps the form from scrolling too.
fn waveform_zoom(ui: &egui::Ui, resp: &egui::Response, area: Rect, preview: &mut Preview) {
    if !resp.hovered() {
        return;
    }
    let (alt, wheel) = ui.input(|i| (i.modifiers.alt, i.smooth_scroll_delta.y));
    if !alt || !wheel.is_finite() || wheel.abs() < f32::EPSILON {
        return;
    }
    let anchor_x = resp.hover_pos().map(|p| p.x).unwrap_or(area.center().x);
    let anchor = if area.width() <= 0.0 { 0.5 } else { ((anchor_x - area.min.x) / area.width()).clamp(0.0, 1.0) };
    let samples = preview.samples.len().max(1) as f32;
    let min_samples = (preview.rate.max(1) / 4).max(64) as f32;
    let min_span = (min_samples / samples).clamp(0.001, 1.0);
    let view = zoom_view(preview.view(), anchor, wheel, min_span);
    preview.view_origin = view.origin;
    preview.view_span = view.span;
    ui.ctx().input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
    ui.ctx().request_repaint();
}

/// Positive `wheel` zooms in. The sample under `anchor` (0 at the left of the widget, 1 at the right) stays put.
fn zoom_view(view: View, anchor: f32, wheel: f32, min_span: f32) -> View {
    if !wheel.is_finite() || wheel.abs() < f32::EPSILON {
        return view;
    }
    let anchor = if anchor.is_finite() { anchor.clamp(0.0, 1.0) } else { 0.5 };
    let span = if view.span.is_finite() && view.span > 0.0 { view.span.min(1.0) } else { 1.0 };
    let origin = if view.origin.is_finite() { view.origin.clamp(0.0, 1.0) } else { 0.0 };
    let factor = (0.008 * wheel).exp();
    if !factor.is_finite() || factor <= 0.0 {
        return View { origin, span };
    }
    let min_span = if min_span.is_finite() { min_span.clamp(0.001, 1.0) } else { 0.01 };
    let new_span = (span / factor).clamp(min_span, 1.0);
    let song_at = origin + anchor * span;
    let mut new_origin = if new_span >= 1.0 { 0.0 } else { song_at - anchor * new_span };
    let max_origin = (1.0 - new_span).max(0.0);
    if !new_origin.is_finite() {
        new_origin = 0.0;
    }
    View { origin: new_origin.clamp(0.0, max_origin), span: new_span }
}

fn mark_x(area: Rect, sample: u64, len: f32, view: View) -> f32 {
    let frac = if len <= 0.0 { 0.0 } else { sample as f32 / len };
    let span = if view.span > 1.0e-6 { view.span } else { 1.0 };
    let t = (frac - view.origin) / span;
    area.min.x + area.width() * t
}

fn nearest_cut(preview: &Preview, area: Rect, x: f32, slack: f32) -> Option<usize> {
    let len = preview.samples.len().max(1) as f32;
    let view = preview.view();
    let mut best: Option<(usize, f32)> = None;
    for (i, sample) in preview.cuts.iter().enumerate() {
        let mark = mark_x(area, *sample, len, view);
        let dist = (mark - x).abs();
        if dist <= slack && best.is_none_or(|(_, previous)| dist < previous) {
            best = Some((i, dist));
        }
    }
    best.map(|(index, _)| index)
}

fn sample_at(area: Rect, x: f32, len: usize, view: View) -> u64 {
    if area.width() <= 0.0 || len == 0 {
        return 0;
    }
    let t = (x - area.min.x) / area.width();
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    let frac = (view.origin + t * view.span).clamp(0.0, 1.0);
    let at = (f64::from(frac) * len as f64) as u64;
    at.min(len.saturating_sub(1) as u64)
}

fn frame_samples(frame: i64, rate: u32) -> u64 {
    if rate == 0 || frame <= 0 {
        return 1;
    }
    let samples = filmcraft_time::Tick(frame).to_units_floor(i64::from(rate)).max(1);
    u64::try_from(samples).unwrap_or(1)
}

/// Where `index` may sit: at least `gap` samples after the previous cut and before the next one.
fn nudge_bounds(cuts: &[u64], index: usize, gap: u64, len: u64) -> Option<(u64, u64)> {
    if index >= cuts.len() || len == 0 {
        return None;
    }
    let prev = if index == 0 { 0 } else { cuts.get(index.saturating_sub(1)).copied().unwrap_or(0) };
    let next = cuts.get(index.saturating_add(1)).copied().unwrap_or(len);
    let lo = prev.saturating_add(gap.max(1));
    let hi = next.saturating_sub(gap.max(1));
    if lo > hi {
        return None;
    }
    Some((lo, hi.min(len.saturating_sub(1))))
}

/// Samples in one 16th note at `bpm`. The same count the tempo grid and the marks use.
fn samples_per_sixteenth(rate: u32, bpm: f64) -> Option<u64> {
    samples_for_ticks(rate, filmcraft_time::ticks_per_sixteenth(bpm)?)
}

/// Samples in one 32nd note at `bpm`. Halving a 16th lands on this grid.
fn samples_per_thirty_second(rate: u32, bpm: f64) -> Option<u64> {
    samples_for_ticks(rate, filmcraft_time::ticks_per_thirty_second(bpm)?)
}

/// Beats in each TouchDesigner note, in the same order. A bar is four quarter notes.
fn align_beats(note: usize) -> Option<f64> {
    match note {
        0 => Some(0.25),
        1 => Some(0.5),
        2 => Some(1.0),
        3 => Some(2.0),
        4 => Some(4.0),
        5 => Some(8.0),
        6 => Some(16.0),
        _ => None,
    }
}

/// Samples in the Align-to note at `bpm`. `note` is an index into the TouchDesigner note list.
fn samples_per_align_note(rate: u32, bpm: f64, note: usize) -> Option<u64> {
    let per = filmcraft_time::ticks_per_beat(bpm)?;
    let ticks = (per as f64 * align_beats(note)?).round();
    if ticks < 1.0 || ticks > i64::MAX as f64 { None } else { samples_for_ticks(rate, ticks as i64) }
}

fn samples_for_ticks(rate: u32, ticks: i64) -> Option<u64> {
    if ticks <= 0 || rate == 0 {
        return None;
    }
    let samples = filmcraft_time::Tick(ticks).to_units_floor(i64::from(rate));
    u64::try_from(samples).ok().filter(|count| *count >= 1)
}

/// Nearest 16th. A tie stays on the earlier one, matching the timeline.
fn snap_sample(sample: u64, step: u64, len: u64) -> u64 {
    if step == 0 || len == 0 {
        return 0;
    }
    let end = len.saturating_sub(1);
    let sample = sample.min(end);
    let base = (sample / step).saturating_mul(step);
    let next = base.saturating_add(step);
    let chosen = if sample.saturating_sub(base) <= next.saturating_sub(sample) { base } else { next };
    chosen.min(end)
}

/// The grid point inside `lo..=hi` closest to `sample`.
fn nearest_on_grid(sample: u64, step: u64, lo: u64, hi: u64) -> Option<u64> {
    if step == 0 || lo > hi {
        return None;
    }
    let first = lo.div_ceil(step);
    let last = hi / step;
    if first > last {
        return None;
    }
    let mut at = first.saturating_mul(step);
    let mut best = at;
    let mut best_dist = at.abs_diff(sample);
    let mut i = first;
    while i < last && i.saturating_sub(first) < 10_000 {
        i = i.saturating_add(1);
        at = i.saturating_mul(step);
        if at > hi {
            break;
        }
        let dist = at.abs_diff(sample);
        if dist < best_dist {
            best = at;
            best_dist = dist;
        }
    }
    if best < lo || best > hi { None } else { Some(best) }
}

fn place_mark(cuts: &[u64], index: usize, sample: u64, gap: u64, len: u64, step: Option<u64>) -> Option<u64> {
    let (lo, hi) = nudge_bounds(cuts, index, gap, len)?;
    match step {
        Some(step) => nearest_on_grid(sample, step, lo, hi),
        None => Some(sample.clamp(lo, hi)),
    }
}

/// Where a new mark may be added: the nearest 16th that still clears its neighbours.
fn mark_for_insert(cuts: &[u64], sample: u64, gap: u64, len: u64, step: Option<u64>) -> Option<u64> {
    let Some(step) = step else { return Some(sample.min(len.saturating_sub(1))) };
    if len == 0 {
        return None;
    }
    let gap = gap.max(1);
    let end = len.saturating_sub(1);
    let sample = sample.min(end);
    let mut edges = Vec::with_capacity(cuts.len().saturating_add(2));
    edges.push(0);
    edges.extend(cuts.iter().copied());
    if edges.last().copied() != Some(len) {
        edges.push(len);
    }
    let mut best: Option<(u64, u64)> = None;
    for pair in edges.windows(2) {
        let prev = pair.first().copied().unwrap_or(0);
        let next = pair.get(1).copied().unwrap_or(len);
        let lo = prev.saturating_add(gap);
        let hi = next.saturating_sub(gap).min(end);
        let Some(at) = nearest_on_grid(sample, step, lo, hi) else { continue };
        let dist = at.abs_diff(sample);
        if best.is_none_or(|(_, previous)| dist < previous) {
            best = Some((at, dist));
        }
    }
    best.map(|(at, _)| at)
}

/// Pull every hit onto the nearest 16th and fold hits that land on the same one.
fn on_grid(hits: Vec<Hit>, rate: u32, bpm: Option<f64>, len: u64) -> Vec<Hit> {
    let Some(bpm) = bpm else { return hits };
    let Some(step) = samples_per_sixteenth(rate, bpm) else { return hits };
    let mut hits = hits;
    for hit in &mut hits {
        hit.sample = snap_sample(hit.sample, step, len.max(1));
    }
    hits.sort_by_key(|hit| hit.sample);
    let mut merged: Vec<Hit> = Vec::with_capacity(hits.len());
    for hit in hits {
        if let Some(last) = merged.last_mut()
            && last.sample == hit.sample
        {
            for (kept, band) in last.bands.iter_mut().zip(hit.bands) {
                *kept |= band;
            }
        } else {
            merged.push(hit);
        }
    }
    merged
}

/// A new mark, kept at least `gap` samples from its neighbours and from both ends. `None` when it would not fit.
fn inserted_cut(cuts: &[u64], sample: u64, gap: u64, len: u64) -> Option<Vec<u64>> {
    if len == 0 {
        return None;
    }
    let gap = gap.max(1);
    let sample = sample.min(len.saturating_sub(1));
    let idx = cuts.partition_point(|cut| *cut < sample);
    let prev = if idx == 0 { 0 } else { cuts.get(idx - 1).copied().unwrap_or(0) };
    let next = cuts.get(idx).copied().unwrap_or(len);
    if sample.saturating_sub(prev) < gap || next.saturating_sub(sample) < gap {
        return None;
    }
    let mut next_cuts = cuts.to_vec();
    next_cuts.insert(idx, sample);
    Some(next_cuts)
}

fn without_cut(cuts: &[u64], index: usize) -> Option<Vec<u64>> {
    if index >= cuts.len() {
        return None;
    }
    let mut next = cuts.to_vec();
    next.remove(index);
    Some(next)
}

/// A short tick. `age` is how many samples after the cut. Silent once the tick has faded.
fn click_sample(age: u64, rate: u32) -> f32 {
    const SECONDS: f32 = 0.016;
    if rate == 0 {
        return 0.0;
    }
    let window = (SECONDS * rate as f32).round();
    let window = if window.is_finite() && window > 0.0 { window as u64 } else { 0 };
    if age >= window {
        return 0.0;
    }
    let t = age as f32 / rate as f32;
    let env = (-t / 0.004).exp();
    let tone = (std::f32::consts::TAU * 2_100.0 * t).cos();
    tone * env * 0.22
}

fn mix_click(sample: f32, pos: u64, cuts: &[u64], rate: u32, music: f32, click: f32) -> f32 {
    let music = if music.is_finite() { music.clamp(0.0, 1.0) } else { 0.0 };
    let click = if click.is_finite() { click.clamp(0.0, 1.0) } else { 0.0 };
    let mixed = sample * music + click_level(pos, cuts, rate) * click;
    if mixed.is_finite() { mixed.clamp(-1.0, 1.0) } else { 0.0 }
}

fn click_level(pos: u64, cuts: &[u64], rate: u32) -> f32 {
    let idx = cuts.partition_point(|cut| *cut <= pos);
    let Some(cut) = idx.checked_sub(1).and_then(|i| cuts.get(i)).copied() else { return 0.0 };
    click_sample(pos.saturating_sub(cut), rate)
}

/// Music and click loudness shared with the playback callback. The sliders write these while audio runs.
#[derive(Clone)]
struct Gains {
    music: Arc<AtomicU32>,
    click: Arc<AtomicU32>,
}

impl Gains {
    fn full() -> Self {
        let one = 1.0f32.to_bits();
        Self { music: Arc::new(AtomicU32::new(one)), click: Arc::new(AtomicU32::new(one)) }
    }
}

fn publish_gains(gains: &Gains, music: f32, click: f32) {
    gains.music.store(unit_gain(music).to_bits(), Ordering::Relaxed);
    gains.click.store(unit_gain(click).to_bits(), Ordering::Relaxed);
}

fn unit_gain(percent: f32) -> f32 {
    if percent.is_finite() { (percent / 100.0).clamp(0.0, 1.0) } else { 1.0 }
}

fn load_gain(cell: &AtomicU32) -> f32 {
    let gain = f32::from_bits(cell.load(Ordering::Relaxed));
    if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 0.0 }
}

fn mix_column(ui: &mut egui::Ui, app: &mut FilmcraftApp, elems: &mut Vec<(String, egui::Rect, String)>) {
    ui.add_space(28.0);
    ui.vertical(|ui| {
        ui.spacing_mut().slider_width = 160.0;
        egui::Grid::new("timeline-video-generator-mix").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            ui.label(tl!("Click"));
            let click = ui.add(egui::Slider::new(&mut app.ui.preview_click_volume, 0.0..=100.0).step_by(1.0));
            elems.push(("timelineVideoGenerator.previewClick".into(), click.rect, format!("{:.0}", app.ui.preview_click_volume)));
            ui.end_row();
            ui.label(tl!("Music"));
            let music = ui.add(egui::Slider::new(&mut app.ui.preview_music_volume, 0.0..=100.0).step_by(1.0));
            elems.push(("timelineVideoGenerator.previewMusic".into(), music.rect, format!("{:.0}", app.ui.preview_music_volume)));
            ui.end_row();
        });
    });
}

fn waveform(samples: &[f32], columns: usize) -> Vec<(f32, f32)> {
    if samples.is_empty() {
        return Vec::new();
    }
    let columns = columns.max(1).min(samples.len());
    let len = samples.len() as u64;
    let mut out = Vec::with_capacity(columns);
    for i in 0..columns {
        let start = (i as u64 * len / columns as u64) as usize;
        let end = ((i as u64 + 1) * len / columns as u64) as usize;
        let end = end.max(start.saturating_add(1)).min(samples.len());
        let mut lo = 0.0f32;
        let mut hi = 0.0f32;
        for sample in samples.get(start..end).unwrap_or(&[]) {
            let sample = if sample.is_finite() { *sample } else { 0.0 };
            lo = lo.min(sample);
            hi = hi.max(sample);
        }
        out.push((lo.clamp(-1.0, 1.0), hi.clamp(-1.0, 1.0)));
    }
    out
}

fn pixel_peaks(peaks: &[(f32, f32)], columns: usize) -> Vec<(f32, f32)> {
    if peaks.is_empty() || columns == 0 {
        return Vec::new();
    }
    let columns = columns.min(peaks.len());
    let len = peaks.len() as u64;
    let mut out = Vec::with_capacity(columns);
    for i in 0..columns {
        let start = (i as u64 * len / columns as u64) as usize;
        let end = ((i as u64 + 1) * len / columns as u64) as usize;
        let end = end.max(start.saturating_add(1)).min(peaks.len());
        let mut lo = 0.0f32;
        let mut hi = 0.0f32;
        for (sample_lo, sample_hi) in peaks.get(start..end).unwrap_or(&[]) {
            lo = lo.min(*sample_lo);
            hi = hi.max(*sample_hi);
        }
        out.push((lo, hi));
    }
    out
}

/// Peaks for the visible slice. A coarse cache is replaced by the samples themselves, so a zoom stays sharp.
fn peaks_for_view(samples: &[f32], cache: &[(f32, f32)], view: View, columns: usize) -> Vec<(f32, f32)> {
    if samples.is_empty() || columns == 0 {
        return Vec::new();
    }
    let origin = if view.origin.is_finite() { view.origin.clamp(0.0, 1.0) } else { 0.0 };
    let span = if view.span.is_finite() { view.span.clamp(0.0, 1.0) } else { 1.0 };
    let end_frac = (origin + span).clamp(origin, 1.0);
    let len = samples.len();
    let start = ((f64::from(origin) * len as f64) as usize).min(len.saturating_sub(1));
    let end = ((f64::from(end_frac) * len as f64) as usize).max(start.saturating_add(1)).min(len);
    let cache_here = (span * cache.len() as f32).round() as usize;
    if cache_here >= columns && !cache.is_empty() {
        let n = cache.len();
        let c0 = ((f64::from(origin) * n as f64) as usize).min(n.saturating_sub(1));
        let c1 = ((f64::from(end_frac) * n as f64) as usize).max(c0.saturating_add(1)).min(n);
        let slice = cache.get(c0..c1).unwrap_or(&[]);
        return pixel_peaks(slice, columns.min(slice.len().max(1)));
    }
    let slice = samples.get(start..end).unwrap_or(&[]);
    waveform(slice, columns.min(slice.len().max(1)))
}

/// How many 16ths to skip so the grid lines stay a few pixels apart. 1 draws every 16th, 4 draws
/// beats, 16 draws bars.
fn grid_stride(px_16: f32) -> u64 {
    if !px_16.is_finite() || px_16 <= 0.0 {
        return 16;
    }
    if px_16 >= 8.0 {
        1
    } else if px_16 * 4.0 >= 8.0 {
        4
    } else if px_16 * 16.0 >= 8.0 {
        16
    } else {
        let bars = (8.0 / (px_16 * 16.0)).ceil();
        let bars = if bars.is_finite() { bars.clamp(1.0, 64.0) as u64 } else { 4 };
        bars.saturating_mul(16).max(16)
    }
}

fn paint_tempo_grid(ui: &egui::Ui, area: Rect, preview: &Preview, bpm: Option<f64>) {
    let Some(bpm) = bpm else { return };
    let len = preview.samples.len() as u64;
    let Some(step) = samples_per_sixteenth(preview.rate, bpm) else { return };
    if len == 0 {
        return;
    }
    let view = preview.view();
    let span = if view.span.is_finite() && view.span > 0.0 { view.span.min(1.0) } else { 1.0 };
    let origin = if view.origin.is_finite() { view.origin.clamp(0.0, 1.0) } else { 0.0 };
    let px_16 = area.width() * step as f32 / (span * len as f32).max(1.0);
    let stride = grid_stride(px_16);
    let step_i = step.saturating_mul(stride).max(1);
    let start = (f64::from(origin) * len as f64) as u64;
    let end = (f64::from((origin + span).clamp(0.0, 1.0)) * len as f64) as u64;
    let mut at = (start / step_i).saturating_mul(step_i);
    let len_f = len.max(1) as f32;
    let mut drawn = 0u32;
    while at <= end && drawn < 4_000 {
        let x = mark_x(area, at, len_f, view);
        if x >= area.min.x && x <= area.max.x {
            let index = at / step;
            let color = if index % 16 == 0 {
                Color32::from_rgb(0x5a, 0x5c, 0x64)
            } else if index % 4 == 0 {
                Color32::from_rgb(0x46, 0x48, 0x50)
            } else {
                Color32::from_rgb(0x38, 0x3a, 0x40)
            };
            ui.painter().vline(x, area.y_range(), egui::Stroke::new(1.0, color));
        }
        let next = at.saturating_add(step_i);
        if next <= at {
            break;
        }
        at = next;
        drawn = drawn.saturating_add(1);
    }
}

/// The video chosen for one block, and whether Recycle vids may replace it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ClipChoice {
    source: usize,
    locked: bool,
    /// Full gap this choice was last matched to, in samples. Not the shortened picture end.
    start: u64,
    end: u64,
}

#[derive(Clone)]
struct ClipBoard {
    choices: Vec<ClipChoice>,
    /// One TouchDesigner chain per choice, in the same order. Empty until that clip's TD button is opened.
    setups: Vec<Option<super::touchdesigner::Draft>>,
    /// The clip whose editor is open. Another clip's button replaces it; the same button closes it.
    open: Option<usize>,
    sources_key: u64,
    rng: u64,
}

impl ClipBoard {
    fn fresh() -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(1);
        Self { choices: Vec::new(), setups: Vec::new(), open: None, sources_key: 0, rng: u64::try_from(nanos).unwrap_or(1) | 1 }
    }
}

fn board_id() -> egui::Id {
    egui::Id::unique("timeline-video-generator-clip-board")
}

/// Source index of each block, in order. Empty when the row has not been drawn.
pub fn clip_sources(ctx: &egui::Context) -> Vec<usize> {
    ctx.data(|m| m.get_temp::<ClipBoard>(board_id()).map(|board| board.choices.iter().map(|choice| choice.source).collect()).unwrap_or_default())
}

/// The TouchDesigner chain each block will receive when the generator lays it. `None` until that clip's editor is opened.
pub fn clip_td_payloads(ctx: &egui::Context) -> Vec<Option<serde_json::Value>> {
    ctx.data(|m| {
        m.get_temp::<ClipBoard>(board_id())
            .map(|board| board.setups.iter().map(|setup| setup.as_ref().map(super::touchdesigner::payload)).collect())
            .unwrap_or_default()
    })
}

fn source_key(videos: &[VideoSlot<'_>]) -> u64 {
    let mut hash = 0x517c_c1b7_2722_0a95_u64;
    for video in videos {
        for byte in video.path.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash ^ videos.len() as u64
}

fn rng_next(state: &mut u64) -> u64 {
    if *state == 0 {
        *state = 0x9E37_79B9_7F4A_7C15;
    }
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

/// A source other than `avoid` when another one exists.
fn pick_source(rng: &mut u64, sources: usize, avoid: Option<usize>) -> usize {
    if sources <= 1 {
        return 0;
    }
    let room = match avoid {
        Some(kept) if kept < sources => sources - 1,
        _ => sources,
    };
    let mut n = usize::try_from(rng_next(rng) % u64::try_from(room).unwrap_or(1)).unwrap_or(0);
    if let Some(kept) = avoid
        && kept < sources
        && n >= kept
    {
        n = n.saturating_add(1);
    }
    n.min(sources.saturating_sub(1))
}

fn overlap(a0: u64, a1: u64, b0: u64, b1: u64) -> u64 {
    let left = a0.max(b0);
    let right = a1.min(b1);
    right.saturating_sub(left)
}

/// Keep each choice on its block while a mark is only moved. A new or removed mark matches the
/// block it overlaps, and a block with no match takes the next source in folder order, unlocked.
fn reconcile_choices(choices: &mut Vec<ClipChoice>, bounds: &[u64], sources: usize) -> Vec<Option<usize>> {
    if sources == 0 || bounds.len() < 2 {
        choices.clear();
        return Vec::new();
    }
    let n = bounds.len().saturating_sub(1).min(4_000);
    if choices.len() == n {
        for (i, choice) in choices.iter_mut().enumerate() {
            choice.start = bounds.get(i).copied().unwrap_or(0);
            choice.end = bounds.get(i.saturating_add(1)).copied().unwrap_or(choice.start);
            if choice.source >= sources {
                choice.source = i % sources;
            }
        }
        return (0..n).map(Some).collect();
    }
    let old = std::mem::take(choices);
    let mut used = vec![false; old.len()];
    let mut map = Vec::new();
    for i in 0..n {
        let start = bounds.get(i).copied().unwrap_or(0);
        let end = bounds.get(i.saturating_add(1)).copied().unwrap_or(start);
        let mut best: Option<(usize, u64)> = None;
        for (j, prev) in old.iter().enumerate() {
            if used.get(j).copied().unwrap_or(true) {
                continue;
            }
            let shared = overlap(prev.start, prev.end, start, end);
            if shared > 0 && best.is_none_or(|(_, previous)| shared > previous) {
                best = Some((j, shared));
            }
        }
        let (source, locked) = if let Some((j, _)) = best {
            if let Some(flag) = used.get_mut(j) {
                *flag = true;
            }
            let prev = old.get(j);
            let source = prev.map(|choice| choice.source).filter(|source| *source < sources).unwrap_or(i % sources);
            (source, prev.is_some_and(|choice| choice.locked))
        } else {
            (i % sources, false)
        };
        map.push(best.map(|(j, _)| j));
        choices.push(ClipChoice { source, locked, start, end });
    }
    map
}

/// Move each clip's TouchDesigner chain with the choice that owned it, and keep the open editor on that clip.
fn keep_setups(board: &mut ClipBoard, map: &[Option<usize>]) {
    let same = map.iter().enumerate().all(|(i, prev)| *prev == Some(i));
    if same {
        if board.setups.len() < map.len() {
            board.setups.resize_with(map.len(), || None);
        } else {
            board.setups.truncate(map.len());
        }
    } else {
        let old = std::mem::take(&mut board.setups);
        board.setups = map.iter().map(|prev| prev.and_then(|i| old.get(i).cloned()).flatten()).collect();
    }
    board.open = follow_slot(map, board.open);
}

fn follow_slot(map: &[Option<usize>], open: Option<usize>) -> Option<usize> {
    let open = open?;
    map.iter().position(|prev| *prev == Some(open))
}

fn toggle_td(open: Option<usize>, slot: usize) -> Option<usize> {
    if open == Some(slot) { None } else { Some(slot) }
}

fn show_clip_td(app: &mut FilmcraftApp, ui: &mut egui::Ui, board: &mut ClipBoard, videos: &[VideoSlot<'_>], slot: usize) {
    if board.setups.len() < board.choices.len() {
        board.setups.resize_with(board.choices.len(), || None);
    }
    if board.setups.get(slot).is_none_or(|setup| setup.is_none()) {
        let Some(draft) = super::touchdesigner::blank_draft() else {
            ui.label(tl!("TouchDesigner effect is not available"));
            return;
        };
        let Some(cell) = board.setups.get_mut(slot) else { return };
        *cell = Some(draft);
    }
    let staged = board.choices.get(slot).and_then(|choice| videos.get(choice.source)).map(|video| (video.name, video.path.to_string(), video.info.cloned()));
    let name = staged.as_ref().map(|(name, _, _)| *name).unwrap_or("");
    ui.add_space(6.0);
    ui.label(tlf!("TouchDesigner · {name}", name));
    let Some(Some(draft)) = board.setups.get_mut(slot) else { return };
    if let Some((_, path, info)) = staged {
        draft.preview_path = path;
        draft.preview_title = name.to_string();
        draft.preview_info = info;
    }
    ui.push_id(("clip-td", slot), |ui| super::touchdesigner::embed(app, ui, draft));
}

fn recycle_unlocked(choices: &mut [ClipChoice], sources: usize, rng: &mut u64) {
    if sources == 0 {
        return;
    }
    for choice in choices {
        if choice.locked {
            continue;
        }
        choice.source = pick_source(rng, sources, Some(choice.source));
    }
}

fn refresh_choice(choice: &mut ClipChoice, sources: usize, rng: &mut u64) -> bool {
    if choice.locked || sources == 0 {
        return false;
    }
    choice.source = pick_source(rng, sources, Some(choice.source));
    true
}

/// Song start, each mark at least `frame` samples after the last kept one, then the song end.
fn span_bounds(cuts: &[u64], len: u64, frame: u64) -> Vec<u64> {
    if len < 2 {
        return Vec::new();
    }
    let frame = frame.max(1);
    let mut marks: Vec<u64> = cuts.iter().copied().filter(|cut| *cut > 0 && *cut < len).collect();
    marks.sort_unstable();
    marks.dedup();
    let mut bounds = Vec::with_capacity(marks.len().saturating_add(2));
    bounds.push(0);
    for cut in marks {
        let last = bounds.last().copied().unwrap_or(0);
        if cut.saturating_sub(last) < frame {
            continue;
        }
        bounds.push(cut);
    }
    if bounds.last().copied().unwrap_or(0) < len {
        bounds.push(len);
    }
    bounds
}

fn placed_end(start: u64, next: u64, frame: u64, duration: Option<u64>) -> Option<u64> {
    let span = next.saturating_sub(start);
    if span == 0 {
        return None;
    }
    let frame = frame.max(1);
    let placed = match duration.filter(|dur| *dur > 0) {
        Some(dur) => dur.min(span).max(frame.min(span)),
        None => span,
    };
    let end = start.saturating_add(placed).min(next);
    if end > start { Some(end) } else { None }
}

fn duration_samples(ticks: Option<i64>, rate: u32) -> Option<u64> {
    let ticks = ticks.filter(|tick| *tick > 0)?;
    if rate == 0 {
        return None;
    }
    let samples = filmcraft_time::Tick(ticks).to_units_floor(i64::from(rate));
    u64::try_from(samples).ok().filter(|count| *count > 0)
}

const CLIP_COLORS: [Color32; 8] = [
    Color32::from_rgb(0x3d, 0x7e, 0xa6),
    Color32::from_rgb(0x6b, 0x5b, 0x95),
    Color32::from_rgb(0x3f, 0x8f, 0x6b),
    Color32::from_rgb(0xa6, 0x74, 0x3d),
    Color32::from_rgb(0x8f, 0x4e, 0x6d),
    Color32::from_rgb(0x4e, 0x6f, 0x8f),
    Color32::from_rgb(0x7a, 0x8f, 0x3d),
    Color32::from_rgb(0x8f, 0x5a, 0x3d),
];

struct ClipCorners {
    td: Option<Rect>,
    refresh: Option<Rect>,
    lock: Option<Rect>,
}

/// TD sits at the left, lock at the right, refresh between them. A narrow block keeps TD and the lock.
fn clip_buttons(rect: Rect) -> ClipCorners {
    let side = 14.0;
    let td_w = 20.0;
    let top = rect.min.y + 2.0;
    if rect.height() < side + 2.0 {
        return ClipCorners { td: None, refresh: None, lock: None };
    }
    let lock = (rect.width() >= side + 4.0).then(|| Rect::from_min_size(pos2(rect.max.x - side - 2.0, top), vec2(side, side)));
    let td = {
        let button = Rect::from_min_size(pos2(rect.min.x + 2.0, top), vec2(td_w, side));
        (button.max.x <= rect.max.x - 2.0 && lock.is_none_or(|other| !button.intersects(other))).then_some(button)
    };
    let refresh = lock.and_then(|lock| {
        let button = Rect::from_min_size(pos2(lock.min.x - side - 2.0, top), vec2(side, side));
        (button.min.x >= rect.min.x + 2.0 && td.is_none_or(|other| !button.intersects(other))).then_some(button)
    });
    ClipCorners { td, refresh, lock }
}

fn paint_corner(ui: &egui::Ui, rect: Rect, icon: Icon, color: Color32) {
    ui.painter().rect_filled(rect, 2.0, Color32::from_rgba_unmultiplied(0x14, 0x16, 0x1a, 0xb0));
    let icon_rect = Rect::from_center_size(rect.center(), vec2(12.0, 12.0));
    icons::paint(ui.painter(), icon_rect, icon, color);
}

struct StripPaint<'a> {
    preview: &'a Preview,
    frame: i64,
    videos: &'a [VideoSlot<'a>],
    board: &'a mut ClipBoard,
    elems: &'a mut Vec<(String, egui::Rect, String)>,
}

enum ClipTip<'a> {
    Name(&'a str),
    Lock,
    Unlock,
    Locked,
    New,
    Td,
    HideTd,
}

enum ClipClick {
    Lock(usize),
    Refresh(usize),
    Td(usize),
}

/// Side project for pictures of files the generator has not imported. Ids sit above the media
/// browser's preview ids so the two caches never share a frame.
const SHELF_BASE: u64 = 1 << 45;
/// A folder of previews must not grow this side project without bound.
const SHELF_CAP: usize = 256;

#[derive(Clone)]
struct Shelf {
    ids: BTreeMap<String, u64>,
    project: Arc<Project>,
}

impl Default for Shelf {
    fn default() -> Self {
        Self { ids: BTreeMap::new(), project: Arc::new(Project::default()) }
    }
}

fn with_shelf<R>(ctx: &egui::Context, f: impl FnOnce(&mut Shelf) -> R) -> R {
    ctx.data_mut(|d| f(d.get_temp_mut_or_default(egui::Id::unique("timeline-video-generator-shelf"))))
}

/// Media time for `samples` of the preview's audio rate, kept inside the source.
fn media_time(samples: u64, rate: u32, duration: Tick) -> Tick {
    if rate == 0 || duration.0 <= 0 {
        return Tick::ZERO;
    }
    let units = i64::try_from(samples).unwrap_or(i64::MAX);
    let tick = Tick::from_units(units, i64::from(rate));
    let last = duration.0.saturating_sub(1);
    Tick(tick.0.max(0).min(last))
}

/// The clip the playhead is inside, and how many samples into that clip it is.
/// The empty tail of a short video is not a picture.
fn clip_under(choices: &[ClipChoice], sample: u64, durations: &[Option<u64>], gap: u64) -> Option<(usize, u64)> {
    for (slot, choice) in choices.iter().enumerate() {
        let Some(end) = placed_end(choice.start, choice.end, gap, durations.get(choice.source).copied().flatten()) else { continue };
        if sample >= choice.start && sample < end {
            return Some((slot, sample.saturating_sub(choice.start)));
        }
    }
    None
}

/// Which blocks may ask for a thumbnail this pass: the ones nearest the playhead, at most `limit`.
fn pictured_slots(choices: &[ClipChoice], play: u64, limit: usize) -> Vec<bool> {
    let mut order: Vec<usize> = (0..choices.len()).collect();
    order.sort_by_key(|slot| choices.get(*slot).map(|choice| choice.start.abs_diff(play)).unwrap_or(u64::MAX));
    let mut on = vec![false; choices.len()];
    for slot in order.into_iter().take(limit) {
        if let Some(flag) = on.get_mut(slot) {
            *flag = true;
        }
    }
    on
}

struct Shot<'a> {
    path: &'a str,
    title: &'a str,
    info: &'a filmcraft_media::MediaInfo,
    time: Tick,
    tex: &'a str,
    size: u32,
    prio: u32,
    prefetch: bool,
}

fn shelf_item(
    ctx: &egui::Context,
    path: &str,
    title: &str,
    info: &filmcraft_media::MediaInfo,
) -> Option<(Arc<Project>, ItemId, filmcraft_time::FrameRate, u32)> {
    let video = info.video.as_ref()?;
    let width = video.width.max(1);
    let rate = video.frame_rate;
    let found = with_shelf(ctx, |shelf| {
        if let Some(id) = shelf.ids.get(path).copied() {
            return Some((shelf.project.clone(), ItemId(id)));
        }
        if shelf.ids.len() >= SHELF_CAP {
            return None;
        }
        let id = SHELF_BASE.saturating_add(shelf.ids.len() as u64);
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
    Some((found.0, found.1, rate, width))
}

fn paint_edit(app: &mut FilmcraftApp, ui: &egui::Ui, rect: Rect, preview: &Preview, board: &ClipBoard, videos: &[VideoSlot<'_>], frame: i64) {
    ui.painter().rect_filled(rect, 4.0, Color32::from_rgb(0x14, 0x16, 0x1a));
    let gap = frame_samples(frame, preview.rate);
    let durations: Vec<Option<u64>> = videos.iter().map(|video| duration_samples(video.ticks, preview.rate)).collect();
    let play = preview.cursor.load(Ordering::Relaxed);
    let Some((slot, offset)) = clip_under(&board.choices, play, &durations, gap) else { return };
    let Some(choice) = board.choices.get(slot) else { return };
    let Some(video) = videos.get(choice.source) else { return };
    let Some(info) = video.info else { return };
    paint_shot(
        app,
        ui,
        rect,
        Shot {
            path: video.path,
            title: video.name,
            info,
            time: media_time(offset, preview.rate, info.duration),
            tex: "vg-edit",
            size: 320,
            prio: 1,
            prefetch: preview.playing,
        },
    );
    if !video.name.is_empty() {
        let bar = Rect::from_min_max(pos2(rect.min.x, rect.max.y - 18.0), rect.max);
        ui.painter().rect_filled(bar, 0.0, Color32::from_rgba_unmultiplied(0x14, 0x16, 0x1a, 0xb0));
        ui.painter().text(pos2(rect.min.x + 6.0, bar.center().y), egui::Align2::LEFT_CENTER, video.name, Tokens::ui(12.0), Color32::from_rgb(0xf2, 0xf2, 0xf4));
    }
}

fn paint_shot(app: &mut FilmcraftApp, ui: &egui::Ui, rect: Rect, shot: Shot<'_>) {
    let Some((project, id, rate, src_w)) = shelf_item(ui.ctx(), shot.path, shot.title, shot.info) else { return };
    let frame = rate.frame_at(shot.time);
    let key = crate::frames::FrameKey { target: crate::frames::Target::Item(id), frame, size: shot.size, revision: 0, draft: false };
    let ready = app.frames.get(&key).or_else(|| app.frames.nearest(crate::frames::Target::Item(id), frame, shot.size, 0, 12));
    if ready.is_none() {
        let scale = shot.size as f32 / src_w.max(1) as f32;
        app.frames.request(key, rate.tick_of(frame), scale, &project, shot.prio);
    }
    if shot.prefetch {
        let ahead = frame.saturating_add(1);
        let next = crate::frames::FrameKey { frame: ahead, ..key };
        if app.frames.get(&next).is_none() {
            app.frames.request(next, rate.tick_of(ahead), shot.size as f32 / src_w.max(1) as f32, &project, shot.prio.saturating_add(1));
        }
    }
    let Some(img) = ready else { return };
    let tex = app.texture_for(ui.ctx(), shot.tex, key, &img);
    let fitted = crate::panels::monitor::fit(rect, img.w as f32, img.h as f32);
    ui.painter().image(tex, fitted, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

struct Thumb<'a> {
    videos: &'a [VideoSlot<'a>],
    preview: &'a Preview,
    slot: usize,
    source: usize,
    start: u64,
    end: u64,
    play: u64,
    pictured: bool,
}

fn paint_clip_thumb(app: &mut FilmcraftApp, ui: &egui::Ui, rect: Rect, thumb: Thumb<'_>) {
    if !thumb.pictured {
        return;
    }
    let Some(video) = thumb.videos.get(thumb.source) else { return };
    let Some(info) = video.info else { return };
    let play_here = thumb.play >= thumb.start && thumb.play < thumb.end;
    let offset = if play_here { thumb.play.saturating_sub(thumb.start) } else { thumb.end.saturating_sub(thumb.start).saturating_mul(3) / 10 };
    let tex = if play_here { "vg-live".to_string() } else { format!("vg-slot-{}", thumb.slot) };
    paint_shot(
        app,
        ui,
        rect,
        Shot {
            path: video.path,
            title: video.name,
            info,
            time: media_time(offset, thumb.preview.rate, info.duration),
            tex: &tex,
            size: 96,
            prio: if play_here { 2 } else { 50 },
            prefetch: play_here && thumb.preview.playing,
        },
    );
}

fn paint_clip_strip(app: &mut FilmcraftApp, ui: &egui::Ui, area: Rect, resp: &egui::Response, strip: &mut StripPaint<'_>) {
    const STRIP_BG: Color32 = Color32::from_rgb(0x24, 0x26, 0x2a);
    ui.painter().rect_filled(area, 4.0, STRIP_BG);
    let len = strip.preview.samples.len() as u64;
    let gap = frame_samples(strip.frame, strip.preview.rate);
    let durations: Vec<Option<u64>> = strip.videos.iter().map(|video| duration_samples(video.ticks, strip.preview.rate)).collect();
    let len_f = len.max(1) as f32;
    let view = strip.preview.view();
    let pointer = resp.hover_pos().or(resp.interact_pointer_pos());
    let clicked = resp.clicked();
    let choices = strip.board.choices.clone();
    let play = strip.preview.cursor.load(Ordering::Relaxed);
    let pictured = pictured_slots(&choices, play, 24);
    let mut hover: Option<ClipTip<'_>> = None;
    let mut click: Option<ClipClick> = None;
    for (slot, choice) in choices.iter().enumerate() {
        let Some(end) = placed_end(choice.start, choice.end, gap, durations.get(choice.source).copied().flatten()) else { continue };
        let x0 = mark_x(area, choice.start, len_f, view);
        let x1 = mark_x(area, end, len_f, view);
        let left = x0.max(area.min.x);
        let right = (x1 - 1.0).min(area.max.x);
        if !(right - left).is_finite() || right - left < 1.0 {
            continue;
        }
        let rect = Rect::from_min_max(pos2(left, area.min.y + 3.0), pos2(right, area.max.y - 3.0));
        let color = CLIP_COLORS[choice.source % CLIP_COLORS.len()];
        ui.painter().rect_filled(rect, 3.0, color);
        let play_here = play >= choice.start && play < end;
        paint_clip_thumb(
            app,
            ui,
            rect,
            Thumb {
                videos: strip.videos,
                preview: strip.preview,
                slot,
                source: choice.source,
                start: choice.start,
                end,
                play,
                pictured: pictured.get(slot).copied().unwrap_or(false),
            },
        );
        if play_here {
            ui.painter().rect_stroke(rect, 3.0, egui::Stroke::new(2.0, PLAYBACK), egui::StrokeKind::Inside);
        }
        let name = strip.videos.get(choice.source).map(|video| video.name).unwrap_or("");
        let buttons = clip_buttons(rect);
        let text_left = buttons.td.map(|button| button.max.x + 2.0).unwrap_or(rect.min.x + 4.0);
        let text_right = buttons.refresh.or(buttons.lock).map(|button| button.min.x - 2.0).unwrap_or(rect.max.x);
        if text_right - text_left >= 28.0 && !name.is_empty() {
            let clip = Rect::from_min_max(pos2(text_left, rect.max.y - 16.0), pos2(text_right, rect.max.y)).intersect(ui.clip_rect());
            ui.painter().rect_filled(clip, 0.0, Color32::from_rgba_unmultiplied(0x14, 0x16, 0x1a, 0xb0));
            ui.painter().with_clip_rect(clip).text(
                pos2(clip.min.x, clip.center().y),
                egui::Align2::LEFT_CENTER,
                name,
                Tokens::ui(11.5),
                Color32::from_rgb(0xf2, 0xf2, 0xf4),
            );
        }
        let open_td = strip.board.open == Some(slot);
        if let Some(td) = buttons.td {
            let fill = if open_td { Color32::from_rgb(0x3d, 0x6f, 0x9a) } else { Color32::from_rgba_unmultiplied(0x14, 0x16, 0x1a, 0xb0) };
            ui.painter().rect_filled(td, 2.0, fill);
            ui.painter().text(td.center(), egui::Align2::CENTER_CENTER, "TD", Tokens::ui(9.0), Color32::from_rgb(0xf2, 0xf2, 0xf4));
            strip.elems.push((format!("timelineVideoGenerator.previewClip.{slot}.td"), td, "TD".into()));
        }
        if let Some(refresh) = buttons.refresh {
            let refresh_color = if choice.locked { Color32::from_rgb(0x6a, 0x6e, 0x76) } else { Color32::from_rgb(0xf2, 0xf2, 0xf4) };
            paint_corner(ui, refresh, Icon::Reset, refresh_color);
            strip.elems.push((format!("timelineVideoGenerator.previewClip.{slot}.refresh"), refresh, "New video".into()));
        }
        if let Some(lock) = buttons.lock {
            let lock_color = if choice.locked { Color32::from_rgb(0xf2, 0xe2, 0x8a) } else { Color32::from_rgb(0xf2, 0xf2, 0xf4) };
            paint_corner(ui, lock, if choice.locked { Icon::Lock } else { Icon::Unlock }, lock_color);
            strip.elems.push((format!("timelineVideoGenerator.previewClip.{slot}.lock"), lock, "Lock".into()));
        }
        if clicked && let Some(pointer) = pointer {
            if buttons.lock.is_some_and(|lock| lock.contains(pointer)) {
                click = Some(ClipClick::Lock(slot));
            } else if buttons.refresh.is_some_and(|refresh| refresh.contains(pointer)) {
                click = Some(ClipClick::Refresh(slot));
            } else if buttons.td.is_some_and(|td| td.contains(pointer)) {
                click = Some(ClipClick::Td(slot));
            }
        }
        if pointer.is_some_and(|p| buttons.lock.is_some_and(|lock| lock.contains(p))) {
            hover = Some(if choice.locked { ClipTip::Unlock } else { ClipTip::Lock });
        } else if pointer.is_some_and(|p| buttons.refresh.is_some_and(|refresh| refresh.contains(p))) {
            hover = Some(if choice.locked { ClipTip::Locked } else { ClipTip::New });
        } else if pointer.is_some_and(|p| buttons.td.is_some_and(|td| td.contains(p))) {
            hover = Some(if open_td { ClipTip::HideTd } else { ClipTip::Td });
        }
        if hover.is_none() && pointer.is_some_and(|p| rect.contains(p)) && !name.is_empty() {
            hover = Some(ClipTip::Name(name));
        }
    }
    match click {
        Some(ClipClick::Lock(slot)) => {
            if let Some(choice) = strip.board.choices.get_mut(slot) {
                choice.locked = !choice.locked;
            }
        }
        Some(ClipClick::Refresh(slot)) => {
            let sources = strip.videos.len();
            let mut rng = strip.board.rng;
            let changed = strip.board.choices.get_mut(slot).is_some_and(|choice| refresh_choice(choice, sources, &mut rng));
            if changed {
                strip.board.rng = rng;
            }
        }
        Some(ClipClick::Td(slot)) => strip.board.open = toggle_td(strip.board.open, slot),
        None => {}
    }
    if let Some(x) = playhead_x(strip.preview, area) {
        ui.painter().vline(x, area.y_range(), egui::Stroke::new(2.0, PLAYBACK));
    }
    if let Some(tip) = hover {
        let text = match tip {
            ClipTip::Name(name) => name.to_string(),
            ClipTip::Lock => tl!("Lock").to_string(),
            ClipTip::Unlock => tl!("Unlock").to_string(),
            ClipTip::Locked => tl!("Locked").to_string(),
            ClipTip::New => tl!("New video").to_string(),
            ClipTip::Td => tl!("TouchDesigner").to_string(),
            ClipTip::HideTd => tl!("Hide TouchDesigner").to_string(),
        };
        let _ = resp.clone().on_hover_text(text);
    }
}

fn paint_waveform(ui: &egui::Ui, area: Rect, preview: &Preview, tokens: &Tokens, bpm: Option<f64>) {
    const WAVE_BG: Color32 = Color32::from_rgb(0x2c, 0x2e, 0x32);
    ui.painter().rect_filled(area, 4.0, WAVE_BG);
    paint_tempo_grid(ui, area, preview, bpm);
    let ppp = ui.pixels_per_point().max(1.0);
    let wanted = (area.width() * ppp).round().max(1.0) as usize;
    let view = preview.view();
    let peaks = peaks_for_view(preview.samples.as_slice(), &preview.wave, view, wanted);
    let mid = (area.min.y + area.max.y) * 0.5;
    let half = (area.height() * 0.5 - 3.0).max(1.0);
    ui.painter().hline(area.x_range(), mid, egui::Stroke::new(1.0, tokens.plot_grid));
    if !peaks.is_empty() {
        let count = peaks.len() as f32;
        let col_w = area.width() / count;
        let stroke_w = col_w.max(1.0 / ppp);
        for (i, (lo, hi)) in peaks.iter().enumerate() {
            let x = area.min.x + (i as f32 + 0.5) * col_w;
            let y_hi = mid - hi.clamp(-1.0, 1.0) * half;
            let y_lo = mid - lo.clamp(-1.0, 1.0) * half;
            let top = y_hi.min(y_lo);
            let bot = y_hi.max(y_lo).max(top + stroke_w);
            ui.painter().vline(x, top..=bot, egui::Stroke::new(stroke_w, tokens.icon));
        }
    }
    let len = preview.samples.len().max(1) as f32;
    let x_range = area.x_range();
    for (index, sample) in preview.cuts.iter().enumerate() {
        let x = mark_x(area, *sample, len, view);
        if x < x_range.min || x > x_range.max {
            continue;
        }
        let bands = preview.cut_bands.get(index).copied().unwrap_or([false; 3]);
        paint_cut(ui, area, x, bands, tokens);
    }
    if !preview.samples.is_empty() {
        let at = preview.cursor.load(Ordering::Relaxed);
        let x = mark_x(area, at, len, view);
        if x >= x_range.min && x <= x_range.max {
            ui.painter().vline(x, area.y_range(), egui::Stroke::new(2.0, PLAYBACK));
            let handle = Rect::from_center_size(pos2(x, area.min.y + 6.0), vec2(10.0, 10.0));
            ui.painter().rect_filled(handle, 2.0, PLAYBACK);
        }
    }
}

/// One color per region that made the mark, bass then mids then treble. No region means the user added it.
fn mark_regions(bands: [bool; 3]) -> [Option<Region>; 3] {
    let mut out = [None; 3];
    let mut n = 0usize;
    let sources = [(bands[0], Region::Bass), (bands[1], Region::Mids), (bands[2], Region::Treble)];
    for (on, region) in sources {
        if !on {
            continue;
        }
        if let Some(slot) = out.get_mut(n) {
            *slot = Some(region);
            n = n.saturating_add(1);
        }
    }
    out
}

fn paint_cut(ui: &egui::Ui, area: Rect, x: f32, bands: [bool; 3], tokens: &Tokens) {
    let regions = mark_regions(bands);
    let count = regions.iter().filter(|region| region.is_some()).count().max(1);
    let height = area.height().max(1.0);
    let step = height / count as f32;
    for (i, region) in regions.iter().enumerate().take(count) {
        let color = region.map(|region| region_color(region, tokens)).unwrap_or(Color32::WHITE);
        let y0 = area.min.y + step * i as f32;
        let y1 = if i + 1 == count { area.max.y } else { y0 + step };
        ui.painter().vline(x, y0..=y1, egui::Stroke::new(2.0, color));
    }
    let handle = Rect::from_center_size(pos2(x, area.min.y + 5.0), vec2(8.0, 8.0));
    if count == 1 {
        let color = regions.first().copied().flatten().map(|region| region_color(region, tokens)).unwrap_or(Color32::WHITE);
        ui.painter().rect_filled(handle, 2.0, color);
        return;
    }
    let slice = handle.height() / count as f32;
    for (i, region) in regions.iter().enumerate().take(count) {
        let color = region.map(|region| region_color(region, tokens)).unwrap_or(Color32::WHITE);
        let y0 = handle.min.y + slice * i as f32;
        let y1 = if i + 1 == count { handle.max.y } else { y0 + slice };
        ui.painter().rect_filled(Rect::from_min_max(pos2(handle.min.x, y0), pos2(handle.max.x, y1)), 0.0, color);
    }
}

struct Fader<'a> {
    label: &'a str,
    id: &'a str,
    release_id: &'a str,
    color: Color32,
    level: f32,
    value: &'a mut f32,
    release: &'a mut f32,
    flash: f32,
}

fn energy_strip(ui: &mut egui::Ui, app: &mut FilmcraftApp, preview: &Preview, elems: &mut Vec<(String, egui::Rect, String)>) {
    let levels = region_levels(&preview.bands, preview.rate.max(2)).map(|level| scale(level, preview.gain));
    let now = ui.input(|i| i.time);
    let flashes = preview.flashed.map(|started| flash_strength(started, now));
    let row = ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
        band_fader(
            ui,
            120.0,
            Fader {
                label: tl!("Bass"),
                id: "timelineVideoGenerator.previewThresholdBass",
                release_id: "timelineVideoGenerator.previewReleaseBass",
                color: region_color(Region::Bass, &app.tokens),
                level: levels[0],
                value: &mut app.ui.preview_threshold_bass,
                release: &mut app.ui.preview_release_bass,
                flash: flashes[0],
            },
            elems,
        );
        band_fader(
            ui,
            120.0,
            Fader {
                label: tl!("Mids"),
                id: "timelineVideoGenerator.previewThresholdMids",
                release_id: "timelineVideoGenerator.previewReleaseMids",
                color: region_color(Region::Mids, &app.tokens),
                level: levels[1],
                value: &mut app.ui.preview_threshold_mids,
                release: &mut app.ui.preview_release_mids,
                flash: flashes[1],
            },
            elems,
        );
        band_fader(
            ui,
            120.0,
            Fader {
                label: tl!("Treble"),
                id: "timelineVideoGenerator.previewThresholdTreble",
                release_id: "timelineVideoGenerator.previewReleaseTreble",
                color: region_color(Region::Treble, &app.tokens),
                level: levels[2],
                value: &mut app.ui.preview_threshold_treble,
                release: &mut app.ui.preview_release_treble,
                flash: flashes[2],
            },
            elems,
        );
        mix_column(ui, app, elems);
    });
    elems.push(("timelineVideoGenerator.previewEnergy".into(), row.response.rect, "Track energy".into()));
}

fn band_fader(ui: &mut egui::Ui, height: f32, fader: Fader<'_>, elems: &mut Vec<(String, egui::Rect, String)>) {
    let flash = if fader.flash.is_finite() { fader.flash.clamp(0.0, 1.0) } else { 0.0 };
    ui.vertical(|ui| {
        ui.set_min_width(148.0);
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new(fader.label).color(fader.color));
        });
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (meter, _) = ui.allocate_exact_size(vec2(22.0, height), Sense::hover());
            paint_level(ui, meter, fader.level, *fader.value, fader.color);
            let threshold = vertical_slider(ui, height, fader.value, 0.0..=100.0, fader.id, elems, false);
            flash_grip(ui, threshold, *fader.value, flash, fader.color);
            vertical_slider(ui, height, fader.release, 10.0..=2000.0, fader.release_id, elems, true);
        });
    });
}

fn vertical_slider(
    ui: &mut egui::Ui,
    height: f32,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    id: &str,
    elems: &mut Vec<(String, egui::Rect, String)>,
    milliseconds: bool,
) -> Rect {
    let mut rect = Rect::NOTHING;
    ui.vertical(|ui| {
        ui.spacing_mut().slider_width = height;
        let response = ui.add(egui::Slider::new(value, range).vertical().show_value(false).step_by(1.0));
        rect = response.rect;
        if milliseconds {
            let _ = response.clone().on_hover_text(tl!("Release"));
        }
        elems.push((id.into(), response.rect, format!("{:.0}", *value)));
        let readout = if milliseconds { format!("{:.0} ms", *value) } else { format!("{:.0}", *value) };
        ui.vertical_centered(|ui| {
            ui.label(readout);
        });
    });
    rect
}

fn paint_level(ui: &egui::Ui, meter: Rect, level: f32, threshold: f32, color: Color32) {
    ui.painter().rect_filled(meter, 2.0, ui.visuals().extreme_bg_color);
    let level = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
    let filled = meter.height() * level;
    let bar = Rect::from_min_max(pos2(meter.min.x + 2.0, meter.max.y - 2.0 - filled), pos2(meter.max.x - 2.0, meter.max.y - 2.0));
    if filled > 0.5 {
        ui.painter().rect_filled(bar, 1.0, color);
    }
    let line = if threshold.is_finite() { threshold.clamp(0.0, 100.0) / 100.0 } else { 0.5 };
    let y = meter.max.y - 2.0 - (meter.height() - 4.0) * line;
    ui.painter().hline(meter.x_range(), y, egui::Stroke::new(1.0, ui.visuals().text_color()));
}

/// Paint the threshold grip in its band color. `value` is 0–100, with 0 at the bottom.
fn flash_grip(ui: &egui::Ui, rect: Rect, value: f32, flash: f32, color: Color32) {
    if flash <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let t = if value.is_finite() { (value / 100.0).clamp(0.0, 1.0) } else { 0.5 };
    let radius = rect.width() / 2.5;
    let span = rect.y_range().shrink(radius);
    let y = span.max + (span.min - span.max) * t;
    let center = pos2(rect.center().x, y);
    let alpha = (255.0 * flash).round().clamp(0.0, 255.0) as u8;
    let [red, green, blue, _] = color.to_srgba_unmultiplied();
    let lit = Color32::from_rgba_unmultiplied(red, green, blue, alpha);
    match ui.visuals().handle_shape {
        egui::style::HandleShape::Circle => {
            ui.painter().circle_filled(center, radius, lit);
        }
        egui::style::HandleShape::Rect { aspect_ratio } => {
            let aspect = if aspect_ratio.is_finite() { aspect_ratio.max(0.0) } else { 1.0 };
            let grip = Rect::from_center_size(center, vec2(radius * 2.0, radius * aspect * 2.0));
            ui.painter().rect_filled(grip, ui.visuals().widgets.inactive.corner_radius, lit);
        }
    }
}

fn band_edges(rate: u32) -> Vec<f32> {
    let nyquist = rate as f32 / 2.0;
    let lo = 40.0_f32.min(nyquist.max(1.0));
    let hi = nyquist.max(lo + 1.0);
    let (log_lo, log_hi) = (lo.ln(), hi.ln());
    (0..=BANDS).map(|i| (log_lo + (log_hi - log_lo) * i as f32 / BANDS as f32).exp()).collect()
}

fn band_centers(rate: u32) -> Vec<f32> {
    let edges = band_edges(rate);
    edges
        .windows(2)
        .filter_map(|pair| {
            let lo = *pair.first()?;
            let hi = *pair.get(1)?;
            Some((lo * hi).sqrt())
        })
        .collect()
}

/// One density edit. `Join` removes the cut at that index. `Split` inserts a cut on the 32nd grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoteEdit {
    Join(usize),
    Split(u64),
}

/// The outer quarter of a span, on the side of a real cut, joins that cut. The middle half
/// splits the span in two on `step` (one 32nd). Song start and end are not cuts.
fn note_gesture(cuts: &[u64], sample: u64, step: u64, len: u64, gap: u64) -> Option<NoteEdit> {
    if step == 0 || len < 2 {
        return None;
    }
    let sample = sample.min(len.saturating_sub(1));
    let gap = gap.max(1);
    let mut rows: Vec<(u64, usize)> = cuts.iter().copied().enumerate().filter(|(_, at)| *at > 0 && *at < len).map(|(index, at)| (at, index)).collect();
    rows.sort_by_key(|(at, _)| *at);
    rows.dedup_by_key(|row| row.0);
    if let Some((_, index)) = rows.iter().find(|(at, _)| *at == sample) {
        return Some(NoteEdit::Join(*index));
    }
    let mut edges = Vec::with_capacity(rows.len().saturating_add(2));
    edges.push(0);
    edges.extend(rows.iter().map(|(at, _)| *at));
    edges.push(len);
    let mut span = 0usize;
    let spans = edges.len().saturating_sub(1);
    for i in 0..spans {
        let start = edges.get(i).copied().unwrap_or(0);
        let end = edges.get(i.saturating_add(1)).copied().unwrap_or(len);
        let last = i.saturating_add(1) == spans;
        let inside = if last { sample >= start && sample <= end } else { sample >= start && sample < end };
        if inside {
            span = i;
            break;
        }
    }
    let start = edges.get(span).copied().unwrap_or(0);
    let end = edges.get(span.saturating_add(1)).copied().unwrap_or(len);
    let width = end.saturating_sub(start);
    if width < 2 {
        return None;
    }
    let pos = sample.saturating_sub(start);
    let border = width / 4;
    if border > 0 && pos < border {
        return rows.iter().find(|(at, _)| *at == start).map(|(_, index)| NoteEdit::Join(*index));
    }
    if border > 0 && pos >= width.saturating_sub(border) {
        return rows.iter().find(|(at, _)| *at == end).map(|(_, index)| NoteEdit::Join(*index));
    }
    split_span(start, end, step, gap).map(NoteEdit::Split)
}

/// The grid point nearest the middle of `start..end`, strictly inside it and at least `gap` from either end.
fn split_span(start: u64, end: u64, step: u64, gap: u64) -> Option<u64> {
    let width = end.saturating_sub(start);
    if step == 0 || width < 2 {
        return None;
    }
    let mid = start.saturating_add(width / 2);
    let lo = start.saturating_add(gap.max(1));
    let hi = end.saturating_sub(gap.max(1));
    if lo > hi {
        return None;
    }
    let on_grid = mid > start && mid < end && mid.is_multiple_of(step) && mid >= lo && mid <= hi;
    let at = if on_grid { mid } else { nearest_on_grid(mid, step, lo, hi)? };
    if at > start && at < end { Some(at) } else { None }
}

fn edit_note_at(preview: &mut Preview, area: Rect, x: f32, frame: i64, bpm: Option<f64>) {
    let len = preview.samples.len() as u64;
    if len < 2 {
        return;
    }
    let Some(bpm) = bpm else { return };
    let Some(step) = samples_per_thirty_second(preview.rate, bpm) else { return };
    let sample = sample_at(area, x, preview.samples.len(), preview.view());
    let gap = frame_samples(frame, preview.rate);
    if let Some(edit) = note_gesture(&preview.cuts, sample, step, len, gap) {
        apply_note_edit(preview, edit, gap, len);
    }
}

fn apply_note_edit(preview: &mut Preview, edit: NoteEdit, gap: u64, len: u64) {
    match edit {
        NoteEdit::Join(index) => {
            let Some(cuts) = without_cut(&preview.cuts, index) else { return };
            if index < preview.cut_bands.len() {
                preview.cut_bands.remove(index);
            }
            preview.cuts = cuts;
            commit_cuts(preview);
        }
        NoteEdit::Split(sample) => {
            let Some(cuts) = inserted_cut(&preview.cuts, sample, gap, len) else { return };
            let idx = cuts.partition_point(|cut| *cut < sample);
            if preview.cut_bands.len().saturating_add(1) == cuts.len() {
                preview.cut_bands.insert(idx.min(preview.cut_bands.len()), [false; 3]);
            }
            preview.cuts = cuts;
            commit_cuts(preview);
        }
    }
}

/// A line where the next click will split (pale) or join (warm).
fn paint_note_hover(ui: &egui::Ui, area: Rect, preview: &Preview, resp: &egui::Response, frame: i64, bpm: Option<f64>) {
    if !preview.note_edit || !resp.hovered() {
        return;
    }
    let Some(pointer) = resp.hover_pos() else { return };
    let len = preview.samples.len() as u64;
    if len < 2 {
        return;
    }
    let Some(bpm) = bpm else { return };
    let Some(step) = samples_per_thirty_second(preview.rate, bpm) else { return };
    let sample = sample_at(area, pointer.x, preview.samples.len(), preview.view());
    let gap = frame_samples(frame, preview.rate);
    let Some(edit) = note_gesture(&preview.cuts, sample, step, len, gap) else { return };
    let (at, color) = match edit {
        NoteEdit::Split(sample) => (sample, Color32::from_rgb(0xc8, 0xd0, 0x70)),
        NoteEdit::Join(index) => {
            let Some(sample) = preview.cuts.get(index).copied() else { return };
            (sample, Color32::from_rgb(0xd0, 0x70, 0x70))
        }
    };
    let x = mark_x(area, at, preview.samples.len().max(1) as f32, preview.view());
    ui.painter().vline(x, area.y_range(), egui::Stroke::new(2.0, color));
}

/// Cuts after painting `from..=to` onto the note grid of `step`.
///
/// Every note the stroke touches is opened: a cut at its start and at its end, except the song's
/// own start and end. Cuts already inside that stretch are dropped. Cuts outside stay, and a new
/// cut closer than `gap` to one of those is left out. `None` when the list would not change.
fn align_region(cuts: &[u64], from: u64, to: u64, step: u64, gap: u64, len: u64) -> Option<Vec<u64>> {
    if step == 0 || gap == 0 || len < 2 {
        return None;
    }
    let last = len.saturating_sub(1);
    let a = from.min(to).min(last);
    let b = from.max(to).min(last);
    let span_start = (a / step).saturating_mul(step);
    let span_end = (b / step).saturating_add(1).saturating_mul(step).min(len);
    let first_legal = gap;
    let last_legal = len.saturating_sub(gap);
    if first_legal > last_legal {
        return None;
    }
    let mut at = if span_start == 0 { step } else { span_start };
    if at < first_legal {
        at = first_legal.div_ceil(step).saturating_mul(step);
    }
    let mut grid = Vec::new();
    // A stroke across a long song must not allocate one cut per sample.
    let mut guard = 0u32;
    while at >= span_start && at <= span_end && at <= last_legal && at < len && guard < 8_000 {
        if at > 0 {
            grid.push(at);
        }
        let next = at.saturating_add(step);
        if next <= at {
            break;
        }
        at = next;
        guard = guard.saturating_add(1);
    }
    let mut spaced = Vec::new();
    for point in grid {
        if spaced.last().is_none_or(|prev: &u64| point.saturating_sub(*prev) >= gap) {
            spaced.push(point);
        }
    }
    let mut kept: Vec<u64> = cuts.iter().copied().filter(|cut| (*cut < span_start || *cut > span_end) && *cut > 0 && *cut < len).collect();
    kept.sort_unstable();
    kept.dedup();
    spaced.retain(|point| kept.iter().all(|cut| point.abs_diff(*cut) >= gap));
    let mut merged = kept;
    merged.extend(spaced);
    merged.sort_unstable();
    merged.dedup();
    if merged.as_slice() == cuts { None } else { Some(merged) }
}

fn align_note_picker(ui: &mut egui::Ui, preview: &mut Preview, elems: &mut Vec<(String, egui::Rect, String)>, enabled: bool) {
    let notes = filmcraft_project::effect::NOTES;
    let index = usize::from(preview.align_note).min(notes.len().saturating_sub(1));
    let shown = notes.get(index).copied().unwrap_or("1/4");
    ui.add_enabled_ui(enabled, |ui| {
        let combo = craft_ui::ComboBox::from_id_salt("video-generator-align-note").width(88.0).selected_text(shown).show_ui(ui, |ui| {
            for (i, name) in notes.iter().copied().enumerate() {
                let row = ui.selectable_label(index == i, name);
                if row.clicked() {
                    preview.align_note = u8::try_from(i).unwrap_or(2);
                }
                elems.push((format!("timelineVideoGenerator.previewAlignNote.{i}"), row.rect, name.to_string()));
            }
        });
        elems.push(("timelineVideoGenerator.previewAlignNote".into(), combo.response.rect, shown.to_string()));
        let _ = combo.response.clone().on_hover_text(tl!("The note length Align to paints."));
    });
}

fn paint_align(preview: &mut Preview, resp: &egui::Response, area: Rect, frame: i64, bpm: Option<f64>) {
    let len = preview.samples.len() as u64;
    let Some(bpm) = bpm else { return };
    let Some(step) = samples_per_align_note(preview.rate, bpm, usize::from(preview.align_note)) else { return };
    let Some(pointer) = resp.interact_pointer_pos() else {
        if resp.drag_stopped() {
            preview.align_from = None;
        }
        return;
    };
    let sample = sample_at(area, pointer.x, preview.samples.len(), preview.view());
    if resp.drag_started() {
        preview.align_from = Some(sample);
    }
    if resp.drag_started() || resp.dragged() || resp.clicked() {
        let from = preview.align_from.unwrap_or(sample);
        apply_align(preview, from, sample, step, frame_samples(frame, preview.rate), len);
    }
    if resp.drag_stopped() {
        preview.align_from = None;
    }
}

fn apply_align(preview: &mut Preview, from: u64, to: u64, step: u64, gap: u64, len: u64) {
    let Some(cuts) = align_region(&preview.cuts, from, to, step, gap, len) else { return };
    let old_cuts = std::mem::take(&mut preview.cuts);
    let old_bands = std::mem::take(&mut preview.cut_bands);
    preview.cuts = cuts;
    preview.cut_bands =
        preview.cuts.iter().map(|sample| old_cuts.iter().position(|cut| cut == sample).and_then(|i| old_bands.get(i).copied()).unwrap_or([false; 3])).collect();
    commit_cuts(preview);
}

/// Pale lines on the note a click would align, before the stroke begins.
fn paint_align_hover(ui: &egui::Ui, area: Rect, preview: &Preview, resp: &egui::Response, frame: i64, bpm: Option<f64>) {
    if !preview.align_paint || preview.align_from.is_some() || !resp.hovered() {
        return;
    }
    let Some(pointer) = resp.hover_pos() else { return };
    let len = preview.samples.len() as u64;
    let Some(bpm) = bpm else { return };
    let Some(step) = samples_per_align_note(preview.rate, bpm, usize::from(preview.align_note)) else { return };
    let sample = sample_at(area, pointer.x, preview.samples.len(), preview.view());
    let Some(points) = align_region(&preview.cuts, sample, sample, step, frame_samples(frame, preview.rate), len) else { return };
    let color = Color32::from_rgb(0x7e, 0xc8, 0xe3);
    for at in points {
        if preview.cuts.binary_search(&at).is_ok() {
            continue;
        }
        let x = mark_x(area, at, preview.samples.len().max(1) as f32, preview.view());
        ui.painter().vline(x, area.y_range(), egui::Stroke::new(2.0, color));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarised_regions_are_the_average_of_their_columns() {
        let mut bands = [0.0f32; BANDS];
        let centers = band_centers(48_000);
        for (i, hz) in centers.iter().enumerate() {
            bands[i] = if *hz < BASS_HZ {
                0.4
            } else if *hz < TREBLE_HZ {
                0.6
            } else {
                0.8
            };
        }
        let regions = region_levels(&bands, 48_000);
        assert!(centers.iter().any(|hz| *hz < BASS_HZ), "bass columns exist");
        assert!(centers.iter().any(|hz| *hz >= BASS_HZ && *hz < TREBLE_HZ), "mid columns exist");
        assert!(centers.iter().any(|hz| *hz >= TREBLE_HZ), "treble columns exist");
        assert!((regions[0] - 0.4).abs() < 1e-4, "bass average: {}", regions[0]);
        assert!((regions[1] - 0.6).abs() < 1e-4, "mid average: {}", regions[1]);
        assert!((regions[2] - 0.8).abs() < 1e-4, "treble average: {}", regions[2]);
    }

    #[test]
    fn the_analyser_gain_lifts_the_loudest_column_to_the_top() {
        assert!((display_gain(0.4) - 2.5).abs() < 1e-4);
        assert!((scale(0.4, display_gain(0.4)) - 1.0).abs() < 1e-4);
        assert_eq!(display_gain(0.0), 1.0);
        assert_eq!(display_gain(1.0), 1.0);
    }

    #[test]
    fn a_threshold_crossing_is_a_rising_edge() {
        let hops = vec![(0_u64, [0.2, 0.0, 0.0]), (100, [0.8, 0.0, 0.0]), (200, [0.9, 0.0, 0.0]), (300, [0.1, 0.2, 0.0]), (400, [0.1, 0.7, 0.9])];
        assert_eq!(cut_samples(&hops, 1.0, [0.5, 0.5, 0.5], [0, 0, 0]), vec![100, 400]);
        let already = vec![(0_u64, [0.9, 0.0, 0.0]), (100, [0.9, 0.0, 0.0])];
        assert!(cut_samples(&already, 1.0, [0.5, 0.5, 0.5], [0, 0, 0]).is_empty(), "a song that starts above the line does not cut there");
    }

    #[test]
    fn a_release_holds_the_same_band() {
        let bass = vec![
            (0_u64, [0.2, 0.0, 0.0]),
            (1_000, [0.8, 0.0, 0.0]),
            (1_500, [0.1, 0.0, 0.0]),
            (2_000, [0.8, 0.0, 0.0]),
            (3_000, [0.1, 0.0, 0.0]),
            (20_000, [0.9, 0.0, 0.0]),
        ];
        assert_eq!(cut_samples(&bass, 1.0, [0.5, 0.5, 0.5], [4_800, 0, 0]), vec![1_000, 20_000]);
        assert_eq!(cut_samples(&bass, 1.0, [0.5, 0.5, 0.5], [0, 0, 0]), vec![1_000, 2_000, 20_000]);
        let both = vec![(0_u64, [0.2, 0.2, 0.0]), (1_000, [0.8, 0.2, 0.0]), (2_000, [0.8, 0.9, 0.0])];
        let hits = cut_hits(&both, 1.0, [0.5, 0.5, 0.5], [4_800, 4_800, 4_800]);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits.get(1).map(|hit| hit.bands), Some([false, true, false]));
    }

    #[test]
    fn each_band_keeps_its_own_release() {
        let hops = vec![(0_u64, [0.2, 0.2, 0.2]), (1_000, [0.8, 0.8, 0.8]), (1_500, [0.1, 0.1, 0.1]), (2_000, [0.8, 0.8, 0.8])];
        let hits = cut_hits(&hops, 1.0, [0.5, 0.5, 0.5], [4_800, 0, 4_800]);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits.first().map(|hit| hit.bands), Some([true, true, true]));
        assert_eq!(hits.get(1).map(|hit| hit.bands), Some([false, true, false]), "mids may rise again while bass and treble are still holding");
    }

    #[test]
    fn release_is_a_gap_in_samples() {
        assert_eq!(release_samples(100.0, 48_000), 4_800);
        assert_eq!(release_samples(10.0, 48_000), 480);
        assert_eq!(release_samples(2_000.0, 48_000), 96_000);
        assert_eq!(release_samples(f32::NAN, 48_000), 4_800);
    }

    #[test]
    fn a_region_mark_uses_its_slider_and_a_user_mark_is_white() {
        assert_eq!(mark_regions([true, false, false]), [Some(Region::Bass), None, None]);
        assert_eq!(mark_regions([false, true, false]), [Some(Region::Mids), None, None]);
        assert_eq!(mark_regions([false, false, true]), [Some(Region::Treble), None, None]);
        assert_eq!(mark_regions([true, false, true]), [Some(Region::Bass), Some(Region::Treble), None]);
        assert_eq!(mark_regions([true, true, true]), [Some(Region::Bass), Some(Region::Mids), Some(Region::Treble)]);
        assert_eq!(mark_regions([false, false, false]), [None, None, None], "a mark the user adds has no region, so it is drawn white");
    }

    #[test]
    fn the_green_line_is_the_playback_drag() {
        assert!(grabs_playhead(100.0, 104.0, None, 10.0));
        assert!(!grabs_playhead(100.0, 120.0, None, 10.0));
        assert!(grabs_playhead(100.0, 104.0, Some(130.0), 10.0));
        assert!(!grabs_playhead(100.0, 108.0, Some(104.0), 10.0), "a closer cut mark keeps the drag");
        assert!(grabs_playhead(100.0, 100.0, Some(100.0), 10.0), "the green line wins when it sits on a mark");
    }

    #[test]
    fn a_hit_flashes_its_slider_and_then_fades() {
        assert!((FLASH_SECONDS - 0.015).abs() < 1e-9, "the grip flash lasts 15 ms");
        assert_eq!(flash_strength(10.0, 10.0), 1.0);
        let mid = flash_strength(10.0, 10.0 + FLASH_SECONDS * 0.5);
        assert!((mid - 0.5).abs() < 1e-3, "{mid}");
        assert_eq!(flash_strength(10.0, 10.0 + FLASH_SECONDS), 0.0);
        assert_eq!(flash_strength(f64::NEG_INFINITY, 10.0), 0.0);
        assert!(crossed_since(&[100, 500], 100, 500));
        assert!(!crossed_since(&[100, 500], 100, 100));
        assert!(crossed_since(&[100, 500], 0, 100));
        assert!(!crossed_since(&[100, 500], 500, 100));
    }

    #[test]
    fn a_mark_closer_than_a_frame_is_not_a_cut() {
        let frame = filmcraft_time::Tick::from_units(48_000 / 24, 48_000).0;
        let early = filmcraft_time::Tick::from_units(100, 48_000).0;
        let later = filmcraft_time::Tick::from_units(48_000, 48_000).0;
        assert!(early < frame);
        assert_eq!(spaced_ticks(&[100, 48_000], 48_000, frame), vec![later]);
    }

    #[test]
    fn a_quiet_tone_is_normalised_and_the_waveform_follows_it() {
        let mut samples = vec![0.0f32; 16_384];
        for (i, sample) in samples.iter_mut().enumerate() {
            *sample = 0.05 * (std::f32::consts::TAU * 1_000.0 * i as f32 / 48_000.0).sin();
        }
        let (gain, hops, wave) = analyse(&samples, 48_000);
        let raw = hops.iter().map(|(_, levels)| levels[1]).fold(0.0f32, f32::max);
        assert!(raw > 0.0 && raw < 0.85, "a quiet tone should sit below the top before gain, raw {raw}");
        assert!(scale(raw, gain) > 0.9, "normalised mid peak {} from raw {raw} gain {gain}", scale(raw, gain));
        assert!(!wave.is_empty());
        let mut spike = vec![0.0f32; 100];
        spike[10] = 1.0;
        spike[11] = -0.5;
        let peaks = waveform(&spike, 10);
        let column = peaks.get(1).copied().unwrap_or((0.0, 0.0));
        assert!((column.1 - 1.0).abs() < 1e-4 && (column.0 + 0.5).abs() < 1e-4, "{column:?}");
    }

    #[test]
    fn preview_levels_start_at_their_defaults() {
        let state = crate::state::UiState::default();
        assert_eq!(state.preview_threshold_bass, 50.0);
        assert_eq!(state.preview_threshold_mids, 50.0);
        assert_eq!(state.preview_threshold_treble, 50.0);
        assert_eq!(state.preview_release_bass, 100.0);
        assert_eq!(state.preview_release_mids, 100.0);
        assert_eq!(state.preview_release_treble, 100.0);
        assert_eq!(state.preview_click_volume, 100.0);
        assert_eq!(state.preview_music_volume, 100.0);
    }

    #[test]
    fn a_dragged_mark_stays_between_its_neighbours() {
        let cuts = [1_000_u64, 5_000, 9_000];
        assert_eq!(place_mark(&cuts, 1, 1_500, 500, 12_000, None), Some(1_500));
        assert_eq!(place_mark(&cuts, 1, 100, 500, 12_000, None), Some(1_500));
        assert_eq!(place_mark(&cuts, 1, 8_800, 500, 12_000, None), Some(8_500));
        assert_eq!(place_mark(&cuts, 3, 1_000, 500, 12_000, None), None);
    }

    #[test]
    fn a_mark_lands_on_a_sixteenth() {
        let step = samples_per_sixteenth(48_000, 120.0).expect("120 BPM has a 16th");
        assert!(step > 1_000, "{step}");
        assert_eq!(snap_sample(0, step, 200_000), 0);
        assert_eq!(snap_sample(step / 2, step, 200_000), 0, "a tie stays on the earlier 16th");
        assert_eq!(snap_sample(step / 2 + 1, step, 200_000), step);
        assert_eq!(nearest_on_grid(step + 10, step, step, step * 3), Some(step));
        assert_eq!(nearest_on_grid(step / 2, step, step, step * 2), Some(step), "a drag stays on a 16th inside its neighbours");
        let cuts = [step, step * 4];
        let placed = place_mark(&cuts, 0, step + step / 3, 100, step * 8, Some(step));
        assert_eq!(placed, Some(step));
        let added = mark_for_insert(&cuts, step * 2 + 20, 100, step * 8, Some(step));
        assert_eq!(added, Some(step * 2));
        let off = Hit { sample: step / 2 + 1, bands: [true, false, false] };
        let later = Hit { sample: step + 1, bands: [false, true, false] };
        let snapped = on_grid(vec![off, later], 48_000, Some(120.0), step * 8);
        assert_eq!(snapped.len(), 1, "two rises on one 16th become one mark");
        assert_eq!(snapped.first().map(|hit| hit.sample), Some(step));
        assert_eq!(snapped.first().map(|hit| hit.bands), Some([true, true, false]));
        assert_eq!(grid_stride(10.0), 1);
        assert_eq!(grid_stride(3.0), 4);
        assert_eq!(grid_stride(1.0), 16);
        assert_eq!(grid_stride(0.2) % 16, 0);
    }

    #[test]
    fn a_cut_tick_is_a_short_tone_then_silence() {
        let onset = click_sample(0, 48_000).abs();
        assert!(onset > 0.15, "{onset}");
        assert_eq!(click_sample(48_000, 48_000), 0.0);
        let mixed = mix_click(0.0, 10, &[0], 48_000, 1.0, 1.0);
        assert!(mixed.abs() > 0.05, "playback adds the tick just after a mark, got {mixed}");
        assert_eq!(mix_click(0.2, 10, &[5_000], 48_000, 1.0, 1.0), 0.2);
        assert_eq!(mix_click(0.5, 10, &[0], 48_000, 1.0, 0.0), 0.5, "click at zero leaves the song");
        assert_eq!(mix_click(0.5, 10, &[5_000], 48_000, 0.0, 1.0), 0.0, "music at zero is silent away from a mark");
        assert!(mix_click(0.4, 10, &[0], 48_000, 0.0, 1.0).abs() > 0.05, "the click remains when the song is muted");
    }

    #[test]
    fn option_scroll_zooms_around_the_pointer() {
        let whole = View { origin: 0.0, span: 1.0 };
        let zoomed = zoom_view(whole, 0.25, 100.0, 0.01);
        assert!(zoomed.span < 0.6, "scroll in shows less of the song, span {}", zoomed.span);
        let before = 0.25;
        let after = zoomed.origin + 0.25 * zoomed.span;
        assert!((before - after).abs() < 1e-3, "the sample under the pointer stays, {before} vs {after}");
        let back = zoom_view(zoomed, 0.25, -400.0, 0.01);
        assert!((back.span - 1.0).abs() < 1e-3, "scrolling out returns to the whole song, span {}", back.span);
        assert!(back.origin.abs() < 1e-3, "the whole song starts at the left, origin {}", back.origin);
        let tight = zoom_view(whole, 0.5, 10_000.0, 0.2);
        assert!((tight.span - 0.2).abs() < 1e-4, "zoom stops at the closest span, {}", tight.span);
        let under = tight.origin + 0.5 * tight.span;
        assert!((under - 0.5).abs() < 1e-3, "the middle sample stays under the pointer, {under}");
    }

    #[test]
    fn a_zoomed_range_keeps_a_spike() {
        let mut samples = vec![0.0f32; 1_000];
        samples[500] = 1.0;
        samples[501] = -0.8;
        let coarse = vec![(0.0, 0.1); 4];
        let view = View { origin: 0.4, span: 0.2 };
        let peaks = peaks_for_view(&samples, &coarse, view, 10);
        let spike = peaks.iter().any(|(lo, hi)| *hi > 0.9 && *lo < -0.7);
        assert!(spike, "the samples in view keep the spike, {peaks:?}");
    }

    #[test]
    fn a_double_click_adds_a_mark_away_from_its_neighbours() {
        let cuts = [1_000_u64, 5_000];
        assert_eq!(inserted_cut(&cuts, 8_000, 500, 12_000), Some(vec![1_000, 5_000, 8_000]));
        assert_eq!(inserted_cut(&cuts, 1_200, 500, 12_000), None, "a mark inside a frame of another is refused");
        assert_eq!(without_cut(&cuts, 0), Some(vec![5_000]));
        assert_eq!(without_cut(&cuts, 2), None);
    }

    #[test]
    fn pixel_peaks_keep_a_spike_in_its_column() {
        let mut peaks = vec![(0.0_f32, 0.0); 100];
        peaks[40] = (-0.2, 1.0);
        let zoomed = pixel_peaks(&peaks, 10);
        let column = zoomed.get(4).copied().unwrap_or((0.0, 0.0));
        assert!((column.1 - 1.0).abs() < 1e-4 && (column.0 + 0.2).abs() < 1e-4, "{column:?}");
    }

    #[test]
    fn a_thirty_second_is_half_a_sixteenth() {
        let fine = samples_per_thirty_second(48_000, 120.0).unwrap_or(0);
        let coarse = samples_per_sixteenth(48_000, 120.0).unwrap_or(0);
        assert!(fine > 1);
        assert_eq!(fine * 2, coarse);
    }

    #[test]
    fn clicking_the_middle_of_a_quarter_splits_it_into_eighths() {
        // One 32nd is 100 samples, so a quarter is 800 and its middle is an eighth.
        let step = 100_u64;
        let quarter = step * 8;
        assert_eq!(note_gesture(&[], quarter / 2, step, quarter, 1), Some(NoteEdit::Split(quarter / 2)));
        // The eighth that split made, clicked in its middle, becomes two sixteenths.
        let eighths = vec![quarter / 2];
        assert_eq!(note_gesture(&eighths, quarter / 2 + quarter / 4, step, quarter, 1), Some(NoteEdit::Split(quarter / 2 + quarter / 4)));
    }

    #[test]
    fn painting_aligns_the_notes_under_the_stroke() {
        let step = 100_u64;
        let cuts = vec![50, 250, 720];
        let aligned = align_region(&cuts, 150, 330, step, 1, 800).expect("the stroke changes the cuts");
        assert_eq!(aligned, vec![50, 100, 200, 300, 400, 720]);
        assert_eq!(align_region(&aligned, 150, 250, step, 1, 800), None, "painting the same notes again leaves them");
    }

    #[test]
    fn a_stroke_does_not_cut_the_song_ends_or_crowd_a_neighbour() {
        assert_eq!(align_region(&[], 10, 10, 100, 1, 200), Some(vec![100]), "the first note starts at the song, so only its end is a cut");
        assert_eq!(align_region(&[], 10, 10, 500, 1, 200), None, "a note longer than the song has no interior cut");
        assert_eq!(align_region(&[90], 150, 150, 100, 20, 500), Some(vec![90, 200]));
    }

    #[test]
    fn a_short_note_still_keeps_one_frame_between_cuts() {
        assert_eq!(align_region(&[], 0, 199, 10, 40, 200), Some(vec![40, 80, 120, 160]));
    }

    #[test]
    fn the_playhead_picks_the_clip_it_is_inside() {
        let picks = vec![choice(0, false, 0, 400), choice(1, false, 400, 800)];
        let durations = [Some(400_u64), Some(100)];
        assert_eq!(clip_under(&picks, 50, &durations, 10), Some((0, 50)));
        assert_eq!(clip_under(&picks, 450, &durations, 10), Some((1, 50)));
        assert_eq!(clip_under(&picks, 550, &durations, 10), None, "the empty tail after a short video is not a picture");
        let half = filmcraft_time::TICKS_PER_SECOND / 2;
        assert_eq!(media_time(48_000, 48_000, Tick(half)).0, half - 1, "a picture stays inside the source");
        let shown = pictured_slots(&picks, 450, 1);
        assert_eq!(shown, vec![false, true]);
    }

    #[test]
    fn clicking_the_border_between_two_notes_joins_them() {
        let step = 100_u64;
        let quarter = step * 8;
        let halves = vec![quarter / 2];
        // Just inside the shared cut, on either side, joins the two eighths back into the quarter.
        assert_eq!(note_gesture(&halves, quarter / 2 - 10, step, quarter, 1), Some(NoteEdit::Join(0)));
        assert_eq!(note_gesture(&halves, quarter / 2 + 10, step, quarter, 1), Some(NoteEdit::Join(0)));
        // The border between two quarters removes that cut, not the other one.
        let two = vec![quarter / 2, quarter];
        assert_eq!(note_gesture(&two, quarter - 10, step, quarter * 2, 1), Some(NoteEdit::Join(1)));
    }

    #[test]
    fn a_thirty_second_does_not_split_and_the_song_ends_do_not_join() {
        let step = 100_u64;
        assert_eq!(note_gesture(&[], step / 2, step, step, 1), None, "one 32nd has no finer grid point inside it");
        assert_eq!(note_gesture(&[], 10, step, 800, 1), None, "the start of the song is not a cut");
        assert_eq!(note_gesture(&[], 790, step, 800, 1), None, "the end of the song is not a cut");
        assert_eq!(note_gesture(&[], 400, step, 800, 500), None, "a half shorter than one frame is refused");
    }

    #[test]
    fn the_clip_row_follows_the_marks() {
        assert_eq!(span_bounds(&[], 800, 1), vec![0, 800]);
        assert_eq!(span_bounds(&[400], 800, 1), vec![0, 400, 800]);
        assert_eq!(span_bounds(&[200], 800, 1), vec![0, 200, 800]);
        assert_eq!(span_bounds(&[200, 500], 800, 1), vec![0, 200, 500, 800]);
        let mut picks = Vec::new();
        reconcile_choices(&mut picks, &span_bounds(&[200, 500], 800, 1), 2);
        assert_eq!(picks.len(), 3);
        assert_eq!(picks[2].source, 0, "the third clip returns to the first video");
        assert!(span_bounds(&[400], 0, 1).is_empty());
    }

    #[test]
    fn a_short_video_stops_before_the_next_mark() {
        assert_eq!(span_bounds(&[400], 800, 10), vec![0, 400, 800]);
        assert_eq!(placed_end(0, 400, 10, Some(80)), Some(80));
        assert_eq!(placed_end(400, 800, 10, None), Some(800));
        assert_eq!(placed_end(0, 100, 40, Some(5)), Some(40), "a source shorter than a frame still lasts one frame");
        assert_eq!(placed_end(100, 400, 40, None), Some(400));
        assert_eq!(span_bounds(&[30], 800, 40), vec![0, 800], "a mark closer than a frame does not split the song");
    }

    fn choice(source: usize, locked: bool, start: u64, end: u64) -> ClipChoice {
        ClipChoice { source, locked, start, end }
    }

    #[test]
    fn a_moved_mark_keeps_a_locked_video() {
        let mut picks = vec![choice(2, true, 0, 400), choice(0, false, 400, 800)];
        reconcile_choices(&mut picks, &[0, 250, 800], 3);
        assert_eq!(picks.len(), 2);
        assert_eq!(picks[0].source, 2);
        assert!(picks[0].locked);
        assert_eq!((picks[0].start, picks[0].end), (0, 250));
        assert_eq!(picks[1].source, 0);
        assert!(!picks[1].locked);
    }

    #[test]
    fn a_new_mark_keeps_the_clips_it_does_not_replace() {
        let mut picks = vec![choice(2, true, 0, 400), choice(1, true, 400, 800)];
        let map = reconcile_choices(&mut picks, &[0, 200, 400, 800], 4);
        assert_eq!(picks.len(), 3);
        assert_eq!(picks[0].source, 2);
        assert!(picks[0].locked);
        assert!(!picks[1].locked, "the new block is free to recycle");
        assert_eq!(picks[2].source, 1);
        assert!(picks[2].locked);
        assert_eq!(follow_slot(&map, Some(0)), Some(0));
        assert_eq!(follow_slot(&map, Some(1)), Some(2));
        assert_eq!(toggle_td(None, 0), Some(0));
        assert_eq!(toggle_td(Some(0), 0), None);
        assert_eq!(toggle_td(Some(0), 1), Some(1));
    }

    #[test]
    fn a_split_keeps_the_touchdesigner_chain_with_its_clip() {
        let mut draft = crate::panels::touchdesigner::blank_draft().unwrap_or_else(|| panic!("touchdesigner effect is registered"));
        draft.host = "10.0.0.8".to_string();
        let mut picks = vec![choice(2, true, 0, 400), choice(1, true, 400, 800)];
        let map = reconcile_choices(&mut picks, &[0, 200, 400, 800], 4);
        let mut board = ClipBoard { choices: picks, setups: vec![None, Some(draft)], open: Some(1), sources_key: 1, rng: 1 };
        keep_setups(&mut board, &map);
        assert_eq!(board.open, Some(2));
        assert!(board.setups.first().is_none_or(|setup| setup.is_none()));
        assert!(board.setups.get(1).is_none_or(|setup| setup.is_none()));
        assert_eq!(board.setups.get(2).and_then(|setup| setup.as_ref()).map(|kept| kept.host.as_str()), Some("10.0.0.8"));
    }

    #[test]
    fn recycle_skips_a_locked_clip_and_refresh_does_not_open_it() {
        let mut rng = 1_u64;
        let mut picks = vec![choice(0, true, 0, 100), choice(1, false, 100, 200)];
        recycle_unlocked(&mut picks, 4, &mut rng);
        assert_eq!(picks[0].source, 0, "a lock keeps its video");
        assert_ne!(picks[1].source, 1, "an open clip takes a different video");
        assert!(picks[1].source < 4);
        let mut locked = choice(2, true, 0, 10);
        assert!(!refresh_choice(&mut locked, 4, &mut rng));
        assert_eq!(locked.source, 2);
        let mut open = choice(0, false, 0, 10);
        assert!(refresh_choice(&mut open, 4, &mut rng));
        assert_ne!(open.source, 0);
        assert!(open.source < 4);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_mono(path: &str, rate: u32) -> Result<Arc<Vec<f32>>, String> {
    if rate == 0 {
        return Err("audio output is not ready".into());
    }
    let file = Path::new(path);
    let ext = file.extension().and_then(|ext| ext.to_str()).unwrap_or("").to_ascii_lowercase();
    if !filmcraft_media::AUDIO_EXTENSIONS.contains(&ext.as_str()) {
        return Err("the song needs to be an audio file".into());
    }
    let meta = std::fs::metadata(file).map_err(|err| format!("the song could not be read: {err}"))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err("the song is too long to preview".into());
    }
    let source = filmcraft_media::open_path(file, &[]).map_err(|err| err.to_string())?;
    if source.info().audio().is_none() {
        return Err("the song has no audio".into());
    }
    let channels = usize::try_from(source.info().audio().map(|audio| audio.channels).unwrap_or(1)).unwrap_or(1).max(1);
    let per_channel = MAX_DECODED_BYTES / 4 / channels;
    let time_cap = i64::from(rate).saturating_mul(i64::try_from(filmcraft_audio_dsp::remix::MAX_ANALYSIS_SECONDS).unwrap_or(600));
    let byte_cap = i64::try_from(per_channel).unwrap_or(0);
    let frames = source.info().duration.to_units_floor(i64::from(rate)).max(0).min(time_cap).min(byte_cap);
    let frames = usize::try_from(frames).unwrap_or(0);
    if frames == 0 {
        return Err("the song is empty".into());
    }
    let buf = source.audio(0, frames, rate).map_err(|err| err.to_string())?;
    let len = buf.channels.iter().map(|channel| channel.len()).max().unwrap_or(0);
    if len == 0 {
        return Err("the song is empty".into());
    }
    let width = buf.channels.len().max(1) as f32;
    let mut mono = Vec::with_capacity(len);
    for index in 0..len {
        let mut sum = 0.0f32;
        for channel in &buf.channels {
            sum += channel.get(index).copied().filter(|sample| sample.is_finite()).unwrap_or(0.0);
        }
        mono.push(sum / width);
    }
    Ok(Arc::new(mono))
}

#[cfg(target_arch = "wasm32")]
fn load_mono(_path: &str, _rate: u32) -> Result<Arc<Vec<f32>>, String> {
    Err("Preview plays in the desktop app.".into())
}
