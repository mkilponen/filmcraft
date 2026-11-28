//! Timeline tool: shuffle the footage inside the selected video clips.
//!
//! Each chosen clip keeps its place and its length, so the cuts stay where they are. Two clips
//! trade shots. More than two are dealt at random so that every shot leaves its cut. Pieces of
//! one source parent — the project item a razor cut keeps — are never placed next to each other.
//! One undo step, labelled "Shuffle Clips".

use std::collections::BTreeMap;

use filmcraft_project::{ClipId, ItemId, Label, Project, TimeInterpolation, TrackId, TrackItem, TrackKind};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, has_seq};
use crate::{Result, Session};

const CMD: &str = "timeline.shuffleClips";
/// A sliced Video generator row can hand over every piece of a song. The interactive tool uses the same limit.
const MAX_CLIPS: usize = 4_000;

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Shuffle Clips",
        menu: &[],
        shortcut: None,
        params: r#"{"clips":[id],"seed":u64?}"#,
        enabled: has_seq,
        run: shuffle,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }]
}

const UNASSIGNED: usize = usize::MAX;
const NODE_LIMIT: u32 = 20_000;

/// Where each slot reads from. Index `i` plays what was at `order[i]`.
///
/// `parents[i]` is the source parent of the shot that starts in slot `i`. `neighbors` are slots
/// that sit next to each other on a track. `blocked[i]` lists parents an unselected neighbour
/// forbids in that slot. Two shots trade. More than two is a derangement, and a neighbour pair
/// never receives the same parent. The same seed is stable. `None` when every deal would seat
/// one source beside itself.
pub fn order(parents: &[u64], neighbors: &[(usize, usize)], blocked: &[Vec<u64>], seed: u64) -> Option<Vec<usize>> {
    let n = parents.len();
    if n < 2 {
        return Some((0..n).collect());
    }
    let mut adj = vec![Vec::new(); n];
    for &(a, b) in neighbors {
        if a < n && b < n && a != b {
            adj[a].push(b);
            adj[b].push(a);
        }
    }
    let mut used = vec![false; n];
    let mut assign = vec![UNASSIGNED; n];
    let mut state = seed;
    let mut nodes = 0u32;
    // A short row is searched completely. Video generator, with hundreds of slices, uses the arrangement
    // below: the search would stop at its node limit before it found a deal.
    if n <= 16 && place(parents, &adj, blocked, &mut state, &mut nodes, &mut used, &mut assign) {
        return Some(assign);
    }
    arrange_deal(parents, &adj, blocked, seed)
}

/// Lay the shots so neighbouring slots get different parents, and nobody stays in place.
/// Works when the search above is too big: group by parent, spread those groups out, then
/// rotate each group so a shot does not land on its own slot.
fn arrange_deal(parents: &[u64], adj: &[Vec<usize>], blocked: &[Vec<u64>], seed: u64) -> Option<Vec<usize>> {
    let n = parents.len();
    let pattern = arrange_parents(parents, blocked)?;
    let mut shots: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    let mut slots_for: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (i, parent) in parents.iter().copied().enumerate() {
        shots.entry(parent).or_default().push(i);
    }
    for (i, parent) in pattern.iter().copied().enumerate() {
        slots_for.entry(parent).or_default().push(i);
    }
    let mut assign = vec![0usize; n];
    for (parent, shot_list) in &shots {
        let slot_list = slots_for.get(parent)?;
        if shot_list.len() != slot_list.len() {
            return None;
        }
        let k = shot_list.len();
        let rot = if k <= 1 { 0 } else { 1 + usize::try_from(seed % u64::try_from(k - 1).unwrap_or(1)).unwrap_or(0) };
        for i in 0..k {
            let shot = shot_list[i];
            let slot = slot_list[(i + rot) % k];
            if let Some(dest) = assign.get_mut(slot) {
                *dest = shot;
            }
        }
    }
    if assign.iter().enumerate().any(|(i, shot)| *shot == i) {
        repair_fixed(&mut assign, parents, adj, blocked);
    }
    let permutation = {
        let mut seen = vec![false; n];
        assign.iter().all(|shot| seen.get_mut(*shot).is_some_and(|flag| !std::mem::replace(flag, true)))
    };
    if !permutation || assign.iter().enumerate().any(|(i, shot)| *shot == i) || !separated(&assign, parents, adj, blocked) {
        return None;
    }
    Some(assign)
}

