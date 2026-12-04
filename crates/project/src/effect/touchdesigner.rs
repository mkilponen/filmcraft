//! TouchDesigner bridge effect: a clip cooks an ordered chain of modules.
//!
//! The pixel work is not done here. [`crate::effect::effect_defs`] only publishes the controls.
//! `filmcraft-render` sends the picture to `docs/touchdesigner/filmcraft_bridge.py`, one module at
//! a time. A chain is the text parameter [`CHAIN`]: `[{"id":1,"module":0}]`. `id` stays put when
//! the chain is reordered, and that module's controls are stored as `td.l{id}.{param}` so each
//! one can be keyed on its own later. An empty chain is the older single Process choice.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{EffectDef, EffectInstance, EffectKind, ParamDef, ParamKind, ch, f};
use crate::keyframe::ParamValue;

/// Default address of `docs/touchdesigner/filmcraft_bridge.py`.
pub const DEFAULT_HOST: &str = "127.0.0.1";
/// Default TCP port. The bridge script listens here unless it is given another port.
pub const DEFAULT_PORT: u16 = 47321;

/// Process menu and clip-command ids, in wire order.
///
/// These cook one clip frame. Each one has its own controls. [`module_family`] sorts them into
/// picture, channel, placement, kernel and shading kinds.
/// The chosen module's controls are in the Properties panel and in Effect Controls.
/// Operators that need another frame or a device (Cache, Feedback, Time Machine, Optical Flow,
/// movie and camera inputs, NDI, Syphon, Kinect, Render), and generators that ignore the clip
/// are not in this list. Null is omitted because it does not change the picture.
macro_rules! processes {
    ($(($name:literal, $command:literal)),+ $(,)?) => {
        pub const PROCESSES: &[&str] = &[$($name),+];
        pub const COMMANDS: &[&str] = &[$($command),+];
    };
}

processes! {
    ("Distortion", "clip.touchDesigner.distortion"),
    ("RGB Split", "clip.touchDesigner.rgbSplit"),
    ("Blur", "clip.touchDesigner.blur"),
    ("Luma Blur", "clip.touchDesigner.lumaBlur"),
    ("Bloom", "clip.touchDesigner.bloom"),
    ("Level", "clip.touchDesigner.level"),
    ("Luma Level", "clip.touchDesigner.lumaLevel"),
    ("HSV Adjust", "clip.touchDesigner.hsvAdjust"),
    ("Monochrome", "clip.touchDesigner.monochrome"),
    ("Threshold", "clip.touchDesigner.threshold"),
    ("Limit", "clip.touchDesigner.limit"),
    ("Edge", "clip.touchDesigner.edge"),
    ("Emboss", "clip.touchDesigner.emboss"),
    ("Slope", "clip.touchDesigner.slope"),
    ("Convolve", "clip.touchDesigner.convolve"),
    ("Displace", "clip.touchDesigner.displace"),
    ("Lens Distort", "clip.touchDesigner.lensDistort"),
    ("Transform", "clip.touchDesigner.transform"),
    ("Flip", "clip.touchDesigner.flip"),
    ("Mirror", "clip.touchDesigner.mirror"),
    ("Tile", "clip.touchDesigner.tile"),
    ("Crop", "clip.touchDesigner.crop"),
    ("Channel Mix", "clip.touchDesigner.channelMix"),
    ("Reorder", "clip.touchDesigner.reorder"),
    ("Chroma Key", "clip.touchDesigner.chromaKey"),
    ("RGB Key", "clip.touchDesigner.rgbKey"),
    ("HSV to RGB", "clip.touchDesigner.hsvToRgb"),
    ("RGB to HSV", "clip.touchDesigner.rgbToHsv"),
    ("Normal Map", "clip.touchDesigner.normalMap"),
    ("Tone Map", "clip.touchDesigner.toneMap"),
    ("Noise", "clip.touchDesigner.noise"),
    ("Math", "clip.touchDesigner.math"),
    ("Matte", "clip.touchDesigner.matte"),
    ("Lookup", "clip.touchDesigner.lookup"),
    ("Anti Alias", "clip.touchDesigner.antiAlias"),
    ("Remap", "clip.touchDesigner.remap"),
    ("Fit", "clip.touchDesigner.fit"),
    ("Resolution", "clip.touchDesigner.resolution"),
    ("Composite", "clip.touchDesigner.composite"),
}

/// `true` for the process menu, the Bridge settings, and the controls of `process`.
pub fn module_param_visible(process: u32, group: Option<&str>) -> bool {
    match group {
        None | Some("Bridge") => true,
        Some("Internal") => false,
        Some(name) => PROCESSES.get(process as usize).copied() == Some(name),
    }
}

/// Text parameter that stores the chain. Empty means the single Process choice is used.
pub const CHAIN: &str = "td.chain";
/// Text parameter that stores the cables. Empty means the modules are wired left to right.
pub const CABLES: &str = "td.cables";
/// Text parameter that stores video inputs. A video is a node: its picture can feed any module.
pub const SOURCES: &str = "td.sources";
/// Text parameter that stores where Clip and Out sit on the grid.
pub const GRID: &str = "td.grid";
/// Text parameter that stores LFOs and envelopes assigned to module parameters.
pub const MODS: &str = "td.mods";
/// Columns on the module grid, including the empty margin a module can be dragged into.
pub const MAX_COLS: u16 = 12;
/// Rows on the module grid. A row is only a place to sit. It does not decide what a module does.
pub const MAX_ROWS: u16 = 8;
/// The clip frame's output. It is not a module id.
pub const CLIP_PORT: u32 = 0;
/// The effect picture's input. It is not a module id.
pub const OUT_PORT: u32 = u32::MAX;
/// How many modules one clip may stack. Keeps a project file from allocating without limit.
pub const MAX_LINKS: usize = 32;
/// How many named setups the preferences file keeps. A longer list would grow without a bound.
pub const MAX_SETUPS: usize = 32;
/// How many LFOs and envelopes one clip may assign. Keeps a project file from allocating without limit.
pub const MAX_MODS: usize = 16;
/// Longest attack, decay or release, in milliseconds.
pub const MAX_STAGE_MS: f64 = 60_000.0;
/// Note lengths the LFO rate and the envelope length can use. A bar is four beats, the same bar the
/// timeline ruler counts.
pub const NOTES: &[&str] = &["1/16", "1/8", "1/4", "1/2", "1 bar", "2 bars", "4 bars"];
/// Beats (quarter notes) in each [`NOTES`] entry.
const NOTE_BEATS: [f64; 7] = [0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0];
/// LFO shapes. `0` is a sine, `1` a triangle, `2` a square.
pub const WAVES: &[&str] = &["Sine", "Triangle", "Square"];
/// A quarter note: one LFO cycle per beat.
pub const LFO_NOTE: u32 = 2;
/// One bar: the envelope the dialog starts with.
pub const ENVELOPE_NOTE: u32 = 4;

/// One module in a chain. `id` does not change when the chain is reordered, so keyframes on
/// `td.l{id}.{param}` keep pointing at the same module.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TdLink {
    pub id: u32,
    pub module: u32,
    /// Column on the editor grid. Ignored by the cook. `0` until [`TdLink::placed`] is set.
    #[serde(default)]
    pub col: u16,
    /// Row on the editor grid. A row has no role of its own.
    #[serde(default)]
    pub row: u16,
    /// `false` for a chain saved before modules had a place. The editor then seats them in a row.
    #[serde(default)]
    pub placed: bool,
}

impl TdLink {
    /// A module with no grid cell yet.
    pub fn new(id: u32, module: u32) -> Self {
        Self { id, module, col: 0, row: 0, placed: false }
    }
}

/// Parameter key for one control of one link: `td.l{link}.{base}`.
pub fn link_key(link: u32, base: &str) -> String {
    format!("td.l{link}.{base}")
}

/// A key written by [`link_key`], not a module id such as `td.lumaBlur.size`.
pub fn is_link_key(key: &str) -> bool {
    let Some(rest) = key.strip_prefix("td.l") else { return false };
    let Some((id, name)) = rest.split_once('.') else { return false };
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && !name.is_empty()
}

/// The chain stored on an effect, in cook order. A missing, empty or unreadable value is no chain.
pub fn chain_of(e: &EffectInstance) -> Vec<TdLink> {
    let Some(p) = e.param(CHAIN) else { return Vec::new() };
    let ParamValue::Text(s) = &p.value else { return Vec::new() };
    parse_chain(s)
}

/// JSON for [`CHAIN`].
pub fn chain_json(links: &[TdLink]) -> String {
    serde_json::to_string(links).unwrap_or_else(|_| "[]".to_string())
}

