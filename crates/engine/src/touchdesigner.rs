//! Clip ▸ TouchDesigner: put the TouchDesigner effect on the selected video clips and pick its process.
//!
//! The first cook of the default address starts the built-in bridge (`filmcraft_render`). A
//! TouchDesigner process that is already listening on that port is left in charge.

use filmcraft_project::{ClipId, ParamValue, TrackKind};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, clips_p, has_seq};
use crate::{Result, Session};

const DISTORTION: &str = "clip.touchDesigner.distortion";
const RGB_SPLIT: &str = "clip.touchDesigner.rgbSplit";

pub fn commands() -> Vec<CommandSpec> {
    vec![spec(DISTORTION, filmcraft_project::effect::PROCESSES[0], 0), spec(RGB_SPLIT, filmcraft_project::effect::PROCESSES[1], 1)]
}

fn spec(id: &'static str, label: &'static str, process: u32) -> CommandSpec {
    CommandSpec {
        id,
        label,
        menu: &["Clip", "TouchDesigner"],
        shortcut: None,
        params: r#"{"clips":[id]?}"#,
        enabled: has_video_clip,
        run: if process == 0 { distortion } else { rgb_split },
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }
}

fn distortion(s: &mut Session, p: &Value) -> Result<Value> {
    apply_process(s, p, DISTORTION, 0)
}

fn rgb_split(s: &mut Session, p: &Value) -> Result<Value> {
    apply_process(s, p, RGB_SPLIT, 1)
}

fn has_video_clip(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    let q = s.active_sequence().ok_or("no sequence is open")?;
    let video = s.state.selection.iter().any(|c| q.find_item(*c).is_some_and(|(t, _)| q.track(t).is_some_and(|tr| tr.kind == TrackKind::Video)));
    if video { Ok(()) } else { Err("select a video clip".into()) }
}

fn apply_process(s: &mut Session, p: &Value, cmd: &str, process: u32) -> Result<Value> {
    let name = filmcraft_project::effect::PROCESSES.get(process as usize).copied().unwrap_or("TouchDesigner");
    let clips = clips_p(s, p);
    if clips.is_empty() {
        return Err(bad(cmd, "select clips first"));
    }
    let targets = video_targets(s, &clips);
    if targets.is_empty() {
        return Err(bad(cmd, "select a video clip"));
    }
    let Some(def) = filmcraft_project::find_effect("touchdesigner") else {
        return Err(bad(cmd, "TouchDesigner effect is not available"));
    };
    if !needs_change(s, &clips, process) {
        return Ok(json!({"process": name, "clips": clip_ids(&targets)}));
    }
    let label = format!("TouchDesigner {name}");
    let applied = s.edit_sequence(&label, |q, _, _| {
        let mut applied = Vec::new();
        for t in q.all_tracks_mut() {
            if t.kind != TrackKind::Video {
                continue;
            }
            for i in t.items.iter_mut().filter(|i| clips.contains(&i.id)) {
                if let Some(e) = i.effects.iter_mut().find(|e| e.effect == "touchdesigner") {
                    if let Some(param) = e.param_mut("process") {
                        param.value = ParamValue::Choice(process);
                    }
                    e.enabled = true;
                } else {
                    let mut inst = def.instance();
                    if let Some(param) = inst.param_mut("process") {
                        param.value = ParamValue::Choice(process);
                    }
                    i.effects.push(inst);
                }
                applied.push(i.id.0);
            }
        }
        if applied.is_empty() {
            return Err(bad(cmd, "select a video clip"));
        }
        Ok(applied)
    })?;
    Ok(json!({"process": name, "clips": applied}))
}

fn needs_change(s: &Session, clips: &[ClipId], process: u32) -> bool {
    let Some(q) = s.active_sequence() else { return false };
    video_targets(s, clips).into_iter().any(|c| {
        let Some((_, it)) = q.find_item(c) else { return false };
        match it.effects.iter().find(|e| e.effect == "touchdesigner") {
            None => true,
            Some(e) => !e.enabled || e.param("process").is_none_or(|p| !matches!(p.value, ParamValue::Choice(n) if n == process)),
        }
    })
}

fn video_targets(s: &Session, clips: &[ClipId]) -> Vec<ClipId> {
    let Some(q) = s.active_sequence() else { return Vec::new() };
    clips.iter().copied().filter(|c| q.find_item(*c).is_some_and(|(t, _)| q.track(t).is_some_and(|tr| tr.kind == TrackKind::Video))).collect()
}

fn clip_ids(clips: &[ClipId]) -> Vec<u64> {
    clips.iter().map(|c| c.0).collect()
}

#[cfg(test)]
mod tests {
    use filmcraft_project::ParamValue;
    use serde_json::json;

    use super::*;
    use crate::Session;

    fn demo() -> (Session, u64) {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
        s.state.selection = vec![ClipId(clip)];
        (s, clip)
    }

    fn process_of(s: &Session, clip: u64) -> Option<u32> {
        let e = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects.iter().find(|e| e.effect == "touchdesigner")?;
        match e.param("process").map(|p| &p.value) {
            Some(ParamValue::Choice(n)) => Some(*n),
            _ => None,
        }
    }

    #[test]
    fn the_clip_menu_commands_apply_one_effect_and_switch_its_process() {
        let (mut s, clip) = demo();
        let r = s.execute(DISTORTION, json!({})).unwrap();
        assert_eq!(r["process"], "Distortion");
        assert_eq!(r["clips"][0], clip);
        assert_eq!(process_of(&s, clip), Some(0));
        assert_eq!(s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects.iter().filter(|e| e.effect == "touchdesigner").count(), 1);

        s.execute(RGB_SPLIT, json!({})).unwrap();
        assert_eq!(process_of(&s, clip), Some(1));
        assert_eq!(
            s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects.iter().filter(|e| e.effect == "touchdesigner").count(),
            1,
            "switching process does not stack a second effect"
        );

        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(process_of(&s, clip), Some(0));
        s.execute("edit.undo", json!({})).unwrap();
        assert!(process_of(&s, clip).is_none());
    }

    #[test]
    fn a_named_clip_works_without_a_selection_and_audio_does_not() {
        let (mut s, clip) = demo();
        s.state.selection.clear();
        assert!(!s.is_enabled(DISTORTION));
        s.execute(DISTORTION, json!({"clips": [clip]})).unwrap();
        assert_eq!(process_of(&s, clip), Some(0));

        let audio = s.active_sequence().unwrap().audio_tracks[0].items[0].id;
        s.state.selection = vec![audio];
        let err = s.execute(RGB_SPLIT, json!({})).unwrap_err().to_string();
        assert!(err.contains("video clip"), "{err}");
        assert_eq!(process_of(&s, clip), Some(0), "an audio selection does not change the picture clip");
    }
}