fn arrange_parents(parents: &[u64], blocked: &[Vec<u64>]) -> Option<Vec<u64>> {
    let mut counts: BTreeMap<u64, usize> = BTreeMap::new();
    for parent in parents {
        *counts.entry(*parent).or_default() += 1;
    }
    let mut out = Vec::with_capacity(parents.len());
    for slot in 0..parents.len() {
        let last = out.last().copied();
        let choice = counts
            .iter()
            .filter(|(parent, count)| **count > 0 && last != Some(**parent) && !blocked.get(slot).is_some_and(|ban| ban.contains(*parent)))
            .max_by_key(|(parent, count)| (**count, **parent))
            .map(|(parent, _)| *parent)?;
        *counts.get_mut(&choice)? -= 1;
        out.push(choice);
    }
    Some(out)
}

fn repair_fixed(assign: &mut [usize], parents: &[u64], adj: &[Vec<usize>], blocked: &[Vec<u64>]) {
    let n = assign.len();
    for _ in 0..n {
        let fixed: Vec<usize> = assign.iter().enumerate().filter(|(i, shot)| *shot == i).map(|(i, _)| i).collect();
        if fixed.is_empty() {
            return;
        }
        let mut swapped = false;
        for (pos, &a) in fixed.iter().enumerate() {
            let mut partners: Vec<usize> = fixed.iter().skip(pos + 1).copied().collect();
            partners.extend((0..n).filter(|b| *b != a));
            for b in partners {
                assign.swap(a, b);
                if separated(assign, parents, adj, blocked) && assign.get(a).copied() != Some(a) && assign.get(b).copied() != Some(b) {
                    swapped = true;
                    break;
                }
                assign.swap(a, b);
            }
            if swapped {
                break;
            }
        }
        if !swapped {
            return;
        }
    }
}

fn separated(assign: &[usize], parents: &[u64], adj: &[Vec<usize>], blocked: &[Vec<u64>]) -> bool {
    for (slot, &shot) in assign.iter().enumerate() {
        let Some(parent) = parents.get(shot).copied() else { return false };
        if blocked.get(slot).is_some_and(|ban| ban.contains(&parent)) {
            return false;
        }
        let Some(near) = adj.get(slot) else { continue };
        for &other in near {
            if other < slot {
                continue;
            }
            let Some(other_shot) = assign.get(other).copied() else { return false };
            if parents.get(other_shot).copied() == Some(parent) {
                return false;
            }
        }
    }
    true
}

fn place(parents: &[u64], adj: &[Vec<usize>], blocked: &[Vec<u64>], state: &mut u64, nodes: &mut u32, used: &mut [bool], assign: &mut [usize]) -> bool {
    if *nodes >= NODE_LIMIT {
        return false;
    }
    *nodes = nodes.saturating_add(1);
    let n = assign.len();
    let mut slot = None;
    let mut fewest = usize::MAX;
    for s in 0..n {
        if assign[s] != UNASSIGNED {
            continue;
        }
        let count = legal_shots(parents, adj, blocked, used, assign, s).len();
        if count < fewest {
            fewest = count;
            slot = Some(s);
        }
    }
    let Some(slot) = slot else { return true };
    if fewest == 0 {
        return false;
    }
    let mut choices = legal_shots(parents, adj, blocked, used, assign, slot);
    seeded_order(&mut choices, state);
    for shot in choices {
        let Some(flag) = used.get_mut(shot) else { continue };
        *flag = true;
        assign[slot] = shot;
        if place(parents, adj, blocked, state, nodes, used, assign) {
            return true;
        }
        if let Some(flag) = used.get_mut(shot) {
            *flag = false;
        }
        assign[slot] = UNASSIGNED;
    }
    false
}