/// One saved chain: the modules and their controls, the cables, and the video inputs. The name is
/// what the dialog lists. The clip the chain was edited on is not part of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TdSetup {
    pub name: String,
    pub links: Vec<TdSetupLink>,
    #[serde(default)]
    pub cables: Vec<TdCable>,
    #[serde(default)]
    pub sources: Vec<TdSource>,
    /// Where Clip and Out sit. Missing on a setup saved before the grid was free.
    #[serde(default)]
    pub grid: TdGrid,
    #[serde(default = "default_host_string")]
    pub host: String,
    #[serde(default = "default_port_f64")]
    pub port: f64,
    /// LFOs and envelopes assigned to module parameters. Missing on a setup saved before modulators.
    #[serde(default)]
    pub mods: Vec<TdMod>,
}

/// One module stored in a [`TdSetup`], with that module's own control values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TdSetupLink {
    pub id: u32,
    pub module: u32,
    #[serde(default)]
    pub values: BTreeMap<String, ParamValue>,
    #[serde(default)]
    pub col: u16,
    #[serde(default)]
    pub row: u16,
    #[serde(default)]
    pub placed: bool,
}

fn default_host_string() -> String {
    DEFAULT_HOST.to_string()
}

fn default_port_f64() -> f64 {
    f64::from(DEFAULT_PORT)
}

/// A project video feeding one module's second connector. `item` is a project item id, or `0` when
/// the input is shown and no video has been chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TdSource {
    pub id: u32,
    pub item: u64,
    #[serde(default)]
    pub col: u16,
    #[serde(default)]
    pub row: u16,
    #[serde(default)]
    pub placed: bool,
}

/// Where Clip and Out sit. `placed` is false until the editor has given them cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TdGrid {
    #[serde(default)]
    pub clip_col: u16,
    #[serde(default)]
    pub clip_row: u16,
    #[serde(default)]
    pub out_col: u16,
    #[serde(default)]
    pub out_row: u16,
    #[serde(default)]
    pub placed: bool,
}

/// JSON for [`GRID`].
pub fn grid_json(grid: &TdGrid) -> String {
    serde_json::to_string(grid).unwrap_or_else(|_| "{}".to_string())
}

/// Clip and Out cells stored on an effect. A missing value is an unplaced grid.
pub fn grid_of(e: &EffectInstance) -> TdGrid {
    let Some(p) = e.param(GRID) else { return TdGrid::default() };
    let ParamValue::Text(s) = &p.value else { return TdGrid::default() };
    let mut grid = serde_json::from_str::<TdGrid>(s).unwrap_or_default();
    grid.clip_col = grid.clip_col.min(MAX_COLS.saturating_sub(1));
    grid.clip_row = grid.clip_row.min(MAX_ROWS.saturating_sub(1));
    grid.out_col = grid.out_col.min(MAX_COLS.saturating_sub(1));
    grid.out_row = grid.out_row.min(MAX_ROWS.saturating_sub(1));
    grid
}

/// One LFO or envelope. It drives one float parameter of one module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TdModKind {
    Lfo,
    Envelope,
}

/// An assignment from an LFO or an envelope onto a module parameter.
///
/// The rate and the envelope length are a note in [`NOTES`]. At the sequence tempo that note is a
/// span of time, and the envelope's attack, decay and release are milliseconds inside that span.
/// A missing tempo leaves the parameter where the slider set it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TdMod {
    pub id: u32,
    pub kind: TdModKind,
    /// Module link this drives.
    pub link: u32,
    /// Parameter id on that module, such as `td.blur.size`.
    pub param: String,
    /// How far the modulator moves the parameter, `0..=100`.
    #[serde(default = "full_depth")]
    pub depth: f64,
    /// Index into [`NOTES`].
    #[serde(default = "default_note")]
    pub note: u32,
    /// Index into [`WAVES`]. Used by an LFO.
    #[serde(default)]
    pub wave: u32,
    #[serde(default = "default_attack")]
    pub attack_ms: f64,
    #[serde(default = "default_decay")]
    pub decay_ms: f64,
    /// Sustain level, `0..=100`.
    #[serde(default = "default_sustain")]
    pub sustain: f64,
    #[serde(default = "default_release")]
    pub release_ms: f64,
}

fn full_depth() -> f64 {
    100.0
}

fn default_note() -> u32 {
    LFO_NOTE
}

fn default_attack() -> f64 {
    10.0
}

fn default_decay() -> f64 {
    80.0
}

fn default_sustain() -> f64 {
    70.0
}

fn default_release() -> f64 {
    120.0
}

impl TdMod {
    /// An LFO on `param` of `link`, one cycle per quarter note, full depth.
    pub fn lfo(id: u32, link: u32, param: impl Into<String>) -> Self {
        Self {
            id,
            kind: TdModKind::Lfo,
            link,
            param: param.into(),
            depth: full_depth(),
            note: LFO_NOTE,
            wave: 0,
            attack_ms: default_attack(),
            decay_ms: default_decay(),
            sustain: default_sustain(),
            release_ms: default_release(),
        }
    }

    /// An envelope on `param` of `link`, one bar long.
    pub fn envelope(id: u32, link: u32, param: impl Into<String>) -> Self {
        Self { kind: TdModKind::Envelope, note: ENVELOPE_NOTE, ..Self::lfo(id, link, param) }
    }
}

/// Milliseconds in note `note` at `bpm`. `None` when the note or the tempo cannot be used.
pub fn note_ms(note: u32, bpm: f64) -> Option<f64> {
    let beats = NOTE_BEATS.get(note as usize).copied()?;
    let bpm = filmcraft_time::checked_tempo(bpm).ok()?;
    let ms = beats * 60_000.0 / bpm;
    if ms.is_finite() && ms > 0.0 { Some(ms) } else { None }
}

/// Ticks in note `note` at `bpm`. `None` when the note or the tempo cannot be used.
fn note_ticks(note: u32, bpm: f64) -> Option<i64> {
    let beats = NOTE_BEATS.get(note as usize).copied()?;
    let per = filmcraft_time::ticks_per_beat(bpm)?;
    let ticks = (per as f64) * beats;
    let rounded = ticks.round();
    if rounded < 1.0 || rounded > i64::MAX as f64 { None } else { Some(rounded as i64) }
}

/// LFO output in `-1..=1`, or envelope output in `0..=1`. `None` when there is no usable tempo,
/// so the parameter stays on its slider.
pub fn mod_signal(m: &TdMod, tick: filmcraft_time::Tick, bpm: Option<f64>) -> Option<f64> {
    let bpm = bpm.filter(|bpm| filmcraft_time::checked_tempo(*bpm).is_ok())?;
    let cycle = note_ticks(m.note, bpm)?;
    if cycle <= 0 {
        return None;
    }
    let pos = tick.0.rem_euclid(cycle);
    let phase = pos as f64 / cycle as f64;
    match m.kind {
        TdModKind::Lfo => Some(lfo_wave(m.wave, phase)),
        TdModKind::Envelope => {
            let length = note_ms(m.note, bpm)?;
            Some(envelope_level(m.attack_ms, m.decay_ms, m.sustain / 100.0, m.release_ms, length, phase * length))
        }
    }
}

fn lfo_wave(wave: u32, phase: f64) -> f64 {
    let p = phase.rem_euclid(1.0);
    match wave {
        1 => {
            if p < 0.5 {
                -1.0 + 4.0 * p
            } else {
                3.0 - 4.0 * p
            }
        }
        2 => {
            if p < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        _ => (p * std::f64::consts::TAU).sin(),
    }
}

/// Envelope level `0..=1` at `pos_ms` inside a cycle of `length_ms`.
///
/// Attack rises from 0 to 1, decay falls from 1 to `sustain`, and release falls from `sustain`
/// to 0 at the end of the note. When the three stages are longer than the note they are scaled
/// so they still fit, and the sustain hold disappears.
fn envelope_level(attack_ms: f64, decay_ms: f64, sustain: f64, release_ms: f64, length_ms: f64, pos_ms: f64) -> f64 {
    if !length_ms.is_finite() || length_ms <= 0.0 {
        return 0.0;
    }
    let mut attack = attack_ms.max(0.0);
    let mut decay = decay_ms.max(0.0);
    let mut release = release_ms.max(0.0);
    if !attack.is_finite() {
        attack = 0.0;
    }
    if !decay.is_finite() {
        decay = 0.0;
    }
    if !release.is_finite() {
        release = 0.0;
    }
    let sum = attack + decay + release;
    if sum > length_ms && sum > 0.0 {
        let scale = length_ms / sum;
        attack *= scale;
        decay *= scale;
        release *= scale;
    }
    let sustain = if sustain.is_finite() { sustain.clamp(0.0, 1.0) } else { 0.0 };
    let pos = if pos_ms.is_finite() { pos_ms.clamp(0.0, length_ms) } else { 0.0 };
    if pos < attack {
        if attack <= f64::EPSILON { 1.0 } else { pos / attack }
    } else if pos < attack + decay {
        let t = if decay <= f64::EPSILON { 1.0 } else { (pos - attack) / decay };
        1.0 + (sustain - 1.0) * t
    } else if pos < length_ms - release {
        sustain
    } else {
        let into = pos - (length_ms - release);
        let t = if release <= f64::EPSILON { 1.0 } else { (into / release).clamp(0.0, 1.0) };
        sustain * (1.0 - t)
    }
}

/// Where and when a modulator is applied.
pub struct ModAt<'a> {
    pub link: u32,
    pub param: &'a str,
    pub tick: filmcraft_time::Tick,
    pub bpm: Option<f64>,
}

