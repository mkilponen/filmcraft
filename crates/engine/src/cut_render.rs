//! Clip ▸ Cut 10s and Render…
//!
//! The selected clip is divided into 10-second pieces, plus a shorter last piece when the length
//! is not a multiple of 10 seconds. Each piece is rendered into a folder the caller chooses.
//! The sequence on the timeline is not edited: the pieces exist only in the export.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use filmcraft_export::ExportSettings;
use filmcraft_export::presets::DEFAULT_PRESET;
use filmcraft_project::{ClipId, ItemId, Project, Sequence, TrackItem, TrackKind};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, bool_p, has_selection, str_p};
use crate::{EngineError, Result, Session};

const CMD: &str = "clip.cutAndRender";
/// Ten seconds, in ticks.
const SEGMENT: i64 = 10 * TICKS_PER_SECOND;
const MAX_CLIPS: usize = 1_000;
const MAX_SEGMENTS: usize = 10_000;
const MAX_PATH: usize = 4_096;
const AUDIO_PRESET: &str = "Waveform Audio 48 kHz 16-bit";

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Cut 10s and Render…",
        menu: &["Clip"],
        shortcut: None,
        params: r#"{"folder":str?,"clips":[id]?,"wait":bool=false}"#,
        enabled: has_selection,
        run: cut_and_render,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }]
}

/// How many files a confirm dialog would render, before any export starts.
pub struct CutPreview {
    pub clips: usize,
    pub files: usize,
    /// Duration of each file, in ticks, in render order.
    pub durations: Vec<i64>,
}

/// The pieces `clips` would become. Does not render and does not edit the project.
pub fn preview(s: &Session, clips: &[u64]) -> Result<CutPreview> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let shots = group(seq, &clips.iter().copied().map(ClipId).collect::<Vec<_>>())?;
    let mut durations = Vec::new();
    for shot in &shots {
        for range in segments(shot.start, shot.end, seq.settings.frame_rate)? {
            durations.push(range.duration.0);
        }
    }
    Ok(CutPreview { clips: shots.len(), files: durations.len(), durations })
}

fn cut_and_render(s: &mut Session, p: &Value) -> Result<Value> {
    let folder = folder_param(p)?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let rate = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?.settings.frame_rate;
    let shots = {
        let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
        group(seq, &clip_ids(s, p)?)?
    };
    let mut stems = BTreeSet::new();
    let mut queued: Vec<(ClipId, String, TimeRange)> = Vec::new();
    for shot in &shots {
        let ranges = segments(shot.start, shot.end, rate)?;
        let stem = unique_stem(&mut stems, &shot.name, shot.primary.0);
        let ext = extension(s, shot.video)?;
        for (i, range) in ranges.into_iter().enumerate() {
            let n = i.saturating_add(1);
            let file = format!("{stem}_{n:02}.{ext}");
            let path = Path::new(&folder).join(file).to_string_lossy().to_string();
            if path.len() > MAX_PATH || path.contains('\0') {
                return Err(bad(CMD, "the output path is too long"));
            }
            queued.push((shot.primary, path, range));
        }
    }
    if queued.len() > MAX_SEGMENTS {
        return Err(bad(CMD, "too many pieces to render"));
    }
    let mut added = Vec::new();
    let mut files = Vec::new();
    for shot in &shots {
        let project = Arc::new(isolate(&s.project, seq_id, &shot.keep)?);
        let (preset_name, base) = preset(s, shot.video)?;
        let label = shot.name.clone();
        for (primary, path, range) in queued.iter().filter(|(primary, ..)| *primary == shot.primary) {
            let mut settings = base.clone();
            settings.range = Some(*range);
            settings.path = path.clone();
            let id = crate::export_tools::push_ready(s, project.clone(), seq_id, label.clone(), preset_name.to_string(), settings)?;
            added.push(id);
            files.push(json!({
                "clip": primary.0,
                "path": path,
                "start": range.start.0,
                "duration": range.duration.0,
                "queue": id,
            }));
        }
    }
    let wait = bool_p(p, "wait").unwrap_or(false);
    if !added.is_empty() {
        s.export_queue.running = true;
        crate::export_tools::pump_queue(s, wait);
    }
    Ok(json!({"folder": folder, "files": files, "added": added}))
}