fn legal_shots(parents: &[u64], adj: &[Vec<usize>], blocked: &[Vec<u64>], used: &[bool], assign: &[usize], slot: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for (shot, parent) in parents.iter().copied().enumerate() {
        if used.get(shot).copied().unwrap_or(true) || shot == slot {
            continue;
        }
        if blocked.get(slot).is_some_and(|list| list.contains(&parent)) {
            continue;
        }
        let beside = adj.get(slot).is_some_and(|near| {
            near.iter().any(|&other| assign.get(other).copied().is_some_and(|src| src != UNASSIGNED && parents.get(src).copied() == Some(parent)))
        });
        if !beside {
            out.push(shot);
        }
    }
    out
}

fn seeded_order(choices: &mut [usize], state: &mut u64) {
    if choices.len() < 2 {
        return;
    }
    for i in (1..choices.len()).rev() {
        *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let span = u64::try_from(i).unwrap_or(u64::MAX).saturating_add(1);
        let j = usize::try_from(*state % span).unwrap_or(0);
        if j < choices.len() {
            choices.swap(i, j);
        }
    }
}

/// Whether `timeline.shuffleClips` can deal these video clips. A region stamp asks first, so a
/// deal that would seat one source beside itself keeps the cuts instead of rolling them back.
pub(crate) fn separable(s: &Session, ids: &[ClipId], seed: u64) -> bool {
    if ids.len() < 2 || ids.len() > MAX_CLIPS {
        return false;
    }
    let mut seen = Vec::with_capacity(ids.len());
    for id in ids {
        if seen.contains(id) {
            return false;
        }
        seen.push(*id);
    }
    let Ok(prepared) = prepare(s, ids) else { return false };
    order(&prepared.parents, &prepared.neighbors, &prepared.blocked, seed).is_some()
}

struct Prepared {
    slots: Vec<Slot>,
    parents: Vec<u64>,
    neighbors: Vec<(usize, usize)>,
    blocked: Vec<Vec<u64>>,
}

fn prepare(s: &Session, ids: &[ClipId]) -> Result<Prepared> {
    let q = s.active_sequence().ok_or_else(|| bad(CMD, "no sequence"))?;
    let mut slots = Vec::with_capacity(ids.len());
    let mut track_clips = Vec::new();
    for track in &q.video_tracks {
        for it in &track.items {
            track_clips.push(TrackClip { track: track.id, id: it.id, start: it.start, item: it.item });
        }
    }
    for id in ids {
        let (track, it) = q.find_item(*id).ok_or_else(|| bad(CMD, format!("no clip {}", id.0)))?;
        let kind = q.track(track).map(|t| t.kind).unwrap_or(TrackKind::Video);
        if kind != TrackKind::Video {
            return Err(bad(CMD, "the clip shuffler shuffles video clips"));
        }
        slots.push(Slot { track, id: it.id, start: it.start, shot: Shot::from(it) });
    }
    slots.sort_by(|a, b| a.start.cmp(&b.start).then(a.track.cmp(&b.track)).then(a.id.cmp(&b.id)));
    let parents: Vec<u64> = slots.iter().map(|slot| s.project.source_parent(slot.shot.item).0).collect();
    let (neighbors, blocked) = adjacency(&slots, &track_clips, &s.project);
    Ok(Prepared { slots, parents, neighbors, blocked })
}

fn shuffle(s: &mut Session, p: &Value) -> Result<Value> {
    has_seq(s).map_err(|e| bad(CMD, e))?;
    let ids = clip_ids(p)?;
    let seed = seed_param(p)?;
    let Prepared { slots, parents, neighbors, blocked } = prepare(s, &ids)?;
    let Some(deal) = order(&parents, &neighbors, &blocked, seed) else {
        return Err(bad(CMD, "pieces of the same video would sit next to each other"));
    };
    if deal.iter().enumerate().all(|(i, src)| *src == i) {
        let clips: Vec<u64> = slots.iter().map(|s| s.id.0).collect();
        return Ok(json!({"clips": clips, "changed": false, "seed": seed}));
    }
    let shots: Vec<Shot> = slots.iter().map(|s| s.shot.clone()).collect();
    let clips: Vec<u64> = slots.iter().map(|s| s.id.0).collect();
    s.edit_sequence("Shuffle Clips", |q, _, _| {
        for (i, slot) in slots.iter().enumerate() {
            let Some(src) = deal.get(i).copied() else { continue };
            let Some(shot) = shots.get(src) else { continue };
            let Some((_, it)) = q.find_item_mut(slot.id) else {
                return Err(bad(CMD, format!("no clip {}", slot.id.0)));
            };
            shot.apply(it);
        }
        Ok(())
    })?;
    Ok(json!({"clips": clips, "changed": true, "seed": seed}))
}

