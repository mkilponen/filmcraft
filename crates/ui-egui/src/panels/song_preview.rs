//! Preview track on the Video generator form. Play and pause read the song in the chosen folder
//! and play it on the audio output. A waveform of the whole song sits above the controls. While
//! it plays, a frequency analyser draws bass, mids, and treble. Each column is the average of
//! the bars in that region, and those are the same three regions the threshold sliders use.
//!
//! The analyser gain is the song's own peak, so the loudest of those three columns fills the
//! meter. Each column has a vertical threshold beside it, like a band on a multiband compressor.
//! Where bass, mids, or treble rise through that line, the waveform marks a cut. Release is how
//! many milliseconds that band waits before another rise on the same band counts. It runs from
//! 10 to 2000 and starts at 100. A mark can be dragged. Double-click removes a mark, and
//! double-click on an empty part of the waveform adds one. A mark from bass, mids, or treble is
//! drawn in that slider's color, and a mark added by double-click is white. Dragging a mark
//! keeps its color. Those marks are the cuts the form makes. Submitting does not shuffle them. The waveform sits on a dark ground, with the tempo
//! grid behind it, and a mark can sit only on a 16th note of that tempo. Playback plays a short
//! tick as it crosses a mark, and the band that caused the hit flashes that threshold's grip.
//! The green playback line can be dragged to move through the song. Click and
//! Music are separate volumes for that tick and the song.
//! The waveform is tall enough to read. Holding Option and scrolling zooms it toward the pointer.
//!
//! The whole file is read once, capped so a long song cannot allocate without bound
//! (`open_path` reads the file, then the decoded buffer is capped). The device callback only
//! copies samples. Closing the form, or choosing another song, stops the preview.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use egui::{Color32, Rect, Sense, pos2, vec2};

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
    /// Threshold percents and the release, in milliseconds, that produced `cuts`. `-1` until the
    /// first build. A drag keeps this, so the mark stays where it was put until a slider moves.
    cut_from: [i32; 5],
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
            cut_from: [-1, -1, -1, -1, -1],
            band_hits: [Vec::new(), Vec::new(), Vec::new()],
            seen: 0,
            flashed: [f64::NEG_INFINITY; 3],
            drag: None,
            scrub: false,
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