fn clip_ids(s: &Session, p: &Value) -> Result<Vec<ClipId>> {
    let ids = match p.get("clips") {
        None => s.state.selection.clone(),
        Some(v) => {
            let arr = v.as_array().ok_or_else(|| bad(CMD, "`clips` must be an array of clip ids"))?;
            if arr.is_empty() {
                return Err(bad(CMD, "`clips` must name at least one clip"));
            }
            if arr.len() > MAX_CLIPS {
                return Err(bad(CMD, "too many clips"));
            }
            arr.iter().map(|v| v.as_u64().map(ClipId).ok_or_else(|| bad(CMD, "`clips` elements must be integer clip ids"))).collect::<Result<Vec<_>>>()?
        }
    };
    if ids.len() > MAX_CLIPS {
        return Err(bad(CMD, "too many clips"));
    }
    Ok(ids)
}

fn folder_param(p: &Value) -> Result<String> {
    let raw = str_p(p, "folder").ok_or_else(|| bad(CMD, "need `folder`"))?;
    if raw.len() > MAX_PATH || raw.contains('\0') {
        return Err(bad(CMD, "choose a folder"));
    }
    let folder = crate::export_tools::expand_home(raw.trim());
    if folder.is_empty() || folder.len() > MAX_PATH || folder.contains('\0') {
        return Err(bad(CMD, "choose a folder"));
    }
    match std::fs::metadata(&folder) {
        Ok(meta) if !meta.is_dir() => return Err(bad(CMD, "that path is not a folder")),
        Ok(_) | Err(_) => {}
    }
    Ok(folder)
}

struct Shot {
    primary: ClipId,
    name: String,
    keep: Vec<ClipId>,
    start: Tick,
    end: Tick,
    video: bool,
}

/// One render per linked picture-and-sound group. Partners of a selected clip are included so the
/// file has both, and a pair selected twice is rendered once.
fn group(seq: &Sequence, selected: &[ClipId]) -> Result<Vec<Shot>> {
    let mut claimed = BTreeSet::new();
    let mut shots = Vec::new();
    for id in selected {
        if !claimed.insert(*id) {
            continue;
        }
        let Some((_, item)) = seq.find_item(*id) else {
            claimed.remove(id);
            continue;
        };
        let mut keep = vec![*id];
        if let Some(link) = item.link {
            for track in seq.all_tracks() {
                for it in &track.items {
                    if it.link == Some(link) && claimed.insert(it.id) {
                        keep.push(it.id);
                    }
                }
            }
        }
        let shot = shot_of(seq, *id, item, keep)?;
        shots.push(shot);
        if shots.len() > MAX_CLIPS {
            return Err(bad(CMD, "too many clips"));
        }
    }
    if shots.is_empty() {
        return Err(bad(CMD, "select a clip"));
    }
    Ok(shots)
}

fn shot_of(seq: &Sequence, primary: ClipId, item: &TrackItem, keep: Vec<ClipId>) -> Result<Shot> {
    let mut start = Tick(i64::MAX);
    let mut end = Tick(i64::MIN);
    let mut video = false;
    let mut name = item.name.clone();
    for id in &keep {
        let Some((track, it)) = seq.find_item(*id) else {
            continue;
        };
        if it.start.0 < 0 || it.duration.0 <= 0 {
            return Err(bad(CMD, "the clip has no duration"));
        }
        let it_end = it.start.0.checked_add(it.duration.0).filter(|n| *n > it.start.0).ok_or_else(|| bad(CMD, "the clip duration overflows"))?;
        if it.start < start {
            start = it.start;
        }
        if Tick(it_end) > end {
            end = Tick(it_end);
        }
        if seq.track(track).is_some_and(|t| t.kind == TrackKind::Video) {
            video = true;
            if !it.name.is_empty() {
                name = it.name.clone();
            }
        }
    }
    if start.0 < 0 || end <= start {
        return Err(bad(CMD, "the clip has no duration"));
    }
    Ok(Shot { primary, name, keep, start, end, video })
}