/// `base` after every modulator aimed at `at.param` of `at.link`. An LFO swings around the slider.
/// An envelope treats the slider as the top and the parameter minimum as the bottom.
pub fn modulate(base: f64, min: f64, max: f64, mods: &[TdMod], at: ModAt<'_>) -> f64 {
    if !base.is_finite() {
        return if min.is_finite() { min } else { 0.0 };
    }
    let mut value = base;
    for m in mods.iter().filter(|m| m.link == at.link && m.param == at.param).take(MAX_MODS) {
        let Some(signal) = mod_signal(m, at.tick, at.bpm) else { continue };
        let depth = if m.depth.is_finite() { m.depth.clamp(0.0, 100.0) / 100.0 } else { 0.0 };
        value = match m.kind {
            TdModKind::Lfo => {
                let span = if min <= max && min.is_finite() && max.is_finite() { max - min } else { 0.0 };
                value + span * depth * 0.5 * signal.clamp(-1.0, 1.0)
            }
            TdModKind::Envelope => {
                let floor = if min.is_finite() { min } else { value };
                value - (value - floor) * depth * (1.0 - signal.clamp(0.0, 1.0))
            }
        };
    }
    if min <= max && min.is_finite() && max.is_finite() { value.clamp(min, max) } else { value }
}

/// Modulators stored on an effect. A missing or unreadable value is none.
pub fn mods_of(e: &EffectInstance) -> Vec<TdMod> {
    let Some(p) = e.param(MODS) else { return Vec::new() };
    let ParamValue::Text(s) = &p.value else { return Vec::new() };
    parse_mods(s)
}

/// JSON for [`MODS`].
pub fn mods_json(mods: &[TdMod]) -> String {
    serde_json::to_string(mods).unwrap_or_else(|_| "[]".to_string())
}

/// Read a command's `mods` list. A bad entry is an error, so a request cannot store a modulator
/// that does not point at a float parameter on the chain.
pub fn mods_from_value(v: &serde_json::Value, links: &[TdLink]) -> Result<Vec<TdMod>, &'static str> {
    let Some(arr) = v.as_array() else { return Err("modulators must be a list") };
    if arr.len() > MAX_MODS {
        return Err("too many modulators");
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in arr {
        let Some(obj) = item.as_object() else { return Err("each modulator must be an object") };
        let id = obj.get("id").and_then(serde_json::Value::as_u64).and_then(|n| u32::try_from(n).ok()).ok_or("each modulator needs an id")?;
        if id == 0 || id == OUT_PORT || !seen.insert(id) {
            return Err("modulator ids must be unique and non-zero");
        }
        let kind = match obj.get("kind").and_then(serde_json::Value::as_str) {
            Some("lfo") => TdModKind::Lfo,
            Some("envelope") => TdModKind::Envelope,
            _ => return Err("a modulator is an lfo or an envelope"),
        };
        let link = obj.get("link").and_then(serde_json::Value::as_u64).and_then(|n| u32::try_from(n).ok()).ok_or("a modulator needs a module")?;
        let Some(module) = links.iter().find(|l| l.id == link).map(|l| l.module) else {
            return Err("that module is not in the chain");
        };
        let param = obj.get("param").and_then(serde_json::Value::as_str).ok_or("a modulator needs a parameter")?;
        if param.len() > 64 || param.chars().any(|c| c.is_control()) || !is_float_param(module, param) {
            return Err("that parameter cannot be modulated");
        }
        let note_default = if kind == TdModKind::Envelope { ENVELOPE_NOTE } else { LFO_NOTE };
        out.push(TdMod {
            id,
            kind,
            link,
            param: param.to_string(),
            depth: ranged(obj, "depth", full_depth(), 0.0, 100.0, "depth must be from 0 to 100")?,
            note: ranged_u32(obj, "note", note_default, NOTES.len(), "that note length is not in the list")?,
            wave: ranged_u32(obj, "wave", 0, WAVES.len(), "that wave is not in the list")?,
            attack_ms: ranged(obj, "attackMs", default_attack(), 0.0, MAX_STAGE_MS, "attack must be from 0 to 60000 milliseconds")?,
            decay_ms: ranged(obj, "decayMs", default_decay(), 0.0, MAX_STAGE_MS, "decay must be from 0 to 60000 milliseconds")?,
            sustain: ranged(obj, "sustain", default_sustain(), 0.0, 100.0, "sustain must be from 0 to 100")?,
            release_ms: ranged(obj, "releaseMs", default_release(), 0.0, MAX_STAGE_MS, "release must be from 0 to 60000 milliseconds")?,
        });
    }
    Ok(out)
}

fn ranged(obj: &serde_json::Map<String, serde_json::Value>, key: &str, default: f64, min: f64, max: f64, err: &'static str) -> Result<f64, &'static str> {
    let Some(v) = obj.get(key) else { return Ok(default) };
    let Some(n) = v.as_f64() else { return Err(err) };
    if n.is_finite() && (min..=max).contains(&n) { Ok(n) } else { Err(err) }
}

fn ranged_u32(obj: &serde_json::Map<String, serde_json::Value>, key: &str, default: u32, len: usize, err: &'static str) -> Result<u32, &'static str> {
    let Some(v) = obj.get(key) else { return Ok(default) };
    let Some(n) = v.as_u64().and_then(|n| u32::try_from(n).ok()) else { return Err(err) };
    if (n as usize) < len { Ok(n) } else { Err(err) }
}

/// Drop modulators that do not point at a float parameter of a module still in the chain.
pub fn sanitize_mods(links: &[TdLink], mods: &[TdMod]) -> Vec<TdMod> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for m in mods {
        if out.len() >= MAX_MODS {
            break;
        }
        let Some(module) = links.iter().find(|link| link.id == m.link).map(|link| link.module) else { continue };
        if m.id == 0 || m.id == OUT_PORT || !seen.insert(m.id) || m.param.len() > 64 || !is_float_param(module, &m.param) {
            continue;
        }
        let mut m = m.clone();
        m.depth = if m.depth.is_finite() { m.depth.clamp(0.0, 100.0) } else { full_depth() };
        m.note = if (m.note as usize) < NOTES.len() { m.note } else { default_note() };
        m.wave = if (m.wave as usize) < WAVES.len() { m.wave } else { 0 };
        m.attack_ms = stage_ms(m.attack_ms, default_attack());
        m.decay_ms = stage_ms(m.decay_ms, default_decay());
        m.sustain = if m.sustain.is_finite() { m.sustain.clamp(0.0, 100.0) } else { default_sustain() };
        m.release_ms = stage_ms(m.release_ms, default_release());
        out.push(m);
    }
    out
}

fn stage_ms(v: f64, default: f64) -> f64 {
    if v.is_finite() { v.clamp(0.0, MAX_STAGE_MS) } else { default }
}

fn is_float_param(module: u32, id: &str) -> bool {
    let Some(name) = PROCESSES.get(module as usize).copied() else { return false };
    module_params().into_iter().any(|def| def.group == Some(name) && def.id == id && matches!(def.kind, ParamKind::Float { .. }))
}

fn parse_mods(s: &str) -> Vec<TdMod> {
    if s.trim().is_empty() || s.len() > 32_768 {
        return Vec::new();
    }
    let Ok(raw) = serde_json::from_str::<Vec<TdMod>>(s) else { return Vec::new() };
    // The chain is not known here. Callers that have it run [`sanitize_mods`].
    raw.into_iter().take(MAX_MODS).filter(|m| m.id != 0 && m.id != OUT_PORT && m.param.len() <= 64 && !m.param.chars().any(|c| c.is_control())).collect()
}

/// Video inputs stored on an effect. A missing or unreadable value is none.
pub fn sources_of(e: &EffectInstance) -> Vec<TdSource> {
    let Some(p) = e.param(SOURCES) else { return Vec::new() };
    let ParamValue::Text(s) = &p.value else { return Vec::new() };
    parse_sources(s)
}

/// JSON for [`SOURCES`].
pub fn sources_json(sources: &[TdSource]) -> String {
    serde_json::to_string(sources).unwrap_or_else(|_| "[]".to_string())
}

/// A cable from one output to one input. `from` is [`CLIP_PORT`], a module id, or a video input.
/// `to` is a module id or [`OUT_PORT`]. `from_port` and `to_port` pick the connector on that node.
/// Each input takes one cable. An output can feed several inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TdCable {
    pub from: u32,
    /// Output connector. Every module here has one image output, so this stays `0`.
    #[serde(default)]
    pub from_port: u8,
    pub to: u32,
    /// Input connector. `0` is the picture. A second connector is the module's extra input.
    #[serde(default)]
    pub to_port: u8,
}