struct Slot {
    track: TrackId,
    id: ClipId,
    start: Tick,
    shot: Shot,
}

struct TrackClip {
    track: TrackId,
    id: ClipId,
    start: Tick,
    item: ItemId,
}

/// Slots that follow each other on a track, and parents an unselected neighbour forbids.
fn adjacency(slots: &[Slot], clips: &[TrackClip], project: &Project) -> (Vec<(usize, usize)>, Vec<Vec<u64>>) {
    let mut neighbors = Vec::new();
    let mut blocked = vec![Vec::new(); slots.len()];
    let mut by_track: BTreeMap<TrackId, Vec<usize>> = BTreeMap::new();
    for (i, clip) in clips.iter().enumerate() {
        by_track.entry(clip.track).or_default().push(i);
    }
    for group in by_track.values_mut() {
        group.sort_by(|&a, &b| clips[a].start.cmp(&clips[b].start).then(clips[a].id.cmp(&clips[b].id)));
        for pair in group.windows(2) {
            let (left, right) = (pair[0], pair[1]);
            let li = slots.iter().position(|slot| slot.id == clips[left].id);
            let ri = slots.iter().position(|slot| slot.id == clips[right].id);
            match (li, ri) {
                (Some(i), Some(j)) => neighbors.push((i, j)),
                (Some(i), None) => blocked[i].push(project.source_parent(clips[right].item).0),
                (None, Some(j)) => blocked[j].push(project.source_parent(clips[left].item).0),
                (None, None) => {}
            }
        }
    }
    (neighbors, blocked)
}

#[derive(Clone)]
struct Shot {
    item: ItemId,
    name: String,
    label: Label,
    custom_label_color: Option<filmcraft_project::HexColor>,
    source_in: Tick,
    speed: f64,
    reverse: bool,
    frame_hold: Option<Tick>,
    source_channels: Vec<u16>,
    maintain_pitch: bool,
    time_interpolation: TimeInterpolation,
    multicam: Option<filmcraft_project::MulticamSel>,
}

impl Shot {
    fn from(it: &TrackItem) -> Self {
        Shot {
            item: it.item,
            name: it.name.clone(),
            label: it.label,
            custom_label_color: it.custom_label_color,
            source_in: it.source_in,
            speed: it.speed,
            reverse: it.reverse,
            frame_hold: it.frame_hold,
            source_channels: it.source_channels.clone(),
            maintain_pitch: it.maintain_pitch,
            time_interpolation: it.time_interpolation,
            multicam: it.multicam,
        }
    }

    fn apply(&self, it: &mut TrackItem) {
        it.item = self.item;
        it.name = self.name.clone();
        it.label = self.label;
        it.custom_label_color = self.custom_label_color;
        it.source_in = self.source_in;
        it.speed = self.speed;
        it.reverse = self.reverse;
        it.frame_hold = self.frame_hold;
        it.source_channels = self.source_channels.clone();
        it.maintain_pitch = self.maintain_pitch;
        it.time_interpolation = self.time_interpolation;
        it.multicam = self.multicam;
    }
}

fn clip_ids(p: &Value) -> Result<Vec<ClipId>> {
    let arr = p.get("clips").and_then(Value::as_array).ok_or_else(|| bad(CMD, "`clips` must be a list of clip ids"))?;
    if arr.len() < 2 || arr.len() > MAX_CLIPS {
        return Err(bad(CMD, format!("shuffle needs 2 to {MAX_CLIPS} clips")));
    }
    let mut ids = Vec::with_capacity(arr.len());
    for v in arr {
        let id = v.as_u64().ok_or_else(|| bad(CMD, "`clips` must be a list of clip ids"))?;
        if ids.contains(&id) {
            return Err(bad(CMD, "a clip can be shuffled once"));
        }
        ids.push(id);
    }
    Ok(ids.into_iter().map(ClipId).collect())
}