/// Draw the preview under the song name. `path` is the song file, empty when the folder has none.
pub fn row(app: &mut FilmcraftApp, ui: &mut egui::Ui, path: &str, elems: &mut Vec<(String, egui::Rect, String)>) -> RowEvent {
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
    let wave_h = (ui.ctx().viewport_rect().height() * 0.28).clamp(180.0, 360.0);
    let (wave, wave_resp) = ui.allocate_exact_size(vec2(width, wave_h), Sense::click_and_drag());
    elems.push(("timelineVideoGenerator.previewWaveform".into(), wave, "Waveform".into()));
    let frame = app.session.sequence_rate().frame_duration().0;
    let bpm = app.session.active_sequence().and_then(|sequence| sequence.settings.tempo_bpm);
    let thresholds = [app.ui.preview_threshold_bass, app.ui.preview_threshold_mids, app.ui.preview_threshold_treble];
    refresh_cuts(&mut preview, thresholds, app.ui.preview_release_ms, frame, bpm);
    let now = ui.input(|i| i.time);
    if preview.playing {
        note_flashes(&mut preview, now);
    } else {
        preview.seen = preview.cursor.load(Ordering::Relaxed);
    }
    let seek_playhead = waveform_pointer(&mut preview, &wave_resp, wave, frame, bpm);
    if preview.drag.is_none() && !preview.scrub {
        waveform_zoom(ui, &wave_resp, wave, &mut preview);
    }
    paint_waveform(ui, wave, &preview, &app.tokens, bpm);
    let hover_x = wave_resp.hover_pos().or(wave_resp.interact_pointer_pos()).map(|p| p.x).unwrap_or(f32::MAX);
    let cut_at = nearest_cut(&preview, wave, hover_x, 10.0).and_then(|index| preview.cuts.get(index).copied());
    let cut_x = cut_at.map(|sample| mark_x(wave, sample, preview.samples.len().max(1) as f32, preview.view()));
    let on_head = playhead_x(&preview, wave).is_some_and(|x| grabs_playhead(x, hover_x, cut_x, 10.0));
    if on_head || preview.scrub || preview.drag.is_some() || cut_at.is_some() {
        let _ = wave_resp.clone().on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal);
    }
    if seek_playhead && let Some(pointer) = wave_resp.interact_pointer_pos() {
        seek(&mut preview, wave, pointer.x);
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
pub fn region_cut_ticks(ctx: &egui::Context, path: &str, thresholds: [f32; 3], release_ms: f32, frame: i64, bpm: Option<f64>) -> Option<Vec<i64>> {
    let preview = ctx.data(|m| m.get_temp::<Preview>(preview_id()))?;
    if preview.path != path || !preview.analysed || preview.samples.is_empty() || preview.rate == 0 {
        return None;
    }
    let lines = unit_thresholds(thresholds);
    let cuts = if preview.cut_from == cut_key(thresholds, release_ms, bpm) {
        preview.cuts.clone()
    } else {
        let hits = cut_hits(&preview.hops, preview.gain, lines, release_samples(release_ms, preview.rate));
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
    preview.cut_from = [-1, -1, -1, -1, -1];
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
fn cut_samples(hops: &[(u64, [f32; 3])], gain: f32, thresholds: [f32; 3], release: u64) -> Vec<u64> {
    cut_hits(hops, gain, thresholds, release).into_iter().map(|hit| hit.sample).collect()
}

#[derive(Clone, Copy)]
struct Hit {
    sample: u64,
    bands: [bool; 3],
}

/// One hit per hop where a region rises through its threshold, and which bands rose.
/// The first hop only arms the line, so a song that is already loud does not cut at the first
/// sample. `release` is the least number of samples before that same band may register another rise.
fn cut_hits(hops: &[(u64, [f32; 3])], gain: f32, thresholds: [f32; 3], release: u64) -> Vec<Hit> {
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
            let ready = previous.is_none_or(|at| sample.saturating_sub(at) >= release);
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

fn cut_key(thresholds: [f32; 3], release_ms: f32, bpm: Option<f64>) -> [i32; 5] {
    let [bass, mids, treble] = percent(thresholds);
    let release = if release_ms.is_finite() { release_ms.round().clamp(10.0, 2000.0) as i32 } else { 100 };
    let tempo = bpm.filter(|value| value.is_finite()).map(|value| (value * 100.0).round().clamp(0.0, 99_900.0) as i32).unwrap_or(-1);
    [bass, mids, treble, release, tempo]
}

fn refresh_cuts(preview: &mut Preview, thresholds: [f32; 3], release_ms: f32, frame: i64, bpm: Option<f64>) {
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
    let hits = cut_hits(&preview.hops, preview.gain, unit_thresholds(thresholds), release_samples(release_ms, preview.rate));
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
fn waveform_pointer(preview: &mut Preview, resp: &egui::Response, area: Rect, frame: i64, bpm: Option<f64>) -> bool {
    let pointer = resp.interact_pointer_pos();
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
    let ticks = filmcraft_time::ticks_per_sixteenth(bpm)?;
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
            ui.label(tl!("Release"));
            let release = ui.add(egui::Slider::new(&mut app.ui.preview_release_ms, 10.0..=2000.0).step_by(1.0).suffix(tl!("ms")));
            elems.push(("timelineVideoGenerator.previewRelease".into(), release.rect, format!("{:.0}", app.ui.preview_release_ms)));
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
    color: Color32,
    level: f32,
    value: &'a mut f32,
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
                color: region_color(Region::Bass, &app.tokens),
                level: levels[0],
                value: &mut app.ui.preview_threshold_bass,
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
                color: region_color(Region::Mids, &app.tokens),
                level: levels[1],
                value: &mut app.ui.preview_threshold_mids,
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
                color: region_color(Region::Treble, &app.tokens),
                level: levels[2],
                value: &mut app.ui.preview_threshold_treble,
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
        ui.set_width(84.0);
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new(fader.label).color(fader.color));
            ui.horizontal(|ui| {
                let (meter, _) = ui.allocate_exact_size(vec2(26.0, height), Sense::hover());
                ui.painter().rect_filled(meter, 2.0, ui.visuals().extreme_bg_color);
                let level = fader.level.clamp(0.0, 1.0);
                let filled = meter.height() * level;
                let bar = Rect::from_min_max(pos2(meter.min.x + 2.0, meter.max.y - 2.0 - filled), pos2(meter.max.x - 2.0, meter.max.y - 2.0));
                if filled > 0.5 {
                    ui.painter().rect_filled(bar, 1.0, fader.color);
                }
                ui.spacing_mut().slider_width = height;
                let response = ui.add(egui::Slider::new(fader.value, 0.0..=100.0).vertical().show_value(false).step_by(1.0));
                flash_grip(ui, response.rect, *fader.value, flash, fader.color);
                let line = fader.value.clamp(0.0, 100.0) / 100.0;
                let y = meter.max.y - 2.0 - (meter.height() - 4.0) * line;
                ui.painter().hline(meter.x_range(), y, egui::Stroke::new(1.0, ui.visuals().text_color()));
                elems.push((fader.id.into(), response.rect, format!("{:.0}", *fader.value)));
            });
            ui.label(format!("{:.0}", *fader.value));
        });
    });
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
        assert_eq!(cut_samples(&hops, 1.0, [0.5, 0.5, 0.5], 0), vec![100, 400]);
        let already = vec![(0_u64, [0.9, 0.0, 0.0]), (100, [0.9, 0.0, 0.0])];
        assert!(cut_samples(&already, 1.0, [0.5, 0.5, 0.5], 0).is_empty(), "a song that starts above the line does not cut there");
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
        assert_eq!(cut_samples(&bass, 1.0, [0.5, 0.5, 0.5], 4_800), vec![1_000, 20_000]);
        assert_eq!(cut_samples(&bass, 1.0, [0.5, 0.5, 0.5], 0), vec![1_000, 2_000, 20_000]);
        let both = vec![(0_u64, [0.2, 0.2, 0.0]), (1_000, [0.8, 0.2, 0.0]), (2_000, [0.8, 0.9, 0.0])];
        let hits = cut_hits(&both, 1.0, [0.5, 0.5, 0.5], 4_800);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits.get(1).map(|hit| hit.bands), Some([false, true, false]));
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
        assert_eq!(state.preview_release_ms, 100.0);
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