impl TdCable {
    /// A cable into the first input from the only output.
    pub fn wire(from: u32, to: u32) -> Self {
        Self { from, from_port: 0, to, to_port: 0 }
    }

    /// A cable into a named connector.
    pub fn into_input(from: u32, to: u32, to_port: u8) -> Self {
        Self { from, from_port: 0, to, to_port }
    }
}

/// Image inputs of one process, in connector order. Names follow the public operator pages:
/// Luma Blur, Displace, Lookup and Remap take a second image, and Noise's input is the picture
/// the noise is composited onto. Every other mapped module takes the one picture it cooks.
pub fn module_inputs(module: u32) -> &'static [&'static str] {
    match PROCESSES.get(module as usize).copied() {
        Some("Luma Blur") => &["Image", "Luma"],
        Some("Displace") => &["Source", "Displace"],
        Some("Lookup") => &["Image", "Lookup"],
        Some("Remap") => &["Source", "UV"],
        Some("Composite") => &["Input 1", "Input 2"],
        Some("Noise") => &["Composite"],
        Some(_) => &["Image"],
        None => &[],
    }
}

/// Image outputs of one process. Each mapped module has the one picture it cooks.
pub fn module_outputs(module: u32) -> &'static [&'static str] {
    if PROCESSES.get(module as usize).is_some() { &["Out"] } else { &[] }
}

/// Operator families, in the sense TouchDesigner uses them: a picture (TOP), channel values
/// (CHOP), placement (SOP), a table-style kernel (DAT), or a surface shading look (MAT).
///
/// Every module here still cooks one picture. The family is the kind of work, so the chain can
/// show those kinds in different colors. It is not a claim that the module is that operator in
/// TouchDesigner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TdFamily {
    Top,
    Chop,
    Sop,
    Dat,
    Mat,
}

impl TdFamily {
    pub const ALL: [TdFamily; 5] = [TdFamily::Top, TdFamily::Chop, TdFamily::Sop, TdFamily::Dat, TdFamily::Mat];

    pub fn label(self) -> &'static str {
        match self {
            TdFamily::Top => "TOP",
            TdFamily::Chop => "CHOP",
            TdFamily::Sop => "SOP",
            TdFamily::Dat => "DAT",
            TdFamily::Mat => "MAT",
        }
    }
}

/// The family of one process. `None` when `module` is not in the menu.
pub fn module_family(module: u32) -> Option<TdFamily> {
    PROCESSES.get(module as usize).copied().map(family_of)
}

fn family_of(name: &str) -> TdFamily {
    match name {
        "Level" | "Luma Level" | "HSV Adjust" | "Monochrome" | "Threshold" | "Limit" | "Math" | "Channel Mix" | "Reorder" | "HSV to RGB" | "RGB to HSV"
        | "Tone Map" => TdFamily::Chop,
        "Transform" | "Flip" | "Mirror" | "Tile" | "Crop" | "Fit" | "Resolution" => TdFamily::Sop,
        "Convolve" => TdFamily::Dat,
        "Emboss" | "Slope" | "Normal Map" => TdFamily::Mat,
        _ => TdFamily::Top,
    }
}

/// Cables saved on the effect. `None` means they were never set, so the chain is wired in order.
pub fn cables_of(e: &EffectInstance) -> Option<Vec<TdCable>> {
    let p = e.param(CABLES)?;
    let ParamValue::Text(s) = &p.value else { return None };
    if s.trim().is_empty() {
        return None;
    }
    Some(parse_cables(s))
}

/// JSON for [`CABLES`].
pub fn cables_json(cables: &[TdCable]) -> String {
    serde_json::to_string(cables).unwrap_or_else(|_| "[]".to_string())
}

/// The cables that cook: an unset list is the left-to-right chain, clip into the first module and
/// the last module into Out.
pub fn active_cables(links: &[TdLink], sources: &[TdSource], stored: Option<&[TdCable]>) -> Vec<TdCable> {
    match stored {
        None => implicit_cables(links),
        Some(cables) => sanitize_cables(links, sources, cables),
    }
}

/// Clip into the first module, each module into the next, and the last module into Out.
pub fn implicit_cables(links: &[TdLink]) -> Vec<TdCable> {
    let mut cables = Vec::new();
    let mut prev = CLIP_PORT;
    for link in links {
        cables.push(TdCable::wire(prev, link.id));
        prev = link.id;
    }
    if let Some(last) = links.last() {
        cables.push(TdCable::wire(last.id, OUT_PORT));
    }
    cables
}

/// Drops cables that do not land on a real port, that share an input, or that would loop.
pub fn sanitize_cables(links: &[TdLink], sources: &[TdSource], cables: &[TdCable]) -> Vec<TdCable> {
    let mut out = Vec::new();
    for cable in cables {
        if !cable_ports_ok(links, sources, *cable) || cable_would_cycle(&out, cable.from, cable.to) {
            continue;
        }
        out.retain(|kept| !(kept.to == cable.to && kept.to_port == cable.to_port));
        out.push(*cable);
    }
    out
}

/// `true` when adding `from → to` would make a module depend on itself.
pub fn cable_would_cycle(cables: &[TdCable], from: u32, to: u32) -> bool {
    from == to || reaches(cables, to, from)
}

/// The output plugged into connector `0` of `to`, if any. The last cable wins.
pub fn incoming(cables: &[TdCable], to: u32) -> Option<u32> {
    incoming_at(cables, to, 0)
}

/// The output plugged into one connector of `to`.
pub fn incoming_at(cables: &[TdCable], to: u32, port: u8) -> Option<u32> {
    cables.iter().rev().find(|cable| cable.to == to && cable.to_port == port).map(|cable| cable.from)
}

/// Modules that must cook for Out, upstream first. `Some(empty)` is the clip plugged straight
/// into Out. `None` is a loop or an Out that is unwired or wired to a missing module.
pub fn cook_order(links: &[TdLink], cables: &[TdCable]) -> Option<Vec<u32>> {
    let sink = incoming(cables, OUT_PORT)?;
    if sink == CLIP_PORT {
        return Some(Vec::new());
    }
    if !links.iter().any(|link| link.id == sink) {
        return None;
    }
    let mut order = Vec::new();
    let mut visiting = BTreeSet::new();
    let mut done = BTreeSet::new();
    if !walk_upstream(sink, 0, links, cables, &mut visiting, &mut done, &mut order) {
        return None;
    }
    Some(order)
}

fn walk_upstream(
    id: u32,
    depth: usize,
    links: &[TdLink],
    cables: &[TdCable],
    visiting: &mut BTreeSet<u32>,
    done: &mut BTreeSet<u32>,
    order: &mut Vec<u32>,
) -> bool {
    if depth > MAX_LINKS.saturating_add(2) || visiting.contains(&id) {
        return false;
    }
    if done.contains(&id) {
        return true;
    }
    visiting.insert(id);
    let mut upstream = Vec::new();
    for cable in cables.iter().filter(|cable| cable.to == id) {
        if cable.from != CLIP_PORT && links.iter().any(|link| link.id == cable.from) && !upstream.contains(&cable.from) {
            upstream.push(cable.from);
        }
    }
    for src in upstream {
        if !walk_upstream(src, depth.saturating_add(1), links, cables, visiting, done, order) {
            return false;
        }
    }
    visiting.remove(&id);
    done.insert(id);
    order.push(id);
    true
}

fn reaches(cables: &[TdCable], start: u32, goal: u32) -> bool {
    let mut stack = vec![start];
    let mut seen = BTreeSet::new();
    while let Some(port) = stack.pop() {
        if port == goal {
            return true;
        }
        if !seen.insert(port) || seen.len() > MAX_LINKS.saturating_add(2) {
            continue;
        }
        for cable in cables {
            if cable.from == port {
                stack.push(cable.to);
            }
        }
    }
    false
}

