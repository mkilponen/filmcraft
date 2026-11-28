//! Region stamp. The tool covers a chosen width: four bars, three, two, one, or a quarter note.
//! A click razors the video under that width and cuts it by the clip-density slider. At 10% a
//! clip may be as long as two bars and is never cut shorter than a quarter note. At 100% the
//! cuts go down to a 16th, never a 32nd or a 64th. The pieces are filled from the other videos
//! imported from the same folder. The audio clip is not cut and not moved. One undo, labelled
//! "Region stamp". Randomize Clip is the one-clip form of that pool: while the tool is on, a
//! click points that video clip at a different imported video. One undo, labelled "Randomize clip".

use filmcraft_project::{ClipId, ItemId, Label, TrackId, TrackKind};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, has_seq};
use crate::{Result, Session};

const CMD: &str = "timeline.regionStamp";
const RANDOMIZE: &str = "timeline.randomizeClip";

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: CMD,
            label: "Region stamp",
            menu: &[],
            shortcut: None,
            params: r#"{"time":tick,"note":"bar4|bar3|bar2|bar|quarter","density":0..1=1,"alternate":bool=false,"alternateNote":"bar|quarter|eighth|sixteenth","seed":u64?}"#,
            enabled: has_seq,
            run: stamp,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: RANDOMIZE,
            label: "Randomize clip",
            menu: &[],
            shortcut: None,
            params: r#"{"clip":id,"seed":u64?}"#,
            enabled: has_seq,
            run: randomize,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
    ]
}

/// The cell that contains `tick`. Its start is the nearest quarter note, and a tie stays on the
/// earlier one. The width is the chosen stamp: four, three, two or one bar, or a quarter note.
pub fn note_span(tick: i64, note: &str, bpm: f64) -> Option<(i64, i64)> {
    let quarter = filmcraft_time::ticks_per_beat(bpm)?;
    let step = filmcraft_time::ticks_per_thirty_second(bpm)?;
    let steps = note_steps(note)?;
    let width = step.saturating_mul(steps);
    if width <= 0 || quarter <= 0 {
        return None;
    }
    let start = nearest_quarter(tick.max(0), quarter);
    Some((start, start.saturating_add(width)))
}

/// The quarter at or nearest `tick`. An equal distance stays on the earlier quarter.
fn nearest_quarter(tick: i64, quarter: i64) -> i64 {
    let quarter = quarter.max(1);
    let base = tick.div_euclid(quarter).saturating_mul(quarter);
    let next = base.saturating_add(quarter);
    if tick.saturating_sub(base) <= next.saturating_sub(tick) { base } else { next }
}

fn note_steps(note: &str) -> Option<i64> {
    match note {
        "quarter" => Some(8),
        "bar" => Some(32),
        "bar2" => Some(64),
        "bar3" => Some(96),
        "bar4" => Some(128),
        _ => None,
    }
}