/// `[start, end)` split into 10-second pieces. The last piece is whatever remains, including the
/// whole clip when it is shorter than 10 seconds. Interior cuts land on a frame.
pub(crate) fn segments(start: Tick, end: Tick, rate: FrameRate) -> Result<Vec<TimeRange>> {
    if start.0 < 0 || end <= start {
        return Err(bad(CMD, "the clip has no duration"));
    }
    let rate = rate.sane();
    let mut cursor = start;
    let mut out = Vec::new();
    while cursor < end {
        if out.len() >= MAX_SEGMENTS {
            return Err(bad(CMD, "the clip is too long to cut into 10 second pieces"));
        }
        let next = next_cut(cursor, end, rate)?;
        if next <= cursor || next > end {
            return Err(bad(CMD, "the clip could not be cut"));
        }
        let duration = next.0.checked_sub(cursor.0).filter(|n| *n > 0).ok_or_else(|| bad(CMD, "the clip could not be cut"))?;
        out.push(TimeRange::new(cursor, Tick(duration)));
        cursor = next;
    }
    if out.is_empty() {
        return Err(bad(CMD, "the clip has no duration"));
    }
    Ok(out)
}

fn next_cut(cursor: Tick, end: Tick, rate: FrameRate) -> Result<Tick> {
    let Some(raw) = cursor.0.checked_add(SEGMENT) else {
        return Ok(end);
    };
    if raw >= end.0 {
        return Ok(end);
    }
    let frame = rate.frame_at(Tick(raw));
    let snapped = rate.tick_of(frame);
    if snapped > cursor && snapped.0 <= raw && snapped < end {
        return Ok(snapped);
    }
    if let Some(step) = frame.checked_add(1) {
        let advanced = rate.tick_of(step);
        if advanced > cursor && advanced < end {
            return Ok(advanced);
        }
    }
    let frame_dur = rate.frame_duration();
    if frame_dur.0 <= 0 {
        return Err(bad(CMD, "the sequence frame rate is not usable"));
    }
    match cursor.0.checked_add(frame_dur.0) {
        Some(n) if n < end.0 && Tick(n) > cursor => Ok(Tick(n)),
        _ => Ok(end),
    }
}

/// A project whose sequence holds only `keep`. The caller's project is not modified.
fn isolate(project: &Project, seq: ItemId, keep: &[ClipId]) -> Result<Project> {
    let keep: BTreeSet<ClipId> = keep.iter().copied().collect();
    let mut project = project.clone();
    let q = project.sequence_mut(seq).ok_or(EngineError::NoSequence)?;
    for track in q.all_tracks_mut() {
        track.items.retain(|it| keep.contains(&it.id));
        track.transitions.retain(|tr| {
            let from_ok = tr.from.is_none_or(|id| keep.contains(&id));
            let to_ok = tr.to.is_none_or(|id| keep.contains(&id));
            let touches = tr.from.is_some_and(|id| keep.contains(&id)) || tr.to.is_some_and(|id| keep.contains(&id));
            from_ok && to_ok && touches
        });
    }
    Ok(project)
}

fn preset(s: &Session, video: bool) -> Result<(&'static str, ExportSettings)> {
    let name = if video { DEFAULT_PRESET } else { AUDIO_PRESET };
    let found = s.export_presets.find(name).ok_or_else(|| bad(CMD, format!("export preset `{name}` is not available")))?;
    Ok((name, found.settings))
}

fn extension(s: &Session, video: bool) -> Result<&'static str> {
    Ok(preset(s, video)?.1.extension())
}