#[cfg(test)]
mod tests {
    use super::order;

    fn line(n: usize) -> Vec<(usize, usize)> {
        (1..n).map(|i| (i - 1, i)).collect()
    }

    #[test]
    fn two_clips_trade_and_a_longer_deal_moves_every_clip() {
        let none = vec![Vec::new(); 2];
        assert_eq!(order(&[1, 2], &[(0, 1)], &none, 0), Some(vec![1, 0]));
        assert_eq!(order(&[7, 7], &[], &none, u64::MAX), Some(vec![1, 0]), "apart, the same source can trade");
        assert_eq!(order(&[7, 7], &[(0, 1)], &none, 0), None, "two pieces of one video already sit together");
        for n in 3..9 {
            let parents: Vec<u64> = (0..n as u64).collect();
            let blocked = vec![Vec::new(); n];
            for seed in 0..32 {
                let deal = order(&parents, &line(n), &blocked, seed).unwrap_or_else(|| panic!("n={n} seed={seed}"));
                let mut sorted = deal.clone();
                sorted.sort_unstable();
                assert_eq!(sorted, (0..n).collect::<Vec<_>>(), "seed {seed} is a permutation");
                assert!(deal.iter().enumerate().all(|(i, src)| *src != i), "n={n} seed={seed} left a clip in place: {deal:?}");
            }
        }
    }

    #[test]
    fn pieces_of_one_source_are_not_placed_beside_each_other() {
        let parents = [1, 1, 1, 2, 3];
        let blocked = vec![Vec::new(); 5];
        assert_eq!(order(&[1, 1, 1], &line(3), &vec![Vec::new(); 3], 0), None);
        for seed in 0..16 {
            let deal = order(&parents, &line(5), &blocked, seed).unwrap_or_else(|| panic!("seed {seed}"));
            let seated: Vec<u64> = deal.iter().map(|&src| parents[src]).collect();
            assert!(seated.windows(2).all(|w| w[0] != w[1]), "seed {seed} seated {seated:?}");
            assert!(deal.iter().enumerate().all(|(i, src)| *src != i), "seed {seed} left a clip in place");
            assert_eq!(seated.iter().filter(|p| **p == 1).count(), 3);
        }
    }

    #[test]
    fn four_sliced_videos_can_be_dealt() {
        for (copies, seeds) in [(4usize, 0..32u64), (8, 0..16)] {
            let parents: Vec<u64> = (0..4).flat_map(|p| std::iter::repeat(p).take(copies)).collect();
            let n = parents.len();
            let blocked = vec![Vec::new(); n];
            for seed in seeds {
                let deal = order(&parents, &line(n), &blocked, seed).unwrap_or_else(|| panic!("{copies} copies seed {seed}"));
                let seated: Vec<u64> = deal.iter().map(|&src| parents[src]).collect();
                assert!(seated.windows(2).all(|w| w[0] != w[1]), "{copies} copies seed {seed} seated {seated:?}");
                assert!(deal.iter().enumerate().all(|(i, src)| *src != i), "{copies} copies seed {seed} left a clip in place: {deal:?}");
            }
        }
    }

    #[test]
    fn a_long_row_of_three_sources_keeps_them_apart() {
        let n = 90;
        let parents: Vec<u64> = (0..n as u64).map(|i| i % 3).collect();
        let blocked = vec![Vec::new(); n];
        let deal = order(&parents, &line(n), &blocked, 1).expect("three sources can be separated");
        let seated: Vec<u64> = deal.iter().map(|&src| parents[src]).collect();
        assert!(seated.windows(2).all(|w| w[0] != w[1]), "{seated:?}");
        assert!(deal.iter().enumerate().all(|(i, src)| *src != i));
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
