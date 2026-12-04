//! Timeline ▸ Video generator: import chosen videos and lay each one as a single quarter note.
//!
//! A quarter note is one beat of the sequence tempo, in 4/4. The clips sit in a row on the video
//! track, each starting on a beat, picture only. One undo step, labelled "Video generator".
//!
//! `timeline.videoGenerator {"items":[id]}` lays project items. `{"paths":[str]}` imports those
//! video files first (optional `bin`) and then lays them, in the order given. `time` is the tick
//! the row is nearest to; omitted, it is the playhead. `transition` is a video transition id or
//! name (`none` omits it). `transitionNote` is `sixteenth`, `eighth` or `quarter` (default
//! `quarter`): the transition length, and the note the song is cut on. `audio` is one audio file.
//! The chosen videos repeat until that file ends. `sync` reads the song's hits at the sequence
//! tempo. `density` is 0 to 1: 1 cuts every selected note, and lower values hold a clip across
//! several notes and end it on the nearest hit. `energy` is 0 to 1. Zero does not read loudness.
//! Above zero, each section's loudness and spectrum shorten the full-band parts toward the
//! selected note, and density scales that hold. A stretch missing bass, mids, or treble is low
//! energy. Both at 1 cut every selected note.
//!
//! `regionCuts` is a list of tick offsets from the start of the song. When it is present, those
//! moments are the cuts: the form sends each place bass, mids, or treble rise through a
//! threshold. Marks closer than a frame to the previous cut are dropped. An empty list lays one
//! clip across the song. Density and energy are not read for that pass. `clipOrder` is a list of
//! indexes into the imported videos, one per clip. A clip past the end of that list uses the
//! repeating folder order. An index past the videos is refused.
//!
//! `slice` lays that row first, then cuts it again and shuffles the shots. `sliceIntensity`
//! is 0 to 1: 0 cuts every bar, and 1 cuts a random 32nd or 16th note, on a 32nd-note hit
//! when the song has one. The shuffle keeps those cuts and keeps pieces of one source apart.
//!
//! `transitionRandom` with `transitionLikelihood` (0 to 1, default 1) decides the cuts one
//! clip at a time. 1 puts a transition into and out of every clip. 0.5 is a coin toss for each
//! clip: a clip that wins has a transition on both sides. A cut is joined when either clip asked
//! for it. Without `transitionRandom`, every cut that can hold the note still gets one.

use filmcraft_project::{ClipId, ItemId};
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, ItemPlacement, bad, has_seq, place_item};
use crate::{Result, Session};

const CMD: &str = "timeline.videoGenerator";

/// Most source videos one Video generator pass accepts. A larger list is refused, not cut.
const MAX_CLIPS: usize = 500;
/// Most clips the row may lay while it repeats across a song.
const MAX_PLACED: usize = 4_000;

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Video generator…",
        menu: &[],
        shortcut: None,
        params: r#"{"items":[id]?,"paths":[str]?,"time":ticks?,"bin":binId?,"transition":str?,"transitionNote":"sixteenth|eighth|quarter"?,"transitionRandom":bool=false,"transitionLikelihood":0..1=1,"audio":path?,"sync":bool=false,"density":0..1=1,"energy":0..1=0,"regionCuts":[ticks]?,"clipOrder":[int]?,"slice":bool=false,"sliceIntensity":0..1=0,"seed":u64?}"#,
        enabled: has_seq,
        run: lay,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }]
}