fn cable_ports_ok(links: &[TdLink], sources: &[TdSource], cable: TdCable) -> bool {
    if cable.from_port != 0 || cable.from == cable.to || cable.from == OUT_PORT || cable.to == CLIP_PORT {
        return false;
    }
    let from_ok = cable.from == CLIP_PORT || links.iter().any(|link| link.id == cable.from) || sources.iter().any(|source| source.id == cable.from);
    if !from_ok {
        return false;
    }
    let inputs = if cable.to == OUT_PORT {
        1
    } else {
        match links.iter().find(|link| link.id == cable.to) {
            Some(link) => module_inputs(link.module).len(),
            None => return false,
        }
    };
    usize::from(cable.to_port) < inputs
}

fn parse_cables(s: &str) -> Vec<TdCable> {
    serde_json::from_str::<Vec<TdCable>>(s).unwrap_or_default()
}

fn parse_sources(s: &str) -> Vec<TdSource> {
    if s.trim().is_empty() {
        return Vec::new();
    }
    let Ok(raw) = serde_json::from_str::<Vec<TdSource>>(s) else { return Vec::new() };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for source in raw {
        if out.len() >= MAX_LINKS {
            break;
        }
        if source.id == 0 || source.id == OUT_PORT || !seen.insert(source.id) {
            continue;
        }
        out.push(source);
    }
    out
}

/// Gives every module with a second image input a video module on that input, unless another
/// module already feeds it. Video modules nothing uses are dropped.
pub fn attach_video_inputs(links: &[TdLink], sources: &[TdSource], cables: &[TdCable]) -> (Vec<TdSource>, Vec<TdCable>) {
    let mut sources = kept_sources(links, sources);
    let mut cables = sanitize_cables(links, &sources, cables);
    for link in links {
        if module_inputs(link.module).len() < 2 || cables.iter().any(|cable| cable.to == link.id && cable.to_port == 1) {
            continue;
        }
        let Some(id) = fresh_node_id(links, &sources) else { continue };
        sources.push(TdSource { id, item: 0, col: 0, row: 0, placed: false });
        cables.push(TdCable::into_input(id, link.id, 1));
    }
    sources.retain(|source| cables.iter().any(|cable| cable.from == source.id));
    cables.retain(|cable| cable.from == CLIP_PORT || links.iter().any(|link| link.id == cable.from) || sources.iter().any(|source| source.id == cable.from));
    (sources, cables)
}

fn kept_sources(links: &[TdLink], sources: &[TdSource]) -> Vec<TdSource> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for source in sources {
        if out.len() >= MAX_LINKS {
            break;
        }
        if source.id == 0 || source.id == OUT_PORT || links.iter().any(|link| link.id == source.id) || !seen.insert(source.id) {
            continue;
        }
        out.push(*source);
    }
    out
}

fn fresh_node_id(links: &[TdLink], sources: &[TdSource]) -> Option<u32> {
    let mut id = links.iter().map(|link| link.id).chain(sources.iter().map(|source| source.id)).max().unwrap_or(0).saturating_add(1).max(1);
    for _ in 0..=MAX_LINKS.saturating_mul(2) {
        let used = id == 0 || id == OUT_PORT || links.iter().any(|link| link.id == id) || sources.iter().any(|source| source.id == id);
        if !used {
            return Some(id);
        }
        id = id.saturating_add(1);
        if id == 0 {
            id = 1;
        }
    }
    None
}

/// The chain a new TouchDesigner dialog starts from: one Distortion module, wired from the clip to Out.
pub fn default_setup() -> TdSetup {
    let links = vec![TdSetupLink { id: 1, module: 0, values: module_defaults(0), col: 1, row: 0, placed: true }];
    let td_links: Vec<TdLink> = links.iter().map(setup_link).collect();
    let grid = TdGrid { clip_col: 0, clip_row: 0, out_col: 2, out_row: 0, placed: true };
    TdSetup {
        name: String::new(),
        links,
        cables: implicit_cables(&td_links),
        sources: Vec::new(),
        grid,
        host: default_host_string(),
        port: default_port_f64(),
        mods: Vec::new(),
    }
}

/// Check a setup and drop anything that cannot cook: a bad name, an unknown module, a cable to a
/// missing port, a control that is not one of that module's. A video node stays even when nothing
/// is plugged into it, so the editor can wire it later. The host and port fall back to the bridge defaults.
pub fn prepare_setup(mut setup: TdSetup) -> Result<TdSetup, &'static str> {
    let name = setup.name.trim();
    if name.is_empty() {
        return Err("the setup needs a name");
    }
    if name.chars().count() > 64 {
        return Err("that name is too long");
    }
    if name.chars().any(|c| c.is_control()) {
        return Err("that name is not usable");
    }
    setup.name = name.to_string();
    setup.links.truncate(MAX_LINKS);
    let mut seen = BTreeSet::new();
    setup.links.retain(|link| link.id != 0 && link.id != OUT_PORT && PROCESSES.get(link.module as usize).is_some() && seen.insert(link.id));
    for link in &mut setup.links {
        link.values = clean_values(link.module, &link.values);
    }
    for link in &mut setup.links {
        link.col = link.col.min(MAX_COLS.saturating_sub(1));
        link.row = link.row.min(MAX_ROWS.saturating_sub(1));
    }
    let td_links: Vec<TdLink> = setup.links.iter().map(setup_link).collect();
    setup.sources = kept_sources(&td_links, &setup.sources);
    for source in &mut setup.sources {
        source.col = source.col.min(MAX_COLS.saturating_sub(1));
        source.row = source.row.min(MAX_ROWS.saturating_sub(1));
    }
    setup.cables = sanitize_cables(&td_links, &setup.sources, &setup.cables);
    setup.mods = sanitize_mods(&td_links, &setup.mods);
    setup.grid.clip_col = setup.grid.clip_col.min(MAX_COLS.saturating_sub(1));
    setup.grid.clip_row = setup.grid.clip_row.min(MAX_ROWS.saturating_sub(1));
    setup.grid.out_col = setup.grid.out_col.min(MAX_COLS.saturating_sub(1));
    setup.grid.out_row = setup.grid.out_row.min(MAX_ROWS.saturating_sub(1));
    let host = setup.host.trim();
    setup.host =
        if host.is_empty() || host.len() > 253 || host.chars().any(|c| c.is_control() || c.is_whitespace()) { default_host_string() } else { host.to_string() };
    setup.port = if setup.port.is_finite() && (1.0..=65535.0).contains(&setup.port) { setup.port } else { default_port_f64() };
    Ok(setup)
}

/// Remember `setup`, replacing one with the same name. A 33rd new name is refused.
pub fn store_setup(setups: &mut Vec<TdSetup>, setup: TdSetup) -> Result<(), &'static str> {
    let setup = prepare_setup(setup)?;
    let new = !setups.iter().any(|kept| kept.name.eq_ignore_ascii_case(&setup.name));
    if new && setups.len() >= MAX_SETUPS {
        return Err("too many saved setups");
    }
    setups.retain(|kept| !kept.name.eq_ignore_ascii_case(&setup.name));
    setups.push(setup);
    Ok(())
}

/// Remove the setup with this name. `false` means there was no such setup.
pub fn delete_setup(setups: &mut Vec<TdSetup>, name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    let before = setups.len();
    setups.retain(|kept| !kept.name.eq_ignore_ascii_case(name));
    setups.len() != before
}

fn setup_link(link: &TdSetupLink) -> TdLink {
    TdLink { id: link.id, module: link.module, col: link.col, row: link.row, placed: link.placed }
}

fn module_defaults(module: u32) -> BTreeMap<String, ParamValue> {
    clean_values(module, &BTreeMap::new())
}

fn clean_values(module: u32, values: &BTreeMap<String, ParamValue>) -> BTreeMap<String, ParamValue> {
    let Some(name) = PROCESSES.get(module as usize).copied() else { return BTreeMap::new() };
    module_params()
        .into_iter()
        .filter(|def| def.group == Some(name))
        .map(|def| {
            let value = match values.get(def.id) {
                Some(value) => clean_value(&def, value),
                None => def.default.clone(),
            };
            (def.id.to_string(), value)
        })
        .collect()
}