fn stamp(s: &mut Session, p: &Value) -> Result<Value> {
    has_seq(s).map_err(|e| bad(CMD, e))?;
    let bpm = s.active_sequence().and_then(|q| q.settings.tempo_bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let note = note_param(p)?;
    let tick = time_param(p)?;
    let seed = seed_param(p)?;
    let density = density_param(p)?;
    let alternate = crate::commands::bool_p(p, "alternate").unwrap_or(false);
    let alternate_note = if alternate { alternate_note_param(p)? } else { "quarter".to_string() };
    let (start, end) = note_span(tick, &note, bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let step = filmcraft_time::ticks_per_thirty_second(bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let quarter = filmcraft_time::ticks_per_beat(bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let width = end.saturating_sub(start);
    let (ids, audio) = {
        let q = s.active_sequence().ok_or_else(|| bad(CMD, "no sequence"))?;
        (overlapping(q, Tick(start), Tick(end)), audio_over(q, Tick(start), Tick(end)))
    };
    if ids.is_empty() {
        return Err(bad(CMD, "nothing to cut in this region"));
    }
    let mut times = vec![Tick(start), Tick(end)];
    if alternate {
        let steps = alternate_steps(&alternate_note).ok_or_else(|| bad(CMD, "`alternateNote` is bar, quarter, eighth or sixteenth"))?;
        let note_width = step.saturating_mul(steps);
        let mut at = note_width;
        while at > 0 && at < width && times.len() < 20_000 {
            times.push(Tick(start.saturating_add(at)));
            at = at.saturating_add(note_width);
        }
    } else {
        let hits = match audio {
            Some(audio) if audio.straight => region_hits(&onset_ticks(s, audio.item, bpm, step)?, audio.start, audio.source_in, start, width, step),
            _ => Vec::new(),
        };
        for mark in filmcraft_audio_dsp::rhythm::plan_clip_density(&hits, quarter, density, width) {
            if mark > 0 && mark < width {
                times.push(Tick(start.saturating_add(mark)));
            }
        }
    }
    s.edit_group("Region stamp", |s| {
        let ids = razor(s, &ids, &times)?;
        // Alternate numbers every piece the razor left in the stamp. The id list from the razor
        // can miss a piece the timeline is showing; the section itself is the list.
        let inside = if alternate { video_inside(s, Tick(start), Tick(end)) } else { contained(s, &ids, Tick(start), Tick(end)) };
        if inside.is_empty() {
            return Err(bad(CMD, "nothing to cut in this region"));
        }
        let mut shuffled = false;
        if alternate {
            shuffled = alternate_random(s, &inside, seed)?;
        } else if fill_from_folder(s, &inside, seed)? {
            shuffled = true;
        } else if inside.len() >= 2 && crate::shuffle::separable(s, &inside, seed) {
            let clips: Vec<u64> = inside.iter().map(|c| c.0).collect();
            let dealt = s.execute("timeline.shuffleClips", json!({"clips": clips, "seed": seed}))?;
            shuffled = dealt.get("changed").and_then(Value::as_bool).unwrap_or(false);
        }
        let clips: Vec<u64> = inside.iter().map(|c| c.0).collect();
        Ok(json!({"clips": clips, "note": note, "density": density, "alternate": alternate, "alternateNote": alternate_note, "start": start, "end": end, "shuffled": shuffled}))
    })
}

struct AudioOver {
    item: ItemId,
    start: i64,
    source_in: i64,
    /// Speed 1 and not reversed, so a file onset lands on the timeline by subtraction.
    straight: bool,
}

fn overlapping(q: &filmcraft_project::Sequence, start: Tick, end: Tick) -> Vec<ClipId> {
    let mut ids = Vec::new();
    for track in &q.video_tracks {
        if track.locked {
            continue;
        }
        for it in &track.items {
            if it.start < end && it.end() > start {
                ids.push(it.id);
            }
        }
    }
    ids
}

/// The audio clip that contains the stamp's start, otherwise the first one the stamp overlaps.
fn audio_over(q: &filmcraft_project::Sequence, start: Tick, end: Tick) -> Option<AudioOver> {
    let mut fallback = None;
    for track in &q.audio_tracks {
        for it in &track.items {
            if it.start < end && it.end() > start {
                let over = AudioOver {
                    item: it.item,
                    start: it.start.0,
                    source_in: it.source_in.0,
                    straight: !it.reverse && it.speed.is_finite() && (it.speed - 1.0).abs() < 1e-6,
                };
                if it.start <= start && it.end() > start {
                    return Some(over);
                }
                if fallback.is_none() {
                    fallback = Some(over);
                }
            }
        }
    }
    fallback
}

fn onset_ticks(s: &Session, item: ItemId, bpm: f64, step: i64) -> Result<Vec<i64>> {
    crate::video_generator::thirty_second_hits(s, item, bpm, step).map_err(|e| bad(CMD, plain(&e)))
}

fn plain(err: &crate::EngineError) -> String {
    let text = err.to_string();
    text.split_once(": ").map(|(_, rest)| rest.to_string()).unwrap_or(text)
}

/// Onsets from the audio file, as ticks after the stamp's start, on the 32nd grid.
fn region_hits(media_hits: &[i64], clip_start: i64, source_in: i64, stamp_start: i64, width: i64, step: i64) -> Vec<i64> {
    let Some(origin) = clip_start.checked_sub(source_in) else { return Vec::new() };
    let mut out = Vec::new();
    for hit in media_hits {
        let Some(at) = origin.checked_add(*hit) else { continue };
        let Some(rel) = nearest_step(at, step).checked_sub(stamp_start) else { continue };
        if rel > 0 && rel < width {
            out.push(rel);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn nearest_step(tick: i64, step: i64) -> i64 {
    let step = step.max(1);
    let base = tick.div_euclid(step).saturating_mul(step);
    let next = base.saturating_add(step);
    if tick.saturating_sub(base) <= next.saturating_sub(tick) { base } else { next }
}

fn razor(s: &mut Session, clips: &[ClipId], times: &[Tick]) -> Result<Vec<ClipId>> {
    if times.is_empty() {
        return Ok(clips.to_vec());
    }
    s.edit_sequence("Region stamp", |q, ctx, _| {
        let mut ids = clips.to_vec();
        for t in times {
            let owners: Vec<ClipId> = ids.iter().copied().filter(|id| q.find_item(*id).is_some_and(|(_, it)| it.start < *t && *t < it.end())).collect();
            for id in owners {
                ids.extend(filmcraft_edit::razor_items(q, &[id], *t, ctx));
            }
        }
        Ok(ids)
    })
}

fn contained(s: &Session, ids: &[ClipId], start: Tick, end: Tick) -> Vec<ClipId> {
    let Some(q) = s.active_sequence() else { return Vec::new() };
    let mut inside = Vec::new();
    for id in ids {
        if inside.contains(id) {
            continue;
        }
        let Some((track, it)) = q.find_item(*id) else { continue };
        let video = q.track(track).is_some_and(|t| t.kind == TrackKind::Video);
        if video && it.start >= start && it.end() <= end && it.duration.0 > 0 {
            inside.push(*id);
        }
    }
    inside
}

/// Every unlocked video clip that sits entirely inside the stamp, in track order.
fn video_inside(s: &Session, start: Tick, end: Tick) -> Vec<ClipId> {
    let Some(q) = s.active_sequence() else { return Vec::new() };
    let mut inside = Vec::new();
    for track in &q.video_tracks {
        if track.locked {
            continue;
        }
        for it in &track.items {
            if it.start >= start && it.end() <= end && it.duration.0 > 0 {
                inside.push(it.id);
            }
        }
    }
    inside
}

fn note_param(p: &Value) -> Result<String> {
    let note = crate::commands::str_p(p, "note").unwrap_or("quarter");
    if note_steps(note).is_none() {
        return Err(bad(CMD, format!("`note` is bar4, bar3, bar2, bar or quarter, not `{note}`")));
    }
    Ok(note.to_string())
}

fn alternate_steps(note: &str) -> Option<i64> {
    match note {
        "sixteenth" => Some(2),
        "eighth" => Some(4),
        "quarter" => Some(8),
        "bar" => Some(32),
        _ => None,
    }
}

fn alternate_note_param(p: &Value) -> Result<String> {
    let note = crate::commands::str_p(p, "alternateNote").unwrap_or("quarter");
    if alternate_steps(note).is_none() {
        return Err(bad(CMD, format!("`alternateNote` is bar, quarter, eighth or sixteenth, not `{note}`")));
    }
    Ok(note.to_string())
}

/// Cut pieces in timeline order, one track at a time. The first piece on a track stays.
/// Every later piece whose index is not divisible by 2 takes a different imported video.
/// The pool is every video file in the project, including ones that are only in a bin.
fn alternate_random(s: &mut Session, inside: &[ClipId], seed: u64) -> Result<bool> {
    let slots = folder_slots(s, inside);
    if slots.is_empty() {
        return Ok(false);
    }
    let pool = imported_file_videos(s);
    if pool.len() < 2 {
        return Ok(false);
    }
    let mut state = seed;
    let mut fills = Vec::new();
    let mut track = None;
    let mut index = 0usize;
    for slot in &slots {
        if track != Some(slot.track) {
            track = Some(slot.track);
            index = 0;
        }
        let at = index;
        index = index.saturating_add(1);
        if at.is_multiple_of(2) {
            continue;
        }
        let current = s.project.source_parent(slot.item);
        let Some(item) = pick_other(&s.project, &pool, current, &mut state) else { continue };
        let Some(pi) = s.project.item(item) else { continue };
        let media = pi.duration();
        fills.push(FolderFill {
            clip: slot.id,
            item,
            name: pi.name.clone(),
            label: pi.label,
            color: pi.custom_label_color,
            source_in: source_in_for(slot.duration, media, &mut state),
        });
    }
    if fills.is_empty() {
        return Ok(false);
    }
    let applied = s.edit_sequence("Region stamp", |q, _, _| {
        let mut n = 0;
        for fill in &fills {
            let Some((_, it)) = q.find_item_mut(fill.clip) else { continue };
            it.item = fill.item;
            it.name = fill.name.clone();
            it.label = fill.label;
            it.custom_label_color = fill.color;
            it.source_in = fill.source_in;
            it.speed = 1.0;
            it.reverse = false;
            it.frame_hold = None;
            n += 1;
        }
        Ok(n)
    })?;
    Ok(applied > 0)
}

/// One entry per video file in the project. A second import of the same path is the same source.
fn imported_file_videos(s: &Session) -> Vec<ItemId> {
    let mut ids: Vec<ItemId> = s.project.items.keys().copied().collect();
    ids.sort();
    let mut pool = Vec::new();
    let mut paths = Vec::new();
    for id in ids {
        let parent = s.project.source_parent(id);
        let Some(path) = file_path(&s.project, parent) else { continue };
        let Some(item) = s.project.item(parent) else { continue };
        if !item.has_video() || paths.iter().any(|have| have == &path) {
            continue;
        }
        paths.push(path);
        pool.push(parent);
    }
    pool
}

fn file_path(project: &filmcraft_project::Project, item: ItemId) -> Option<String> {
    let id = project.source_parent(item);
    let media = project.item(id)?.as_media()?;
    match &media.media {
        filmcraft_project::MediaRef::File { path } if !path.is_empty() => Some(path.clone()),
        _ => None,
    }
}

/// A different video file. The same path imported twice is the same source, so it is not a swap.
fn pick_other(project: &filmcraft_project::Project, pool: &[ItemId], current: ItemId, state: &mut u64) -> Option<ItemId> {
    let open: Vec<ItemId> = pool.iter().copied().filter(|id| different_file(project, current, *id)).collect();
    if open.is_empty() {
        return None;
    }
    *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    let n = u64::try_from(open.len()).unwrap_or(1).max(1);
    open.get(usize::try_from(*state % n).unwrap_or(0)).copied()
}

fn different_file(project: &filmcraft_project::Project, current: ItemId, other: ItemId) -> bool {
    if other == current {
        return false;
    }
    match (file_path(project, current), file_path(project, other)) {
        (Some(a), Some(b)) => a != b,
        _ => true,
    }
}

fn density_param(p: &Value) -> Result<f64> {
    match crate::commands::f64_p(p, "density") {
        None => Ok(1.0),
        Some(v) if v.is_finite() && (0.0..=1.0).contains(&v) => Ok(v),
        Some(_) => Err(bad(CMD, "clip density is from 0 to 1")),
    }
}

fn time_param(p: &Value) -> Result<i64> {
    match p.get("time").and_then(Value::as_i64).or_else(|| p.get("time").and_then(Value::as_u64).and_then(|n| i64::try_from(n).ok())) {
        Some(t) => Ok(t),
        None => Err(bad(CMD, "`time` must be a tick")),
    }
}

/// Replace each cut with a video from the same folder as the stamped clip. One video in the
/// region would otherwise stay that video in every cut. Returns whether a folder with more than
/// one video was used.
fn fill_from_folder(s: &mut Session, inside: &[ClipId], seed: u64) -> Result<bool> {
    let slots = folder_slots(s, inside);
    if slots.is_empty() {
        return Ok(false);
    }
    let seeds: Vec<ItemId> = slots.iter().map(|slot| slot.item).collect();
    let pool = folder_sources(&s.project, &seeds);
    if pool.len() < 2 {
        return Ok(false);
    }
    let chosen = assign_pool(&pool, &slots, seed);
    let mut fills = Vec::with_capacity(chosen.len());
    let mut state = seed;
    for (slot, item) in slots.iter().zip(chosen) {
        let Some(pi) = s.project.item(item) else { continue };
        let media = pi.duration();
        fills.push(FolderFill {
            clip: slot.id,
            item,
            name: pi.name.clone(),
            label: pi.label,
            color: pi.custom_label_color,
            source_in: source_in_for(slot.duration, media, &mut state),
        });
    }
    if fills.is_empty() {
        return Ok(false);
    }
    s.edit_sequence("Region stamp", |q, _, _| {
        for fill in &fills {
            let Some((_, it)) = q.find_item_mut(fill.clip) else { continue };
            it.item = fill.item;
            it.name = fill.name.clone();
            it.label = fill.label;
            it.custom_label_color = fill.color;
            it.source_in = fill.source_in;
            it.speed = 1.0;
            it.reverse = false;
            it.frame_hold = None;
        }
        Ok(())
    })?;
    Ok(true)
}

struct FolderFill {
    clip: ClipId,
    item: ItemId,
    name: String,
    label: Label,
    color: Option<filmcraft_project::HexColor>,
    source_in: Tick,
}

struct FolderSlot {
    id: ClipId,
    track: TrackId,
    start: Tick,
    duration: Tick,
    item: ItemId,
    before: Option<u64>,
    after: Option<u64>,
}

fn folder_slots(s: &Session, inside: &[ClipId]) -> Vec<FolderSlot> {
    let Some(q) = s.active_sequence() else { return Vec::new() };
    let mut slots = Vec::new();
    for id in inside {
        let Some((track, it)) = q.find_item(*id) else { continue };
        if !q.track(track).is_some_and(|t| t.kind == TrackKind::Video) {
            continue;
        }
        slots.push(FolderSlot { id: *id, track, start: it.start, duration: it.duration, item: it.item, before: None, after: None });
    }
    slots.sort_by(|a, b| a.track.cmp(&b.track).then(a.start.cmp(&b.start)).then(a.id.cmp(&b.id)));
    for slot in &mut slots {
        let Some(tr) = q.video_tracks.iter().find(|t| t.id == slot.track) else { continue };
        let Some(i) = tr.items.iter().position(|it| it.id == slot.id) else { continue };
        if let Some(prev) = i.checked_sub(1).and_then(|n| tr.items.get(n))
            && prev.end() == slot.start
            && !inside.contains(&prev.id)
        {
            slot.before = Some(s.project.source_parent(prev.item).0);
        }
        if let Some(next) = tr.items.get(i.saturating_add(1))
            && next.start.0 == slot.start.0.saturating_add(slot.duration.0)
            && !inside.contains(&next.id)
        {
            slot.after = Some(s.project.source_parent(next.item).0);
        }
    }
    slots
}

fn folder_sources(project: &filmcraft_project::Project, seeds: &[ItemId]) -> Vec<ItemId> {
    let mut dirs = Vec::new();
    for id in seeds {
        if let Some(dir) = file_dir(project, *id)
            && !dirs.iter().any(|have| have == &dir)
        {
            dirs.push(dir);
        }
    }
    if dirs.is_empty() {
        return Vec::new();
    }
    let mut pool = Vec::new();
    for id in project.items.keys() {
        let Some(dir) = file_dir(project, *id) else { continue };
        if !dirs.iter().any(|have| have == &dir) {
            continue;
        }
        let parent = project.source_parent(*id);
        let Some(item) = project.item(parent) else { continue };
        if item.has_video() && !pool.contains(&parent) {
            pool.push(parent);
        }
    }
    pool.sort();
    pool
}

fn file_dir(project: &filmcraft_project::Project, item: ItemId) -> Option<std::path::PathBuf> {
    let id = project.source_parent(item);
    let media = project.item(id)?.as_media()?;
    let filmcraft_project::MediaRef::File { path } = &media.media else { return None };
    let dir = std::path::Path::new(path).parent()?.to_path_buf();
    (!dir.as_os_str().is_empty()).then_some(dir)
}

fn assign_pool(pool: &[ItemId], slots: &[FolderSlot], seed: u64) -> Vec<ItemId> {
    let mut state = seed;
    let mut chosen: Vec<ItemId> = Vec::with_capacity(slots.len());
    for (i, slot) in slots.iter().enumerate() {
        let mut forbid = Vec::new();
        if let Some(parent) = slot.before {
            forbid.push(parent);
        }
        if let Some(parent) = slot.after {
            forbid.push(parent);
        }
        if i > 0 && slots[i - 1].track == slot.track {
            forbid.push(chosen[i - 1].0);
        }
        chosen.push(pick_pool(pool, &forbid, &mut state));
    }
    chosen
}

fn pick_pool(pool: &[ItemId], forbid: &[u64], state: &mut u64) -> ItemId {
    let open: Vec<ItemId> = pool.iter().copied().filter(|id| !forbid.contains(&id.0)).collect();
    let choices = if open.is_empty() { pool } else { open.as_slice() };
    *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    let n = u64::try_from(choices.len()).unwrap_or(1).max(1);
    choices[usize::try_from(*state % n).unwrap_or(0)]
}

fn source_in_for(duration: Tick, media: Tick, state: &mut u64) -> Tick {
    let room = media.0.saturating_sub(duration.0).max(0);
    if room == 0 {
        return Tick::ZERO;
    }
    *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    let span = u64::try_from(room).unwrap_or(u64::MAX).saturating_add(1).max(1);
    Tick(i64::try_from(*state % span).unwrap_or(0))
}

fn seed_param(p: &Value) -> Result<u64> {
    seed_of(p, CMD)
}

fn seed_of(p: &Value, cmd: &str) -> Result<u64> {
    match p.get("seed") {
        None => {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(1);
            Ok(u64::try_from(nanos).unwrap_or(u64::MAX))
        }
        Some(Value::Number(n)) => n.as_u64().ok_or_else(|| bad(cmd, "`seed` must be a non-negative integer")),
        Some(_) => Err(bad(cmd, "`seed` must be a non-negative integer")),
    }
}

/// Point one video clip at a different video file imported into the project.
fn randomize(s: &mut Session, p: &Value) -> Result<Value> {
    has_seq(s).map_err(|e| bad(RANDOMIZE, e))?;
    let clip = p.get("clip").and_then(Value::as_u64).map(ClipId).ok_or_else(|| bad(RANDOMIZE, "`clip` must be a clip id"))?;
    let seed = seed_of(p, RANDOMIZE)?;
    let (duration, current_item) = {
        let q = s.active_sequence().ok_or_else(|| bad(RANDOMIZE, "no sequence"))?;
        let (track, it) = q.find_item(clip).ok_or_else(|| bad(RANDOMIZE, "no such clip"))?;
        let tr = q.track(track).ok_or_else(|| bad(RANDOMIZE, "no such clip"))?;
        if tr.locked {
            return Err(bad(RANDOMIZE, "the clip's track is locked"));
        }
        if tr.kind != TrackKind::Video {
            return Err(bad(RANDOMIZE, "the clip is not on a video track"));
        }
        (it.duration, it.item)
    };
    let pool = imported_file_videos(s);
    let mut state = seed;
    let current = s.project.source_parent(current_item);
    let Some(item) = pick_other(&s.project, &pool, current, &mut state) else {
        return Err(bad(RANDOMIZE, "import another video to replace this clip"));
    };
    let Some(pi) = s.project.item(item) else { return Err(bad(RANDOMIZE, "no such item")) };
    let name = pi.name.clone();
    let label = pi.label;
    let color = pi.custom_label_color;
    let source_in = source_in_for(duration, pi.duration(), &mut state);
    s.edit_sequence("Randomize clip", |q, _, _| {
        let Some((_, it)) = q.find_item_mut(clip) else { return Err(bad(RANDOMIZE, "no such clip")) };
        it.item = item;
        it.name = name.clone();
        it.label = label;
        it.custom_label_color = color;
        it.source_in = source_in;
        it.speed = 1.0;
        it.reverse = false;
        it.frame_hold = None;
        Ok(())
    })?;
    Ok(json!({"clip": clip.0, "item": item.0, "name": name}))
}

#[cfg(test)]
mod tests {
    use super::{note_span, region_hits};

    #[test]
    fn region_stamp_note_span_is_the_note_under_the_pointer() {
        let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
        let step = filmcraft_time::ticks_per_thirty_second(120.0).unwrap();
        assert_eq!(note_span(beat / 2, "quarter", 120.0), Some((0, beat)));
        assert_eq!(note_span(beat + 1, "quarter", 120.0), Some((beat, beat * 2)));
        assert_eq!(note_span(0, "thirtySecond", 120.0), None);
        assert_eq!(note_span(0, "eighth", 120.0), None);
        assert_eq!(note_span(0, "bar", 120.0), Some((0, beat * 4)));
        assert_eq!(note_span(0, "bar", 120.0).map(|(a, b)| b - a), Some(step * 32));
        assert_eq!(note_span(beat * 4 - 1, "bar", 120.0), Some((beat * 4, beat * 8)), "one tick before a bar still snaps to that quarter");
        assert_eq!(note_span(beat / 2, "bar", 120.0), Some((0, beat * 4)), "halfway between quarters stays on the earlier one");
        assert_eq!(note_span(0, "bar4", 120.0).map(|(a, b)| b - a), Some(beat * 16));
        assert_eq!(note_span(0, "bar3", 120.0).map(|(a, b)| b - a), Some(beat * 12));
        assert_eq!(note_span(beat, "bar2", 120.0), Some((beat, beat * 9)));
        assert_eq!(note_span(0, "whole", 120.0), None);
    }

    #[test]
    fn region_stamp_hits_are_the_onsets_inside_the_stamp() {
        let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
        let step = filmcraft_time::ticks_per_thirty_second(120.0).unwrap();
        let hits = region_hits(&[beat + step, beat, beat * 2, beat + 3 * step], 0, 0, beat, beat, step);
        assert_eq!(hits, vec![step, 3 * step]);
        let shifted = region_hits(&[step], beat + 10, 10, beat, beat, step);
        assert_eq!(shifted, vec![step]);
    }
}