fn lay(s: &mut Session, p: &Value) -> Result<Value> {
    has_seq(s).map_err(|e| bad(CMD, e))?;
    let bpm = s.active_sequence().and_then(|q| q.settings.tempo_bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let beat = filmcraft_time::ticks_per_beat(bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let origin = match p.get("time") {
        None => s.playhead(),
        Some(_) => tick_param(p)?,
    };
    let vdest = s.targeting().video_dest.ok_or_else(|| bad(CMD, "no video track"))?;
    let requested = requested(p)?;
    if let Request::Items(ids) = &requested {
        for id in ids {
            let pi = s.project.item(*id).ok_or_else(|| bad(CMD, "no such item"))?;
            if !pi.has_video() {
                return Err(bad(CMD, "each clip needs a picture"));
            }
        }
    }
    let start = nearest_beat(origin, beat);
    let rate = s.sequence_rate();
    let frame = rate.frame_duration();
    let transition = transition_request(p)?;
    let transition_random = crate::commands::bool_p(p, "transitionRandom").unwrap_or(false);
    let transition_likelihood = if transition_random { transition_likelihood_param(p)? } else { 1.0 };
    let audio_path = audio_path(p)?;
    let sync = crate::commands::bool_p(p, "sync").unwrap_or(false);
    if sync && audio_path.is_none() {
        return Err(bad(CMD, "attach an audio file to sync to the music"));
    }
    let density = if sync { density_param(p)? } else { 1.0 };
    let energy = if sync { energy_param(p)? } else { 0.0 };
    let slice = crate::commands::bool_p(p, "slice").unwrap_or(false);
    let slice_intensity = if slice { slice_intensity_param(p)? } else { 0.0 };
    let seed = seed_param(p)?;
    let region_marks = region_cuts_param(p)?;
    let clip_order = clip_order_param(p)?;
    if region_marks.is_some() && audio_path.is_none() {
        return Err(bad(CMD, "region cuts need an audio file"));
    }
    let using_regions = region_marks.is_some();
    let note_steps = if audio_path.is_some() { Some(note_steps(p)?) } else { None };
    let adest = match &audio_path {
        Some(_) => Some(s.targeting().audio_dest.ok_or_else(|| bad(CMD, "no audio track"))?),
        None => None,
    };
    let (clips, transitions, audio_clip) = s.edit_group("Video generator", |s| {
        let ids = match requested {
            Request::Items(ids) => ids,
            Request::Paths(paths) => import_videos(s, p, &paths)?,
        };
        let audio_item = match &audio_path {
            Some(path) => Some(import_audio(s, p, path)?),
            None => None,
        };
        let cuts = match audio_item {
            Some(item) => {
                if let Some(marks) = &region_marks {
                    Some(bounds_from_marks(s, item, marks)?)
                } else {
                    let steps = note_steps.ok_or_else(|| bad(CMD, "`transitionNote` is sixteenth, eighth or quarter"))?;
                    Some(audio_cuts(s, item, bpm, density, energy, steps)?)
                }
            }
            None => None,
        };
        let row = match &cuts {
            Some(bounds) => Tick(*bounds.last().ok_or_else(|| bad(CMD, "the audio file is empty"))?),
            None => Tick(
                beat.checked_mul(i64::try_from(ids.len()).map_err(|_| bad(CMD, "too many clips"))?)
                    .ok_or_else(|| bad(CMD, "the row runs past the end of the timeline"))?,
            ),
        };
        let placed_n = cuts.as_ref().map(|b| b.len().saturating_sub(1)).unwrap_or(ids.len());
        if placed_n == 0 || placed_n > MAX_PLACED {
            let hint = if using_regions { "Raise a threshold so fewer moments cross it" } else { "Lower the transient density or the track energy" };
            return Err(bad(CMD, format!("Video generator lays 1 to {MAX_PLACED} clips; this song would need {placed_n}. {hint}")));
        }
        let mut out = Vec::with_capacity(placed_n);
        for i in 0..placed_n {
            let Some(idx) = ordered_source(i, ids.len(), clip_order.as_deref()) else {
                return Err(bad(CMD, "clip order points past the videos"));
            };
            let Some(item) = ids.get(idx).copied() else {
                return Err(bad(CMD, "clip order points past the videos"));
            };
            let pi = s.project.item(item).ok_or_else(|| bad(CMD, "no such item"))?;
            if !pi.has_video() {
                return Err(bad(CMD, "each clip needs a picture"));
            }
            let (at, gap) = match &cuts {
                Some(bounds) => {
                    let at = start.0.checked_add(bounds[i]).ok_or_else(|| bad(CMD, "the row runs past the end of the timeline"))?;
                    (at, bounds[i + 1] - bounds[i])
                }
                None => {
                    let at = start
                        .0
                        .checked_add(beat.checked_mul(i as i64).ok_or_else(|| bad(CMD, "too many clips"))?)
                        .ok_or_else(|| bad(CMD, "the row runs past the end of the timeline"))?;
                    (at, beat)
                }
            };
            let dur = clip_duration(pi.duration(), Tick(gap), frame);
            let placed = place_item(
                s,
                ItemPlacement {
                    item,
                    range: TimeRange::new(Tick::ZERO, dur),
                    at: Tick(at),
                    vdest: Some(vdest),
                    adest: None,
                    insert: false,
                    label: "Video generator",
                    audio_split: None,
                },
            )?;
            out.extend(placed.iter().copied());
        }
        let audio_clip = match (audio_item, adest) {
            (Some(item), Some(dest)) => {
                let media = s.project.item(item).map(|i| i.duration()).unwrap_or(Tick::ZERO);
                let dur = if media.0 > 0 { media.max(frame) } else { row.max(frame) };
                let placed = place_item(
                    s,
                    ItemPlacement {
                        item,
                        range: TimeRange::new(Tick::ZERO, dur),
                        at: start,
                        vdest: None,
                        adest: Some(dest),
                        insert: false,
                        label: "Video generator",
                        audio_split: None,
                    },
                )?;
                placed.first().map(|c| c.0)
            }
            _ => None,
        };
        let final_ids =
            if slice { slice_and_shuffle(s, &out, SlicePass { start, row, audio: audio_item, bpm, intensity: slice_intensity, seed })? } else { out };
        let transitions = match &transition {
            Some((effect, note)) => {
                lay_transitions(s, &final_ids, TransitionLay { effect, note, bpm, random: transition_random, likelihood: transition_likelihood, seed })?
            }
            None => 0,
        };
        Ok((final_ids.iter().map(|c| c.0).collect::<Vec<_>>(), transitions, audio_clip))
    })?;
    Ok(json!({
        "clips": clips,
        "start": start.0,
        "beat": beat,
        "transitions": transitions,
        "audio": audio_clip,
        "sync": sync,
        "density": density,
        "energy": energy,
        "slice": slice,
        "sliceIntensity": slice_intensity,
        "transitionRandom": transition_random,
        "transitionLikelihood": transition_likelihood,
        "regionCuts": using_regions,
    }))
}

fn transition_likelihood_param(p: &Value) -> Result<f64> {
    match crate::commands::f64_p(p, "transitionLikelihood") {
        None => Ok(1.0),
        Some(v) if v.is_finite() && (0.0..=1.0).contains(&v) => Ok(v),
        Some(_) => Err(bad(CMD, "transition likelihood is from 0 to 1")),
    }
}

fn slice_intensity_param(p: &Value) -> Result<f64> {
    match crate::commands::f64_p(p, "sliceIntensity") {
        None => Ok(0.0),
        Some(v) if v.is_finite() && (0.0..=1.0).contains(&v) => Ok(v),
        Some(_) => Err(bad(CMD, "cut and randomize is from 0 to 1")),
    }
}

fn seed_param(p: &Value) -> Result<u64> {
    match p.get("seed") {
        None => {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(1);
            Ok(u64::try_from(nanos).unwrap_or(u64::MAX))
        }
        Some(Value::Number(n)) => n.as_u64().ok_or_else(|| bad(CMD, "`seed` must be a non-negative integer")),
        Some(_) => Err(bad(CMD, "`seed` must be a non-negative integer")),
    }
}

struct SlicePass {
    start: Tick,
    row: Tick,
    audio: Option<ItemId>,
    bpm: f64,
    intensity: f64,
    seed: u64,
}

/// Razor the row at the intensity grid, then shuffle the pieces. One failure rolls the
/// whole Video generator edit back, because this pass is part of the same edit.
fn slice_and_shuffle(s: &mut Session, clips: &[ClipId], pass: SlicePass) -> Result<Vec<ClipId>> {
    let step = filmcraft_time::ticks_per_thirty_second(pass.bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let hits = match pass.audio {
        Some(item) => thirty_second_hits(s, item, pass.bpm, step)?,
        None => Vec::new(),
    };
    let marks = filmcraft_audio_dsp::rhythm::plan_slice(&hits, step, pass.intensity, pass.row.0, pass.seed);
    let times: Vec<Tick> = marks.iter().copied().filter(|t| *t > 0 && *t < pass.row.0).map(|t| Tick(pass.start.0.saturating_add(t))).collect();
    let ids = razor_at(s, clips, &times)?;
    if ids.len() > MAX_PLACED {
        return Err(bad(CMD, format!("Video generator lays at most {MAX_PLACED} clips; lower the cut and randomize intensity")));
    }
    if ids.len() >= 2 {
        let clip_ids: Vec<u64> = ids.iter().map(|c| c.0).collect();
        if let Err(e) = s.execute("timeline.shuffleClips", json!({"clips": clip_ids, "seed": pass.seed})) {
            let msg = e.to_string();
            if msg.contains("same video") {
                return Err(bad(CMD, "cut and randomize would put pieces of the same video side by side. Lower the slider, or add another video."));
            }
            return Err(e);
        }
    }
    Ok(ids)
}

/// 32nd-note onsets in `item`, as ticks from the start of the file. The region stamp reads the
/// same map so a click stays on the hits the song already has.
pub(crate) fn thirty_second_hits(s: &Session, item: ItemId, bpm: f64, step: i64) -> Result<Vec<i64>> {
    let sr = s.active_sequence().map(|q| q.settings.sample_rate).unwrap_or(48_000).max(1);
    let media = s.project.item(item).map(|i| i.duration()).unwrap_or(Tick::ZERO);
    let len = media.to_units_floor(i64::from(sr));
    if len <= 0 {
        return Ok(Vec::new());
    }
    let channels = load_audio(s, item, sr, len)?;
    let refs: Vec<&[f32]> = channels.iter().map(Vec::as_slice).collect();
    let map = filmcraft_audio_dsp::rhythm::map_thirty_seconds(&refs, sr, bpm).map_err(|e| bad(CMD, e.to_string()))?;
    let mut hits = Vec::new();
    for transient in map.transients {
        let tick = Tick::from_units(transient.sample, i64::from(sr)).0;
        let snapped = snap_step(tick, step);
        if snapped > 0 && snapped < media.0 {
            hits.push(snapped);
        }
    }
    hits.sort_unstable();
    hits.dedup();
    Ok(hits)
}

fn snap_step(tick: i64, step: i64) -> i64 {
    let step = step.max(1);
    let base = tick.div_euclid(step).saturating_mul(step);
    let next = base.saturating_add(step);
    if tick.saturating_sub(base) <= next.saturating_sub(tick) { base } else { next }
}

fn razor_at(s: &mut Session, clips: &[ClipId], times: &[Tick]) -> Result<Vec<ClipId>> {
    if times.is_empty() {
        return Ok(clips.to_vec());
    }
    s.edit_sequence("Video generator", |q, ctx, _| {
        let mut ids: Vec<ClipId> = clips.to_vec();
        for t in times {
            let owners: Vec<ClipId> = ids.iter().copied().filter(|id| q.find_item(*id).is_some_and(|(_, it)| it.start < *t && *t < it.end())).collect();
            for id in owners {
                ids.extend(filmcraft_edit::razor_items(q, &[id], *t, ctx));
            }
        }
        Ok(ids)
    })
}

fn density_param(p: &Value) -> Result<f64> {
    match crate::commands::f64_p(p, "density") {
        None => Ok(1.0),
        Some(d) if d.is_finite() && (0.0..=1.0).contains(&d) => Ok(d),
        Some(_) => Err(bad(CMD, "transient density is from 0 to 1")),
    }
}

fn energy_param(p: &Value) -> Result<f64> {
    match crate::commands::f64_p(p, "energy") {
        None => Ok(0.0),
        Some(e) if e.is_finite() && (0.0..=1.0).contains(&e) => Ok(e),
        Some(_) => Err(bad(CMD, "track energy is from 0 to 1")),
    }
}

/// Which imported video fills slot `slot`. `order` is one index per clip. A missing entry repeats
/// the folder. `None` when there are no videos, or an entry points past them.
fn ordered_source(slot: usize, sources: usize, order: Option<&[usize]>) -> Option<usize> {
    if sources == 0 {
        return None;
    }
    let idx = order.and_then(|list| list.get(slot)).copied().unwrap_or(slot % sources);
    if idx < sources { Some(idx) } else { None }
}

fn clip_order_param(p: &Value) -> Result<Option<Vec<usize>>> {
    let Some(value) = p.get("clipOrder") else { return Ok(None) };
    let Some(list) = value.as_array() else {
        return Err(bad(CMD, "clip order is a list of video indexes"));
    };
    if list.len() > MAX_PLACED {
        return Err(bad(CMD, "clip order is too long"));
    }
    let mut order = Vec::with_capacity(list.len());
    for value in list {
        let Some(idx) = value.as_u64().and_then(|n| usize::try_from(n).ok()) else {
            return Err(bad(CMD, "clip order is a list of video indexes"));
        };
        order.push(idx);
    }
    Ok(Some(order))
}

fn region_cuts_param(p: &Value) -> Result<Option<Vec<i64>>> {
    let Some(value) = p.get("regionCuts") else { return Ok(None) };
    let Some(list) = value.as_array() else {
        return Err(bad(CMD, "region cuts are tick offsets from the start of the song"));
    };
    if list.len() > MAX_PLACED {
        return Err(bad(CMD, "region cuts are too many; raise a threshold"));
    }
    let mut marks = Vec::with_capacity(list.len());
    for value in list {
        let Some(tick) = value.as_i64().or_else(|| value.as_u64().and_then(|n| i64::try_from(n).ok())) else {
            return Err(bad(CMD, "region cuts are tick offsets from the start of the song"));
        };
        if tick < 0 {
            return Err(bad(CMD, "region cuts are tick offsets from the start of the song"));
        }
        if tick > 0 {
            marks.push(tick);
        }
    }
    marks.sort_unstable();
    marks.dedup();
    Ok(Some(marks))
}

/// `0`, each mark that is at least a frame after the previous one, then the end of the file.
fn bounds_from_marks(s: &Session, item: ItemId, marks: &[i64]) -> Result<Vec<i64>> {
    let media = s.project.item(item).map(|i| i.duration()).unwrap_or(Tick::ZERO);
    if media.0 <= 0 {
        return Err(bad(CMD, "the audio file is empty"));
    }
    let frame = s.sequence_rate().frame_duration().0.max(1);
    let mut bounds = vec![0_i64];
    for mark in marks {
        if *mark <= 0 || *mark >= media.0 {
            continue;
        }
        let last = bounds.last().copied().unwrap_or(0);
        if mark.saturating_sub(last) < frame {
            continue;
        }
        bounds.push(*mark);
    }
    if bounds.last().copied().unwrap_or(0) < media.0 {
        bounds.push(media.0);
    }
    Ok(bounds)
}

fn note_steps(p: &Value) -> Result<i64> {
    match crate::commands::str_p(p, "transitionNote").unwrap_or("quarter") {
        "quarter" => Ok(4),
        "eighth" => Ok(2),
        "sixteenth" => Ok(1),
        other => Err(bad(CMD, format!("`transitionNote` is sixteenth, eighth or quarter, not `{other}`"))),
    }
}

/// Cut ticks across the whole audio file. The videos repeat over these gaps.
fn audio_cuts(s: &Session, item: ItemId, bpm: f64, density: f64, energy: f64, note_steps: i64) -> Result<Vec<i64>> {
    let sr = s.active_sequence().map(|q| q.settings.sample_rate).unwrap_or(48_000).max(1);
    let media = s.project.item(item).map(|i| i.duration()).unwrap_or(Tick::ZERO);
    if media.0 <= 0 {
        return Err(bad(CMD, "the audio file is empty"));
    }
    let len = media.to_units_floor(i64::from(sr));
    if len <= 0 {
        return Err(bad(CMD, "the audio file is empty"));
    }
    let step = filmcraft_audio_dsp::rhythm::sixteenth_samples(sr, bpm).map_err(|e| bad(CMD, e.to_string()))?;
    // Full density is already one note in every section, so loudness cannot shorten it.
    // Zero energy does not read loudness at all.
    let (hits, sections) = if density < 1.0 {
        let channels = load_audio(s, item, sr, len)?;
        let refs: Vec<&[f32]> = channels.iter().map(Vec::as_slice).collect();
        let hits = filmcraft_audio_dsp::rhythm::map_transients(&refs, sr, bpm)
            .map_err(|e| bad(CMD, e.to_string()))?
            .transients
            .into_iter()
            .map(|t| t.sample)
            .collect();
        let sections = if energy > 0.0 { filmcraft_audio_dsp::rhythm::map_sections(&refs, sr, bpm).map_err(|e| bad(CMD, e.to_string()))? } else { Vec::new() };
        (hits, sections)
    } else {
        (Vec::new(), Vec::new())
    };
    let samples = filmcraft_audio_dsp::rhythm::plan_cuts_with_energy(&hits, step, density, energy, &sections, note_steps, len);
    let mut bounds = Vec::with_capacity(samples.len());
    for sample in samples {
        let tick = if sample >= len { media.0 } else { Tick::from_units(sample, i64::from(sr)).0 };
        if bounds.last().copied().is_none_or(|last| tick > last) {
            bounds.push(tick);
        }
    }
    if bounds.last().copied().is_none_or(|last| last < media.0) {
        bounds.push(media.0);
    }
    Ok(bounds)
}

fn audio_path(p: &Value) -> Result<Option<String>> {
    match crate::commands::str_p(p, "audio") {
        Some(path) if !path.is_empty() => {
            if !is_audio_file(path) {
                return Err(bad(CMD, "audio must be an audio file"));
            }
            Ok(Some(path.to_string()))
        }
        _ => Ok(None),
    }
}

fn is_audio_file(path: &str) -> bool {
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    filmcraft_media::AUDIO_EXTENSIONS.contains(&ext.as_str())
}

fn import_audio(s: &mut Session, p: &Value, path: &str) -> Result<ItemId> {
    let mut q = json!({"paths": [path], "imageSequence": false});
    if let Some(bin) = p.get("bin") {
        q["bin"] = bin.clone();
    }
    let imported = s.execute("file.import", q)?;
    if let Some(msg) = imported["errors"].as_array().and_then(|a| a.first()).and_then(Value::as_str) {
        return Err(bad(CMD, msg));
    }
    let id = imported["items"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(Value::as_u64)
        .map(ItemId)
        .ok_or_else(|| bad(CMD, "the audio file could not be imported"))?;
    let item = s.project.item(id).ok_or_else(|| bad(CMD, "the audio file could not be imported"))?;
    if !item.has_audio() {
        return Err(bad(CMD, "the audio file has no audio"));
    }
    Ok(id)
}

/// The file's samples at `sr`, capped at ten minutes. `len` is the caller's media length in samples.
fn load_audio(s: &Session, item: ItemId, sr: u32, len: i64) -> Result<Vec<Vec<f32>>> {
    let max = i64::try_from(u64::from(sr).saturating_mul(filmcraft_audio_dsp::remix::MAX_ANALYSIS_SECONDS)).unwrap_or(i64::MAX);
    let len = len.min(max);
    if len <= 0 {
        return Err(bad(CMD, "the audio file is empty"));
    }
    let frames = usize::try_from(len).map_err(|_| bad(CMD, "the audio is longer than 10 minutes"))?;
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let src = filmcraft_render::SourceProvider::source(&provider, item).ok_or_else(|| bad(CMD, "the audio file could not be read"))?;
    let buf = src.audio(0, frames, sr).map_err(|e| bad(CMD, format!("reading the audio: {e}")))?;
    Ok(buf.channels)
}

/// A video transition to lay on each cut, and the longest note it may be. Absent when the row is hard cuts.
fn transition_request(p: &Value) -> Result<Option<(String, String)>> {
    let Some(name) = crate::commands::str_p(p, "transition") else { return Ok(None) };
    if name.is_empty() || name.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let def = filmcraft_project::vtransition::find_transition(name, filmcraft_project::EffectKind::VideoTransition)
        .ok_or_else(|| bad(CMD, format!("unknown video transition `{name}`")))?;
    let note = crate::commands::str_p(p, "transitionNote").unwrap_or("quarter");
    if !matches!(note, "sixteenth" | "eighth" | "quarter") {
        return Err(bad(CMD, "`transitionNote` is sixteenth, eighth or quarter"));
    }
    Ok(Some((def.id.to_string(), note.to_string())))
}

/// Longest note, at most the one the user chose, that fits in `room` and lasts at least one frame.
/// Lengths are whole 32nd notes: a quarter is eight, an eighth four, a 16th two, a 32nd one.
fn fitted_note(requested: &str, room: i64, step: i64, frame: i64) -> Option<i64> {
    let max = match requested {
        "quarter" => 8,
        "eighth" => 4,
        "sixteenth" => 2,
        _ => return None,
    };
    let mut steps = max;
    while steps >= 1 {
        let dur = step.saturating_mul(steps);
        if dur <= room && dur >= frame {
            return Some(dur);
        }
        if steps == 1 {
            break;
        }
        steps /= 2;
    }
    None
}

struct TransitionLay<'a> {
    effect: &'a str,
    note: &'a str,
    bpm: f64,
    /// When set, each clip rolls `likelihood` for a transition into it and out of it.
    random: bool,
    likelihood: f64,
    seed: u64,
}

/// `effect` on each cut where two clips in the row meet. The transition is the chosen note, or
/// the longest shorter note that still fits on that cut, down to a 32nd. A cut with no such note,
/// or a gap, is left as a hard cut. With `random`, a cut is joined when either clip won its roll.
/// One failure rolls the whole Video generator edit back.
fn lay_transitions(s: &mut Session, clips: &[ClipId], lay: TransitionLay<'_>) -> Result<u64> {
    let step = filmcraft_time::ticks_per_thirty_second(lay.bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let frame = s.sequence_rate().frame_duration().0;
    let mut n = 0u64;
    for i in 0..clips.len().saturating_sub(1) {
        let left_id = clips[i];
        let right_id = clips[i + 1];
        if !abut(s, left_id, right_id) {
            continue;
        }
        // A clip that wins the toss keeps a transition on both sides. The shared cut is one join.
        if lay.random && !clip_wants_transition(lay.seed, i, lay.likelihood) && !clip_wants_transition(lay.seed, i + 1, lay.likelihood) {
            continue;
        }
        let (Some(left), Some(right)) = (clip_span(s, left_id), clip_span(s, right_id)) else { continue };
        let room = (left.1.0 - left.0.0).min(right.1.0 - right.0.0).saturating_mul(2);
        let Some(dur) = fitted_note(lay.note, room, step, frame) else { continue };
        place_centered_note(s, left_id, right_id, lay.effect, Tick(dur))?;
        n += 1;
    }
    Ok(n)
}

/// Whether clip `index` gets a transition into it and out of it.
///
/// `likelihood` of 1 always does, and 0 never does. Anything in between draws once per clip.
/// The draw is mixed across the full 64-bit range, so 0.5 is a coin toss rather than a run of
/// the same answer for the first clips. A cut between two clips is still one transition: it is
/// laid when either clip won.
pub(crate) fn clip_wants_transition(seed: u64, index: usize, likelihood: f64) -> bool {
    if !likelihood.is_finite() || likelihood <= 0.0 {
        return false;
    }
    if likelihood >= 1.0 {
        return true;
    }
    let n = u64::try_from(index).unwrap_or(u64::MAX);
    let mut z = seed.wrapping_add(n).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let draw = z >> 32;
    let scaled = likelihood * 4_294_967_296.0;
    // 1.0 already returned. The product stays inside 2^32, where every integer is exact.
    let limit = if !scaled.is_finite() || scaled <= 0.0 {
        0
    } else if scaled >= 4_294_967_296.0 {
        4_294_967_296
    } else {
        scaled.floor() as u64
    };
    draw < limit
}

fn place_centered_note(s: &mut Session, left: ClipId, right: ClipId, effect: &str, dur: Tick) -> Result<()> {
    let def = filmcraft_project::vtransition::find_transition(effect, filmcraft_project::EffectKind::VideoTransition)
        .ok_or_else(|| bad(CMD, format!("unknown video transition `{effect}`")))?;
    let instance = def.instance();
    let (track, cut) = {
        let q = s.active_sequence().ok_or_else(|| bad(CMD, "no sequence"))?;
        let (track, it) = q.find_item(right).ok_or_else(|| bad(CMD, format!("no clip {}", right.0)))?;
        (track, it.start)
    };
    let start = cut - dur.mul_ratio(1, 2);
    s.edit_sequence("Video generator", move |q, ctx, _| {
        let tr = filmcraft_project::Transition {
            id: filmcraft_project::TransitionId(0),
            effect: instance,
            start,
            duration: dur,
            from: Some(left),
            to: Some(right),
            align: filmcraft_project::TransitionAlign::CenterAtCut,
            reverse: false,
        };
        filmcraft_edit::add_transition(q, track, tr, ctx)?;
        Ok(())
    })?;
    Ok(())
}

fn clip_span(s: &Session, id: ClipId) -> Option<(Tick, Tick)> {
    let q = s.active_sequence()?;
    q.video_tracks.iter().find_map(|tr| tr.items.iter().find(|it| it.id == id).map(|it| (it.start, it.end())))
}

fn abut(s: &Session, left: ClipId, right: ClipId) -> bool {
    let Some(q) = s.active_sequence() else { return false };
    let span = |id: ClipId| q.video_tracks.iter().find_map(|tr| tr.items.iter().find(|it| it.id == id).map(|it| (it.start, it.end())));
    match (span(left), span(right)) {
        (Some((_, end)), Some((start, _))) => end == start,
        _ => false,
    }
}

enum Request {
    Items(Vec<ItemId>),
    Paths(Vec<String>),
}

fn requested(p: &Value) -> Result<Request> {
    match (p.get("items"), p.get("paths")) {
        (Some(_), Some(_)) => Err(bad(CMD, "give `items` or `paths`, not both")),
        (None, None) => Err(bad(CMD, "give `items` or `paths`")),
        (Some(v), None) => Ok(Request::Items(item_ids(v)?)),
        (None, Some(v)) => Ok(Request::Paths(video_paths(v)?)),
    }
}

fn item_ids(v: &Value) -> Result<Vec<ItemId>> {
    let ids = v.as_array().ok_or_else(|| bad(CMD, "`items` must be a list of item ids"))?;
    if ids.is_empty() || ids.len() > MAX_CLIPS {
        return Err(bad(CMD, format!("`items` needs 1 to {MAX_CLIPS} item ids")));
    }
    ids.iter().map(|v| v.as_u64().map(ItemId).ok_or_else(|| bad(CMD, "`items` must be a list of item ids"))).collect()
}

fn video_paths(v: &Value) -> Result<Vec<String>> {
    let paths = v.as_array().ok_or_else(|| bad(CMD, "`paths` must be a list of video files"))?;
    if paths.is_empty() || paths.len() > MAX_CLIPS {
        return Err(bad(CMD, format!("`paths` needs 1 to {MAX_CLIPS} video files")));
    }
    paths
        .iter()
        .map(|v| {
            let path = v.as_str().ok_or_else(|| bad(CMD, "`paths` must be a list of video files"))?;
            if !is_video_file(path) {
                return Err(bad(CMD, "paths must be video files"));
            }
            Ok(path.to_string())
        })
        .collect()
}

fn is_video_file(path: &str) -> bool {
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    filmcraft_media::VIDEO_EXTENSIONS.contains(&ext.as_str())
}

fn import_videos(s: &mut Session, p: &Value, paths: &[String]) -> Result<Vec<ItemId>> {
    let mut q = json!({"paths": paths, "imageSequence": false});
    if let Some(bin) = p.get("bin") {
        q["bin"] = bin.clone();
    }
    let imported = s.execute("file.import", q)?;
    if let Some(msg) = imported["errors"].as_array().and_then(|a| a.first()).and_then(Value::as_str) {
        return Err(bad(CMD, msg));
    }
    let ids: Vec<ItemId> = imported["items"].as_array().map(|a| a.iter().filter_map(|v| v.as_u64().map(ItemId)).collect()).unwrap_or_default();
    if ids.len() != paths.len() {
        return Err(bad(CMD, "a video could not be imported"));
    }
    Ok(ids)
}

fn tick_param(p: &Value) -> Result<Tick> {
    match p.get("time") {
        Some(Value::Number(n)) => {
            let t = n.as_i64().ok_or_else(|| bad(CMD, "`time` must be a tick count"))?;
            if t < 0 { Err(bad(CMD, "`time` must not be negative")) } else { Ok(Tick(t)) }
        }
        _ => Err(bad(CMD, "`time` must be a tick count")),
    }
}

/// Nearest beat at `step` ticks. A tie stays on the earlier beat. `step` is a positive beat length.
fn nearest_beat(tick: Tick, step: i64) -> Tick {
    let base = tick.0.div_euclid(step).saturating_mul(step);
    let next = base.saturating_add(step);
    let earlier = tick.0.saturating_sub(base) <= next.saturating_sub(tick.0);
    Tick(if earlier { base } else { next }).max(Tick::ZERO)
}

/// How long one bead is: one beat, or the whole video when that is shorter, and at least one frame.
fn clip_duration(available: Tick, beat: Tick, frame: Tick) -> Tick {
    let want = if available.0 > 0 { available.min(beat) } else { beat };
    want.max(frame)
}

#[cfg(test)]
mod tests {
    use super::ordered_source;

    #[test]
    fn clip_order_keeps_a_locked_slot_and_repeats_after_the_list() {
        assert_eq!(ordered_source(0, 3, Some(&[2, 0])), Some(2));
        assert_eq!(ordered_source(1, 3, Some(&[2, 0])), Some(0));
        assert_eq!(ordered_source(2, 3, Some(&[2, 0])), Some(2), "a clip past the order repeats the folder");
        assert_eq!(ordered_source(4, 3, None), Some(1));
        assert_eq!(ordered_source(0, 0, None), None);
        assert_eq!(ordered_source(0, 2, Some(&[9])), None, "an index past the videos is refused");
    }
}
