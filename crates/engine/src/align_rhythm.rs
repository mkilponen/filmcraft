//! Timeline ▸ Align to Rhythm. Reads the song on the timeline again and moves each video cut
//! onto that rhythm. A hit within a bar wins. Anything farther away lands on a quarter note, so a
//! stamp that drifted off the groove comes back without jumping across the song. The audio clip
//! stays where it is. One undo, labelled "Align to Rhythm".

use filmcraft_project::{ClipId, ItemId, TrackKind};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, has_seq};
use crate::{Result, Session};

const CMD: &str = "timeline.alignToRhythm";

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Align to Rhythm",
        menu: &[],
        shortcut: None,
        params: "{}",
        enabled: has_seq,
        run: align,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }]
}

fn align(s: &mut Session, _p: &Value) -> Result<Value> {
    has_seq(s).map_err(|e| bad(CMD, e))?;
    let bpm = s.active_sequence().and_then(|q| q.settings.tempo_bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let quarter = filmcraft_time::ticks_per_beat(bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let step = filmcraft_time::ticks_per_thirty_second(bpm).ok_or_else(|| bad(CMD, "set a timeline tempo first"))?;
    let frame = s.sequence_rate().frame_duration().0.max(1);
    let bar = quarter.saturating_mul(4);
    let song = s.active_sequence().and_then(song).ok_or_else(|| bad(CMD, "put the song on the timeline first"))?;
    let file_hits = crate::video_generator::thirty_second_hits(s, song.item, bpm, step).map_err(|e| bad(CMD, plain(&e)))?;
    let origin = song.start.saturating_sub(song.source_in);
    let hits: Vec<i64> = file_hits.iter().filter_map(|hit| origin.checked_add(*hit)).filter(|tick| *tick >= song.start && *tick <= song.end).collect();
    let span = video_span(s).unwrap_or((song.start, song.end));
    let from = span.0.min(song.start);
    let to = span.1.max(song.end);
    let quarters = quarter_grid(from, to, quarter);
    let plan = plan_tracks(s, &hits, &quarters, bar, frame);
    let moved = plan.iter().filter(|clip| clip.changed).count();
    if moved == 0 {
        return Ok(json!({"moved": 0, "audio": song.item.0}));
    }
    s.edit_sequence("Align to Rhythm", |q, _, _| {
        for clip in &plan {
            let Some((_, it)) = q.find_item_mut(clip.id) else { continue };
            it.start = Tick(clip.start);
            it.duration = Tick(clip.duration);
            it.source_in = Tick(clip.source_in);
        }
        for track in &mut q.video_tracks {
            for tr in &mut track.transitions {
                if tr.align != filmcraft_project::TransitionAlign::CenterAtCut {
                    continue;
                }
                let (Some(from), Some(to)) = (tr.from, tr.to) else { continue };
                let left = track.items.iter().find(|it| it.id == from);
                let right = track.items.iter().find(|it| it.id == to);
                let (Some(left), Some(right)) = (left, right) else { continue };
                if left.end() == right.start {
                    tr.start = right.start - tr.duration.mul_ratio(1, 2);
                }
            }
        }
        Ok(())
    })?;
    Ok(json!({"moved": moved, "audio": song.item.0}))
}

struct Song {
    item: ItemId,
    start: i64,
    end: i64,
    source_in: i64,
}

struct Planned {
    id: ClipId,
    start: i64,
    duration: i64,
    source_in: i64,
    changed: bool,
}

fn song(q: &filmcraft_project::Sequence) -> Option<Song> {
    let mut best: Option<Song> = None;
    for track in &q.audio_tracks {
        for it in &track.items {
            let straight = !it.reverse && it.speed.is_finite() && (it.speed - 1.0).abs() < 1e-6;
            if !straight || it.duration.0 <= 0 {
                continue;
            }
            let candidate = Song { item: it.item, start: it.start.0, end: it.end().0, source_in: it.source_in.0 };
            let replace = best.as_ref().is_none_or(|have| candidate.end.saturating_sub(candidate.start) > have.end.saturating_sub(have.start));
            if replace {
                best = Some(candidate);
            }
        }
    }
    best
}

fn video_span(s: &Session) -> Option<(i64, i64)> {
    let q = s.active_sequence()?;
    let mut span: Option<(i64, i64)> = None;
    for track in &q.video_tracks {
        if track.locked {
            continue;
        }
        for it in &track.items {
            let end = it.end().0;
            span = Some(match span {
                None => (it.start.0, end),
                Some((a, b)) => (a.min(it.start.0), b.max(end)),
            });
        }
    }
    span
}

fn plan_tracks(s: &Session, hits: &[i64], quarters: &[i64], bar: i64, frame: i64) -> Vec<Planned> {
    let Some(q) = s.active_sequence() else { return Vec::new() };
    let mut planned = Vec::new();
    for track in &q.video_tracks {
        if track.locked || track.kind != TrackKind::Video {
            continue;
        }
        let mut clips: Vec<_> = track.items.iter().collect();
        clips.sort_by(|a, b| a.start.cmp(&b.start).then(a.id.cmp(&b.id)));
        let mut bounds = Vec::new();
        for it in &clips {
            bounds.push(it.start.0);
            bounds.push(it.end().0);
        }
        bounds.sort_unstable();
        bounds.dedup();
        let snapped = snap_boundaries(&bounds, hits, quarters, bar, frame);
        for it in clips {
            let start = mapped(&bounds, &snapped, it.start.0);
            let end = mapped(&bounds, &snapped, it.end().0).max(start.saturating_add(frame));
            let mut duration = end.saturating_sub(start).max(frame);
            let straight = !it.reverse && it.speed.is_finite() && (it.speed - 1.0).abs() < 1e-6;
            let delta = start.saturating_sub(it.start.0);
            let mut source_in = if straight { it.source_in.0.saturating_add(delta).max(0) } else { it.source_in.0 };
            if let Some(media) = s.project.item(it.item).map(|item| item.duration().0)
                && media > 0
            {
                if source_in >= media {
                    source_in = media.saturating_sub(frame).max(0);
                }
                let room = media.saturating_sub(source_in).max(frame);
                if duration > room {
                    duration = room;
                }
            }
            let changed = start != it.start.0 || duration != it.duration.0 || source_in != it.source_in.0;
            planned.push(Planned { id: it.id, start, duration, source_in, changed });
        }
    }
    planned
}

fn mapped(bounds: &[i64], snapped: &[i64], time: i64) -> i64 {
    bounds.iter().position(|t| *t == time).and_then(|i| snapped.get(i)).copied().unwrap_or(time)
}

/// Each boundary moves to the nearest hit when that hit is within a bar, and otherwise to the
/// nearest quarter. Ties stay on the earlier point. The results stay in order, at least `frame`
/// apart.
fn snap_boundaries(times: &[i64], hits: &[i64], quarters: &[i64], bar: i64, frame: i64) -> Vec<i64> {
    let frame = frame.max(1);
    let mut out = Vec::with_capacity(times.len());
    let mut prev = i64::MIN / 4;
    for time in times {
        let mut target = choose_target(*time, hits, quarters, bar);
        if target <= prev {
            target = next_after(hits, quarters, prev, frame);
        }
        out.push(target);
        prev = target;
    }
    out
}

fn choose_target(time: i64, hits: &[i64], quarters: &[i64], bar: i64) -> i64 {
    if hits.is_empty() {
        return nearest(quarters, time);
    }
    let hit = nearest(hits, time);
    if (hit - time).saturating_abs() <= bar.max(0) { hit } else { nearest(quarters, time) }
}

fn next_after(hits: &[i64], quarters: &[i64], prev: i64, frame: i64) -> i64 {
    let hit = hits.iter().copied().find(|tick| *tick > prev);
    let quarter = quarters.iter().copied().find(|tick| *tick > prev);
    match (hit, quarter) {
        (Some(hit), Some(quarter)) => hit.min(quarter),
        (Some(hit), None) => hit,
        (None, Some(quarter)) => quarter,
        (None, None) => prev.saturating_add(frame),
    }
}

fn nearest(grid: &[i64], time: i64) -> i64 {
    let mut best_tick = time;
    let mut best_dist = i64::MAX;
    let mut any = false;
    for tick in grid {
        let dist = (tick - time).saturating_abs();
        if !any || dist < best_dist || (dist == best_dist && *tick < best_tick) {
            best_tick = *tick;
            best_dist = dist;
            any = true;
        }
    }
    if any { best_tick } else { time }
}

fn quarter_grid(start: i64, end: i64, quarter: i64) -> Vec<i64> {
    let quarter = quarter.max(1);
    let mut tick = start.div_euclid(quarter).saturating_mul(quarter);
    let last = end.div_euclid(quarter).saturating_mul(quarter).saturating_add(quarter);
    let mut grid = Vec::new();
    while tick <= last && grid.len() < 20_000 {
        grid.push(tick);
        tick = tick.saturating_add(quarter);
    }
    grid
}

fn plain(err: &crate::EngineError) -> String {
    let text = err.to_string();
    text.split_once(": ").map(|(_, rest)| rest.to_string()).unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::snap_boundaries;

    #[test]
    fn a_cut_near_a_hit_moves_onto_it_and_a_far_cut_stays_on_a_quarter() {
        let quarter = 8i64;
        let bar = quarter * 4;
        let hits = [quarter];
        let quarters: Vec<i64> = (0..8).map(|i| i * quarter).collect();
        let snapped = snap_boundaries(&[1, quarter * 6], &hits, &quarters, bar, 1);
        assert_eq!(snapped[0], quarter, "one tick off the hit lands on the hit");
        assert_eq!(snapped[1], quarter * 6, "six quarters away stays on its quarter, not the hit");
    }
}