fn clean_value(def: &ParamDef, value: &ParamValue) -> ParamValue {
    match (&def.kind, value) {
        (ParamKind::Float { min, max, .. }, ParamValue::Float(v)) if v.is_finite() => ParamValue::Float(if min <= max { v.clamp(*min, *max) } else { *v }),
        (ParamKind::Choice(opts), ParamValue::Choice(i)) if (*i as usize) < opts.len() => ParamValue::Choice(*i),
        (ParamKind::Bool, ParamValue::Bool(v)) => ParamValue::Bool(*v),
        (ParamKind::Color, ParamValue::Color(v)) => ParamValue::Color(*v),
        (ParamKind::Text, ParamValue::Text(v)) => ParamValue::Text(v.chars().take(256).collect()),
        _ => def.default.clone(),
    }
}

fn parse_chain(s: &str) -> Vec<TdLink> {
    if s.trim().is_empty() {
        return Vec::new();
    }
    let Ok(raw) = serde_json::from_str::<Vec<TdLink>>(s) else { return Vec::new() };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for link in raw {
        if out.len() >= MAX_LINKS {
            break;
        }
        if link.id == 0 || link.id == OUT_PORT || !seen.insert(link.id) || PROCESSES.get(link.module as usize).is_none() {
            continue;
        }
        let mut link = link;
        link.col = link.col.min(MAX_COLS.saturating_sub(1));
        link.row = link.row.min(MAX_ROWS.saturating_sub(1));
        out.push(link);
    }
    out
}

const EXTEND: &[&str] = &["Hold", "Repeat", "Mirror"];
/// Composite operations whose formulas are written on the public Composite TOP page.
const COMPOSITE_OP: &[&str] =
    &["Over", "Add", "Average", "Difference", "Inside", "Maximum", "Minimum", "Outside", "Screen", "Subtract", "Under", "Atop", "Xor"];
const CHANNEL: &[&str] = &["R", "G", "B", "A"];

fn g(name: &'static str, param: ParamDef) -> ParamDef {
    super::grp(param, name)
}

fn pct(name: &'static str, id: &'static str, label: &'static str, default: f64) -> ParamDef {
    g(name, f(id, label, default, 0.0, 100.0, "%"))
}

fn span(name: &'static str, id: &'static str, label: &'static str, default: f64, min: f64, max: f64, unit: &'static str) -> ParamDef {
    g(name, f(id, label, default, min, max, unit))
}