fn unique_stem(used: &mut BTreeSet<String>, name: &str, clip: u64) -> String {
    let base = crate::export_tools::file_safe(name);
    if used.insert(base.clone()) {
        return base;
    }
    let with_id = format!("{base}_{clip}");
    if used.insert(with_id.clone()) {
        return with_id;
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{with_id}_{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n = n.saturating_add(1);
        if n == u32::MAX {
            return format!("{with_id}_{clip}_{n}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
    use serde_json::json;

    use super::{SEGMENT, segments};
    use crate::Session;

    fn demo() -> Session {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        s
    }

    fn item_ids(project: &filmcraft_project::Project, seq: filmcraft_project::ItemId) -> Vec<u64> {
        let mut ids: Vec<u64> = project.sequence(seq).unwrap().all_tracks().flat_map(|t| t.items.iter().map(|it| it.id.0)).collect();
        ids.sort_unstable();
        ids
    }

    struct Stop(Session);

    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = self.0.execute("export.queue.cancel", json!({"wait": true}));
        }
    }

    /// Removed after [`Stop`], so a render thread is cancelled before the folder goes away.
    struct Tmp(std::path::PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn ten_second_pieces_cover_the_span_and_leave_the_remainder() {
        let parts = segments(Tick::ZERO, Tick(25 * TICKS_PER_SECOND), FrameRate::FPS_24).unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].duration, Tick(SEGMENT));
        assert_eq!(parts[1].start, Tick(SEGMENT));
        assert_eq!(parts[1].duration, Tick(SEGMENT));
        assert_eq!(parts[2].duration, Tick(5 * TICKS_PER_SECOND));
        assert_eq!(parts[2].end(), Tick(25 * TICKS_PER_SECOND));
    }

    #[test]
    fn a_short_clip_is_one_leftover_piece() {
        let start = Tick(100);
        let parts = segments(start, Tick(start.0 + 3 * TICKS_PER_SECOND), FrameRate::FPS_24).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].start, start);
        assert_eq!(parts[0].duration, Tick(3 * TICKS_PER_SECOND));
    }

    #[test]
    fn an_exact_multiple_has_no_extra_piece() {
        let parts = segments(Tick::ZERO, Tick(20 * TICKS_PER_SECOND), FrameRate::FPS_25).unwrap();
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(|p| p.duration.0 == SEGMENT));
        assert_eq!(parts[1].end(), Tick(20 * TICKS_PER_SECOND));
    }

    #[test]
    fn ntsc_cuts_stay_on_frames_and_abut() {
        let rate = FrameRate::FPS_23_976;
        let start = rate.tick_of(10);
        let end = Tick(start.0 + 25 * TICKS_PER_SECOND);
        let parts = segments(start, end, rate).unwrap();
        assert!(parts.len() >= 3, "{:?}", parts.len());
        let mut cursor = start;
        for (i, part) in parts.iter().enumerate() {
            assert_eq!(part.start, cursor, "{i}");
            assert!(part.duration.0 > 0);
            assert!(part.duration.0 <= SEGMENT, "{i} lasts {} ticks", part.duration.0);
            if part.end() < end {
                assert_eq!(rate.tick_of(rate.frame_at(part.end())), part.end(), "cut {i} is on a frame");
            }
            cursor = part.end();
        }
        assert_eq!(cursor, end);
    }

    #[test]
    fn an_empty_span_is_rejected() {
        assert!(segments(Tick(5), Tick(5), FrameRate::FPS_24).is_err());
        assert!(segments(Tick(5), Tick(4), FrameRate::FPS_24).is_err());
    }

    #[test]
    fn rendering_pieces_leaves_the_timeline_clip_whole() {
        let mut s = demo();
        let seq = s.state.active_sequence.unwrap();
        let video = s.project.sequence(seq).unwrap().video_tracks[0].items[1].clone();
        let audio =
            s.project.sequence(seq).unwrap().all_tracks().flat_map(|t| t.items.iter()).find(|it| it.link == video.link && it.id != video.id).unwrap().id;
        let overlay = s.project.sequence(seq).unwrap().video_tracks[1].items[0].id;
        {
            let it = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().find_item_mut(video.id).unwrap().1;
            it.duration = Tick(25 * TICKS_PER_SECOND);
        }
        let video = s.project.sequence(seq).unwrap().find_item(video.id).unwrap().1.clone();
        s.state.selection = vec![video.id];
        let before_ids = item_ids(&s.project, seq);
        let before_project = serde_json::to_string(&*s.project).unwrap();
        let before_ptr = Arc::as_ptr(&s.project);
        let undo = s.history.undo.len();
        let revision = s.revision;
        let dir = std::env::temp_dir().join(format!("fc-cut-render-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _tmp = Tmp(dir.clone());
        let r = s.execute(super::CMD, json!({"folder": dir.to_string_lossy(), "clips": [video.id.0]})).unwrap();
        let mut s = Stop(s);
        let s = &mut s.0;
        assert_eq!(Arc::as_ptr(&s.project), before_ptr, "the open project was replaced");
        assert_eq!(serde_json::to_string(&*s.project).unwrap(), before_project);
        assert_eq!(item_ids(&s.project, seq), before_ids);
        assert_eq!(s.project.sequence(seq).unwrap().find_item(video.id).unwrap().1.duration, Tick(25 * TICKS_PER_SECOND));
        assert_eq!(s.history.undo.len(), undo);
        assert_eq!(s.revision, revision);
        assert_eq!(s.state.selection, vec![video.id]);
        let files = r["files"].as_array().unwrap();
        assert!(files.len() >= 3, "{r}");
        let mut cursor = video.start;
        for file in files {
            assert_eq!(file["clip"], json!(video.id.0));
            assert_eq!(file["start"], json!(cursor.0));
            let duration = file["duration"].as_i64().unwrap();
            assert!(duration > 0 && duration <= SEGMENT, "{duration}");
            let path = file["path"].as_str().unwrap();
            assert!(path.starts_with(&dir.to_string_lossy().to_string()), "{path}");
            assert!(path.ends_with(".mp4"), "{path}");
            cursor = Tick(cursor.0 + duration);
        }
        assert_eq!(cursor, video.end());
        assert_eq!(s.export_queue.items.len(), files.len());
        let mut kept = vec![audio.0, video.id.0];
        kept.sort_unstable();
        for item in &s.export_queue.items {
            let ids = item_ids(&item.project, seq);
            assert_eq!(ids, kept, "the render is the clip and its linked sound, not the rest of the timeline");
            assert!(!ids.contains(&overlay.0));
        }
        assert!(item_ids(&s.project, seq).contains(&overlay.0));
    }

    #[test]
    fn two_selected_clips_render_apart_and_stay_on_the_timeline() {
        let mut s = demo();
        let seq = s.state.active_sequence.unwrap();
        let a = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
        let b = s.project.sequence(seq).unwrap().video_tracks[0].items[1].id;
        let before = item_ids(&s.project, seq);
        s.state.selection = vec![a, b];
        let dir = std::env::temp_dir().join(format!("fc-cut-render-two-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _tmp = Tmp(dir.clone());
        let r = s.execute(super::CMD, json!({"folder": dir})).unwrap();
        let mut s = Stop(s);
        let s = &mut s.0;
        assert_eq!(item_ids(&s.project, seq), before);
        let files = r["files"].as_array().unwrap();
        assert_eq!(files.len(), 2, "{r}");
        assert_ne!(files[0]["clip"], files[1]["clip"]);
        assert_ne!(files[0]["path"], files[1]["path"]);
    }

    #[test]
    fn bad_parameters_do_not_panic_or_change_the_timeline() {
        let mut s = demo();
        let seq = s.state.active_sequence.unwrap();
        let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
        s.state.selection = vec![clip];
        let before = serde_json::to_string(&*s.project).unwrap();
        let ptr = Arc::as_ptr(&s.project);
        let file = std::env::temp_dir().join(format!("fc-cut-render-file-{}", std::process::id()));
        std::fs::write(&file, b"x").unwrap();
        let cases = [
            json!({}),
            json!({"folder": ""}),
            json!({"folder": "   "}),
            json!({"folder": file.to_string_lossy(), "clips": [clip.0]}),
            json!({"folder": "out", "clips": "nope"}),
            json!({"folder": "out", "clips": []}),
            json!({"folder": "out", "clips": [1, "x"]}),
            json!({"folder": "out", "clips": [u64::MAX]}),
            json!({"folder": "out", "clips": vec![0; 20_000]}),
        ];
        for params in cases {
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(super::CMD, params.clone())));
            assert!(ran.is_ok(), "panic on {params}");
            assert!(ran.unwrap().is_err(), "{params} should fail");
        }
        s.state.selection.clear();
        assert!(s.execute(super::CMD, json!({"folder": "out"})).is_err());
        assert_eq!(Arc::as_ptr(&s.project), ptr);
        assert_eq!(serde_json::to_string(&*s.project).unwrap(), before);
        assert!(s.export_queue.items.is_empty());
        let _ = std::fs::remove_file(&file);
    }
}