fn pick(name: &'static str, id: &'static str, label: &'static str, opts: &'static [&'static str], default: u32) -> ParamDef {
    g(name, ch(id, label, opts, default))
}

fn flag(name: &'static str, id: &'static str, label: &'static str, default: bool) -> ParamDef {
    g(name, super::b(id, label, default))
}

fn paint(name: &'static str, id: &'static str, label: &'static str, rgb: [f32; 3]) -> ParamDef {
    g(name, super::col(id, label, [rgb[0], rgb[1], rgb[2], 1.0]))
}

/// Controls in wire order. The first float of each process is the strength the cook already
/// understood (its slider is mapped onto 0..1000). Later values are that module's own settings.
fn module_params() -> Vec<ParamDef> {
    let mut v = Vec::new();
    let push = |v: &mut Vec<ParamDef>, batch: Vec<ParamDef>| v.extend(batch);
    push(&mut v, vec![pct("Distortion", "td.distort.shift", "Shift", 40.0)]);
    push(&mut v, vec![pct("RGB Split", "td.rgb.offset", "Offset", 40.0)]);
    push(&mut v, vec![pct("Blur", "td.blur.size", "Size", 20.0), pick("Blur", "td.blur.extend", "Extend", EXTEND, 0)]);
    push(&mut v, vec![pct("Luma Blur", "td.lumaBlur.size", "Size", 20.0)]);
    push(
        &mut v,
        vec![
            pct("Bloom", "td.bloom.size", "Size", 20.0),
            span("Bloom", "td.bloom.threshold", "Threshold", 170.0, 0.0, 255.0, ""),
            pct("Bloom", "td.bloom.gain", "Gain", 100.0),
        ],
    );
    push(&mut v, vec![pct("Level", "td.level.contrast", "Contrast", 0.0), span("Level", "td.level.brightness", "Brightness", 0.0, -100.0, 100.0, "")]);
    push(
        &mut v,
        vec![pct("Luma Level", "td.lumaLevel.contrast", "Contrast", 0.0), span("Luma Level", "td.lumaLevel.brightness", "Brightness", 0.0, -100.0, 100.0, "")],
    );
    push(
        &mut v,
        vec![
            span("HSV Adjust", "td.hsv.hue", "Hue Offset", 0.0, 0.0, 360.0, "°"),
            span("HSV Adjust", "td.hsv.saturation", "Saturation", 0.0, -100.0, 100.0, ""),
            span("HSV Adjust", "td.hsv.value", "Value", 0.0, -100.0, 100.0, ""),
        ],
    );
    push(&mut v, vec![pct("Monochrome", "td.mono.amount", "Amount", 100.0)]);
    push(&mut v, vec![span("Threshold", "td.threshold.level", "Threshold", 128.0, 0.0, 255.0, "")]);
    push(&mut v, vec![pct("Limit", "td.limit.amount", "Amount", 0.0)]);
    push(&mut v, vec![pct("Edge", "td.edge.strength", "Strength", 40.0), span("Edge", "td.edge.step", "Sample Step", 1.0, 1.0, 8.0, "px")]);
    push(&mut v, vec![pct("Emboss", "td.emboss.strength", "Strength", 40.0), span("Emboss", "td.emboss.midpoint", "Midpoint", 128.0, 0.0, 255.0, "")]);
    push(&mut v, vec![pct("Slope", "td.slope.strength", "Strength", 40.0)]);
    push(&mut v, vec![pct("Convolve", "td.convolve.amount", "Sharpen", 40.0)]);
    push(&mut v, vec![pct("Displace", "td.displace.x", "Scale X", 40.0), pct("Displace", "td.displace.y", "Scale Y", 40.0)]);
    push(&mut v, vec![pct("Lens Distort", "td.lens.strength", "Strength", 40.0)]);
    push(
        &mut v,
        vec![
            span("Transform", "td.transform.rotate", "Rotate", 0.0, 0.0, 360.0, "°"),
            span("Transform", "td.transform.scale", "Scale", 100.0, 1.0, 400.0, "%"),
            span("Transform", "td.transform.x", "Translate X", 0.0, -100.0, 100.0, "%"),
            span("Transform", "td.transform.y", "Translate Y", 0.0, -100.0, 100.0, "%"),
        ],
    );
    push(&mut v, vec![pct("Flip", "td.flip.mix", "Mix", 0.0), flag("Flip", "td.flip.vertical", "Flip Vertical", false)]);
    push(&mut v, vec![pct("Mirror", "td.mirror.mix", "Mix", 0.0)]);
    push(&mut v, vec![span("Tile", "td.tile.count", "Tiles", 1.0, 1.0, 8.0, "")]);
    push(&mut v, vec![pct("Crop", "td.crop.amount", "Crop", 0.0)]);
    push(&mut v, vec![pct("Channel Mix", "td.mix.amount", "Swap", 0.0)]);
    push(
        &mut v,
        vec![
            pct("Reorder", "td.reorder.cycle", "Cycle", 0.0),
            pick("Reorder", "td.reorder.r", "Red From", CHANNEL, 0),
            pick("Reorder", "td.reorder.g", "Green From", CHANNEL, 1),
            pick("Reorder", "td.reorder.b", "Blue From", CHANNEL, 2),
        ],
    );
    push(&mut v, vec![pct("Chroma Key", "td.chroma.tolerance", "Tolerance", 40.0), paint("Chroma Key", "td.chroma.color", "Key Color", [0.0, 1.0, 0.0])]);
    push(&mut v, vec![pct("RGB Key", "td.rgbKey.tolerance", "Tolerance", 40.0), paint("RGB Key", "td.rgbKey.color", "Key Color", [0.0, 0.0, 0.0])]);
    push(&mut v, vec![pct("HSV to RGB", "td.hsvToRgb.mix", "Mix", 100.0)]);
    push(&mut v, vec![pct("RGB to HSV", "td.rgbToHsv.mix", "Mix", 100.0)]);
    push(&mut v, vec![pct("Normal Map", "td.normal.strength", "Strength", 40.0)]);
    push(&mut v, vec![pct("Tone Map", "td.tone.amount", "Amount", 40.0)]);
    push(&mut v, vec![pct("Noise", "td.noise.amount", "Amount", 20.0), span("Noise", "td.noise.seed", "Seed", 0.0, 0.0, 999.0, "")]);
    push(&mut v, vec![pct("Math", "td.math.multiply", "Multiply", 0.0), span("Math", "td.math.add", "Add", 0.0, -100.0, 100.0, "")]);
    push(&mut v, vec![pct("Matte", "td.matte.amount", "Amount", 100.0)]);
    push(&mut v, vec![span("Lookup", "td.lookup.steps", "Steps", 8.0, 2.0, 16.0, "")]);
    push(&mut v, vec![pct("Anti Alias", "td.alias.amount", "Amount", 40.0)]);
    push(&mut v, vec![pct("Remap", "td.remap.amount", "Amplitude", 40.0)]);
    push(&mut v, vec![pct("Fit", "td.fit.amount", "Inset", 0.0)]);
    push(&mut v, vec![pct("Resolution", "td.resolution.amount", "Block", 0.0)]);
    push(
        &mut v,
        vec![
            pct("Composite", "td.composite.mix", "Mix", 100.0),
            pick("Composite", "td.composite.operation", "Operation", COMPOSITE_OP, 0),
            flag("Composite", "td.composite.swap", "Swap Order", false),
        ],
    );
    v
}

pub(super) fn def() -> EffectDef {
    let mut port = super::fs("port", "Port", f64::from(DEFAULT_PORT), (1.0, 65535.0), (40_000.0, 50_000.0), "", 0);
    port.animatable = false;
    port.group = Some("Bridge");
    let mut params = vec![ch("process", "Process", PROCESSES, 0)];
    params.extend(module_params());
    params.push(ParamDef {
        id: "host",
        label: "Host",
        kind: ParamKind::Text,
        default: ParamValue::Text(DEFAULT_HOST.to_string()),
        animatable: false,
        group: Some("Bridge"),
    });
    params.push(port);
    params.push(ParamDef {
        id: CHAIN,
        label: "Chain",
        kind: ParamKind::Text,
        default: ParamValue::Text(String::new()),
        animatable: false,
        group: Some("Internal"),
    });
    params.push(ParamDef {
        id: CABLES,
        label: "Cables",
        kind: ParamKind::Text,
        default: ParamValue::Text(String::new()),
        animatable: false,
        group: Some("Internal"),
    });
    params.push(ParamDef {
        id: SOURCES,
        label: "Sources",
        kind: ParamKind::Text,
        default: ParamValue::Text(String::new()),
        animatable: false,
        group: Some("Internal"),
    });
    params.push(ParamDef {
        id: GRID,
        label: "Grid",
        kind: ParamKind::Text,
        default: ParamValue::Text(String::new()),
        animatable: false,
        group: Some("Internal"),
    });
    params.push(ParamDef {
        id: MODS,
        label: "Modulators",
        kind: ParamKind::Text,
        default: ParamValue::Text(String::new()),
        animatable: false,
        group: Some("Internal"),
    });
    EffectDef {
        id: "touchdesigner",
        name: "TouchDesigner",
        kind: EffectKind::Video,
        category: &["TouchDesigner"],
        params,
        intrinsic: false,
        accelerated: false,
        float32: false,
        yuv: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::{effect_defs, find_effect};

    #[test]
    fn touchdesigner_is_its_own_folder_with_a_process_menu() {
        let d = find_effect("touchdesigner").unwrap();
        assert_eq!(d.category, &["TouchDesigner"]);
        assert_eq!(d.name, "TouchDesigner");
        assert!(!d.accelerated);
        assert!(!d.intrinsic);
        let process = d.param("process").unwrap();
        assert_eq!(process.kind, ParamKind::Choice(PROCESSES));
        assert_eq!(PROCESSES.len(), COMMANDS.len());
        assert_eq!(PROCESSES.first().copied(), Some("Distortion"));
        assert_eq!(COMMANDS.first().copied(), Some("clip.touchDesigner.distortion"));
        assert_eq!(PROCESSES.last().copied(), Some("Resolution"));
        assert!(COMMANDS.iter().enumerate().all(|(i, id)| !COMMANDS[..i].contains(id)));
        assert_eq!(process.default, ParamValue::Choice(0));
        assert!(d.param("amount").is_none(), "each process has its own controls");
        assert!(module_param_visible(0, None) && module_param_visible(0, Some("Bridge")));
        assert!(module_param_visible(0, Some("Distortion")));
        assert!(!module_param_visible(0, Some("Blur")));
        assert!(!module_param_visible(0, Some("Internal")));
        assert!(module_param_visible(2, Some("Blur")));
        assert_eq!(d.param(CHAIN).unwrap().default, ParamValue::Text(String::new()));
        assert_eq!(d.param(CABLES).unwrap().default, ParamValue::Text(String::new()));
        let ids: Vec<_> = d.params.iter().map(|p| p.id).collect();
        assert!(ids.iter().enumerate().all(|(i, id)| !ids[..i].contains(id)));
        for (i, name) in PROCESSES.iter().enumerate() {
            assert!(d.params.iter().any(|p| p.group == Some(name)), "{name}");
            assert!(module_param_visible(i as u32, Some(name)));
        }
        assert_eq!(d.param("host").unwrap().default, ParamValue::Text(DEFAULT_HOST.to_string()));
        assert_eq!(d.param("port").unwrap().default, ParamValue::Float(f64::from(DEFAULT_PORT)));
        assert!(effect_defs().iter().filter(|e| e.category.first() == Some(&"Video Effects")).all(|e| e.id != "touchdesigner"));
    }

    #[test]
    fn a_chain_keeps_stable_link_ids_and_drops_bad_entries() {
        let raw = r#"[{"id":2,"module":1},{"id":2,"module":0},{"id":0,"module":1},{"id":3,"module":99},{"id":4,"module":2}]"#;
        assert_eq!(parse_chain(raw), vec![TdLink::new(2, 1), TdLink::new(4, 2)]);
        assert_eq!(link_key(2, "td.blur.size"), "td.l2.td.blur.size");
        assert!(is_link_key("td.l2.td.blur.size"));
        assert!(!is_link_key("td.lumaBlur.size"));
        assert!(parse_chain("").is_empty());
        assert!(parse_chain("nope").is_empty());
        let long: Vec<_> = (1..=40).map(|id| TdLink::new(id, 0)).collect();
        assert_eq!(parse_chain(&chain_json(&long)).len(), MAX_LINKS);
        let mut e = find_effect("touchdesigner").unwrap().instance();
        e.param_mut(CHAIN).unwrap().value = ParamValue::Text(raw.to_string());
        assert_eq!(chain_of(&e).len(), 2);
    }

    #[test]
    fn cables_run_from_the_clip_through_modules_to_out() {
        let links = [TdLink::new(1, 0), TdLink::new(2, 1)];
        let along = implicit_cables(&links);
        assert_eq!(along, vec![TdCable::wire(CLIP_PORT, 1), TdCable::wire(1, 2), TdCable::wire(2, OUT_PORT)]);
        assert_eq!(cook_order(&links, &along).unwrap(), vec![1, 2]);
        let reversed = [TdCable::wire(CLIP_PORT, 2), TdCable::wire(2, 1), TdCable::wire(1, OUT_PORT)];
        assert_eq!(cook_order(&links, &reversed).unwrap(), vec![2, 1]);
        assert!(cable_would_cycle(&reversed[..2], 1, 2));
        let cleaned = sanitize_cables(&links, &[], &[TdCable::wire(1, 2), TdCable::wire(2, 1), TdCable::wire(9, 1)]);
        assert_eq!(cleaned, vec![TdCable::wire(1, 2)]);
        assert_eq!(module_inputs(2), &["Image"]);
        assert_eq!(module_inputs(3), &["Image", "Luma"]);
        assert_eq!(module_inputs(15), &["Source", "Displace"]);
        assert_eq!(module_inputs(30), &["Composite"]);
        assert_eq!(module_inputs(33), &["Image", "Lookup"]);
        assert_eq!(module_inputs(35), &["Source", "UV"]);
        assert_eq!(module_outputs(0), &["Out"]);
        let luma = [TdLink::new(1, 3)];
        let ports = sanitize_cables(&luma, &[], &[TdCable::into_input(CLIP_PORT, 1, 1), TdCable::into_input(CLIP_PORT, 1, 2), TdCable::wire(CLIP_PORT, 1)]);
        assert_eq!(ports, vec![TdCable::into_input(CLIP_PORT, 1, 1), TdCable::wire(CLIP_PORT, 1)]);
        let two = [TdLink::new(2, 2), TdLink::new(4, 30), TdLink::new(3, 3)];
        let both = [TdCable::wire(CLIP_PORT, 2), TdCable::wire(CLIP_PORT, 4), TdCable::wire(2, 3), TdCable::into_input(4, 3, 1), TdCable::wire(3, OUT_PORT)];
        assert_eq!(cook_order(&two, &both).unwrap(), vec![2, 4, 3]);
        let luma = [TdLink::new(3, 3)];
        let (sources, cables) = attach_video_inputs(&luma, &[], &implicit_cables(&luma));
        assert_eq!(sources.len(), 1);
        assert!(cables.iter().any(|cable| cable.to == 3 && cable.to_port == 1 && cable.from == sources[0].id));
        assert_eq!(cook_order(&luma, &cables).unwrap(), vec![3]);
        let blur = [TdLink::new(3, 2)];
        let (sources, cables) = attach_video_inputs(&blur, &sources, &cables);
        assert!(sources.is_empty());
        assert!(cables.iter().all(|cable| cable.to_port == 0));
        assert!(cables_of(&find_effect("touchdesigner").unwrap().instance()).is_none());
    }

    #[test]
    fn a_video_can_reach_a_second_input_through_another_module() {
        let links = [TdLink::new(1, 0), TdLink::new(2, 3)];
        let source = TdSource { id: 9, item: 4, col: 0, row: 1, placed: true };
        let cables = [TdCable::wire(CLIP_PORT, 2), TdCable::wire(9, 1), TdCable::into_input(1, 2, 1), TdCable::wire(2, OUT_PORT)];
        let kept = sanitize_cables(&links, &[source], &cables);
        assert_eq!(kept.len(), 4);
        assert_eq!(cook_order(&links, &kept).unwrap(), vec![1, 2]);
        let placed = parse_chain(r#"[{"id":2,"module":1,"col":4,"row":2,"placed":true}]"#);
        assert_eq!(placed.len(), 1);
        assert_eq!((placed[0].col, placed[0].row, placed[0].placed), (4, 2, true));
    }

    #[test]
    fn each_module_has_an_operator_family() {
        assert_eq!(module_family(2), Some(TdFamily::Top));
        assert_eq!(module_family(5), Some(TdFamily::Chop));
        assert_eq!(module_family(17), Some(TdFamily::Sop));
        assert_eq!(module_family(14), Some(TdFamily::Dat));
        assert_eq!(module_family(12), Some(TdFamily::Mat));
        assert_eq!(TdFamily::Chop.label(), "CHOP");
        assert!(module_family(255).is_none());
        for (i, name) in PROCESSES.iter().enumerate() {
            assert!(module_family(i as u32).is_some(), "{name}");
        }
    }

    #[test]
    fn a_saved_setup_keeps_the_chain_and_replaces_the_same_name() {
        use std::collections::BTreeMap;
        let mut values = BTreeMap::new();
        values.insert("td.lumaBlur.size".to_string(), ParamValue::Float(150.0));
        values.insert("nope".to_string(), ParamValue::Float(1.0));
        let setup = TdSetup {
            name: "  Look  ".into(),
            links: vec![
                TdSetupLink { id: 1, module: 0, values: BTreeMap::new(), col: 0, row: 0, placed: false },
                TdSetupLink { id: 2, module: 3, values, col: 0, row: 0, placed: false },
                TdSetupLink { id: 2, module: 1, values: BTreeMap::new(), col: 0, row: 0, placed: false },
            ],
            cables: vec![TdCable::wire(1, 2), TdCable::wire(9, 2)],
            sources: vec![],
            grid: TdGrid::default(),
            host: " ".into(),
            port: -1.0,
            mods: vec![TdMod::lfo(1, 1, "td.distort.shift"), TdMod::lfo(2, 1, "missing")],
        };
        let mut setups = Vec::new();
        store_setup(&mut setups, setup).unwrap();
        assert_eq!(setups.len(), 1);
        let saved = &setups[0];
        assert_eq!(saved.name, "Look");
        assert_eq!(saved.host, DEFAULT_HOST);
        assert_eq!(saved.port, f64::from(DEFAULT_PORT));
        assert_eq!(saved.links.len(), 2);
        assert_eq!(saved.links[0].values.get("td.distort.shift"), Some(&ParamValue::Float(40.0)));
        assert_eq!(saved.links[1].values.get("td.lumaBlur.size"), Some(&ParamValue::Float(100.0)));
        assert!(saved.links[1].values.get("nope").is_none());
        assert!(saved.sources.is_empty(), "a saved graph keeps the cables the user made");
        assert!(saved.cables.iter().any(|cable| cable.from == 1 && cable.to == 2));
        assert!(saved.cables.iter().all(|cable| cable.from != 9));
        assert_eq!(saved.mods.len(), 1, "a modulator aimed at a missing parameter is dropped");
        assert_eq!(saved.mods[0].param, "td.distort.shift");
        store_setup(&mut setups, TdSetup { name: "look".into(), ..default_setup() }).unwrap();
        assert_eq!(setups.len(), 1);
        assert_eq!(setups[0].name, "look");
        assert_eq!(setups[0].links.len(), 1);
        assert!(store_setup(&mut setups, TdSetup { name: "  ".into(), ..default_setup() }).is_err());
        let mut full = Vec::new();
        for i in 0..MAX_SETUPS {
            store_setup(&mut full, TdSetup { name: format!("s{i}"), ..default_setup() }).unwrap();
        }
        assert!(store_setup(&mut full, TdSetup { name: "extra".into(), ..default_setup() }).is_err());
        store_setup(&mut full, TdSetup { name: "s0".into(), ..default_setup() }).unwrap();
        assert_eq!(full.len(), MAX_SETUPS);
        assert!(delete_setup(&mut full, "S0"));
        assert!(!delete_setup(&mut full, "missing"));
        let start = default_setup();
        assert_eq!(start.links.len(), 1);
        assert_eq!(start.links[0].module, 0);
        assert_eq!(start.cables, implicit_cables(&[TdLink::new(1, 0)]));
        assert!(start.grid.placed);
        assert_eq!((start.links[0].col, start.links[0].row), (1, 0));
        assert!(start.mods.is_empty());
    }

    #[test]
    fn an_envelope_uses_the_tempo_for_its_length_and_milliseconds_for_its_stages() {
        assert_eq!(note_ms(ENVELOPE_NOTE, 120.0).unwrap().round() as i64, 2_000);
        assert_eq!(note_ms(LFO_NOTE, 120.0).unwrap().round() as i64, 500);
        assert!(note_ms(0, 0.0).is_none());
        assert!(note_ms(99, 120.0).is_none());
        let env = TdMod { attack_ms: 100.0, decay_ms: 0.0, sustain: 100.0, release_ms: 0.0, ..TdMod::envelope(1, 1, "td.blur.size") };
        assert_eq!(mod_signal(&env, filmcraft_time::Tick::ZERO, Some(120.0)).unwrap(), 0.0);
        let peak = filmcraft_time::Tick::from_seconds_f64(0.1);
        assert!((mod_signal(&env, peak, Some(120.0)).unwrap() - 1.0).abs() < 0.02);
        let held = filmcraft_time::Tick::from_seconds_f64(1.0);
        assert!((mod_signal(&env, held, Some(120.0)).unwrap() - 1.0).abs() < 1e-6);
        assert!(mod_signal(&env, peak, None).is_none());
        let at_bottom =
            modulate(40.0, 0.0, 100.0, &[env.clone()], ModAt { link: 1, param: "td.blur.size", tick: filmcraft_time::Tick::ZERO, bpm: Some(120.0) });
        assert!(at_bottom.abs() < 1e-6, "{at_bottom}");
        let at_top = modulate(40.0, 0.0, 100.0, &[env], ModAt { link: 1, param: "td.blur.size", tick: peak, bpm: Some(120.0) });
        assert!((at_top - 40.0).abs() < 1.0, "{at_top}");
        let lfo = TdMod::lfo(2, 1, "td.blur.size");
        let quarter = filmcraft_time::ticks_per_beat(120.0).unwrap();
        let crest = filmcraft_time::Tick(quarter / 4);
        let swung = modulate(50.0, 0.0, 100.0, &[lfo], ModAt { link: 1, param: "td.blur.size", tick: crest, bpm: Some(120.0) });
        assert!(swung > 50.0, "{swung}");
        assert!(parse_mods("").is_empty());
        assert!(parse_mods("{").is_empty());
        assert!(parse_mods(&"[".repeat(40_000)).is_empty());
        let links = vec![TdLink::new(1, 2)];
        let bad = mods_from_value(&serde_json::json!([{"id": 1, "kind": "lfo", "link": 1, "param": "nope"}]), &links).unwrap_err();
        assert_eq!(bad, "that parameter cannot be modulated");
        let ok = mods_from_value(&serde_json::json!([{"id": 1, "kind": "envelope", "link": 1, "param": "td.blur.size", "attackMs": 12.0}]), &links).unwrap();
        assert_eq!(ok[0].attack_ms, 12.0);
        assert_eq!(ok[0].note, ENVELOPE_NOTE);
        assert!(mods_from_value(&serde_json::json!("nope"), &links).is_err());
    }
}
