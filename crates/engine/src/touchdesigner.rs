//! Clip ▸ TouchDesigner… edits an ordered chain of modules on the selected video clips.
//!
//! Each link has a stable id. Its controls are stored as `td.l{id}.{param}` on the effect, which
//! is a normal parameter, so a later pass can key them. The per-module commands stay for agents
//! and replace the chain with that one module. The first cook of the default address starts the
//! built-in bridge (`filmcraft_render`). A TouchDesigner process that is already listening on
//! that port is left in charge.

use std::collections::BTreeSet;

use filmcraft_project::{ClipId, Param, ParamValue, TrackKind};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, clips_p, has_seq};
use crate::{Result, Session};

macro_rules! runs {
    ($(($name:ident, $index:literal)),+ $(,)?) => {
        $(
            fn $name(s: &mut Session, p: &Value) -> Result<Value> {
                apply_process(s, p, filmcraft_project::effect::COMMANDS[$index], $index)
            }
        )+
        const RUNS: &[fn(&mut Session, &Value) -> Result<Value>] = &[$($name),+];
    };
}

runs! {
    (run_0, 0), (run_1, 1), (run_2, 2), (run_3, 3), (run_4, 4), (run_5, 5), (run_6, 6), (run_7, 7),
    (run_8, 8), (run_9, 9), (run_10, 10), (run_11, 11), (run_12, 12), (run_13, 13), (run_14, 14),
    (run_15, 15), (run_16, 16), (run_17, 17), (run_18, 18), (run_19, 19), (run_20, 20), (run_21, 21),
    (run_22, 22), (run_23, 23), (run_24, 24), (run_25, 25), (run_26, 26), (run_27, 27), (run_28, 28),
    (run_29, 29), (run_30, 30), (run_31, 31), (run_32, 32), (run_33, 33), (run_34, 34), (run_35, 35),
    (run_36, 36), (run_37, 37), (run_38, 38),
}

pub fn commands() -> Vec<CommandSpec> {
    let n = filmcraft_project::effect::PROCESSES.len().min(filmcraft_project::effect::COMMANDS.len()).min(RUNS.len());
    let mut v: Vec<CommandSpec> = (0..n)
        .map(|i| CommandSpec {
            id: filmcraft_project::effect::COMMANDS[i],
            label: filmcraft_project::effect::PROCESSES[i],
            menu: &[],
            shortcut: None,
            params: r#"{"clips":[id]?}"#,
            enabled: has_video_clip,
            run: RUNS[i],
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        })
        .collect();
    v.push(CommandSpec {
        id: "clip.touchDesigner",
        label: "TouchDesigner…",
        menu: &["Clip"],
        shortcut: None,
        params: r#"{"clips":[id]?,"links":[{"id":1,"module":0,"params":{}}]?,"cables":[{"from":0,"to":1}]?,"sources":[{"id":2,"item":id}]?,"host":str?,"port":num?}"#,
        enabled: has_video_clip,
        run: apply_chain,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    });
    v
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
                    clear_chain(e);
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
            Some(e) => {
                !e.enabled
                    || e.param("process").is_none_or(|p| !matches!(p.value, ParamValue::Choice(n) if n == process))
                    || !filmcraft_project::effect::chain_of(e).is_empty()
            }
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

fn clear_chain(e: &mut filmcraft_project::EffectInstance) {
    if let Some(p) = e.param_mut(filmcraft_project::effect::CHAIN) {
        p.value = ParamValue::Text(String::new());
    }
    if let Some(p) = e.param_mut(filmcraft_project::effect::CABLES) {
        p.value = ParamValue::Text(String::new());
    }
    if let Some(p) = e.param_mut(filmcraft_project::effect::SOURCES) {
        p.value = ParamValue::Text(String::new());
    }
    if let Some(p) = e.param_mut(filmcraft_project::effect::GRID) {
        p.value = ParamValue::Text(String::new());
    }
    e.params.retain(|k, _| !filmcraft_project::effect::is_link_key(k));
}

struct ChainEdit {
    links: Vec<filmcraft_project::effect::TdLink>,
    cables: Option<Vec<filmcraft_project::effect::TdCable>>,
    sources: Vec<filmcraft_project::effect::TdSource>,
    grid: filmcraft_project::effect::TdGrid,
    values: Vec<(String, ParamValue)>,
    mods: Vec<filmcraft_project::effect::TdMod>,
    host: Option<String>,
    port: Option<f64>,
}

fn apply_chain(s: &mut Session, p: &Value) -> Result<Value> {
    let edit = read_chain(p)?;
    let clips = clips_p(s, p);
    if clips.is_empty() {
        return Err(bad("clip.touchDesigner", "select clips first"));
    }
    if video_targets(s, &clips).is_empty() {
        return Err(bad("clip.touchDesigner", "select a video clip"));
    }
    let Some(def) = filmcraft_project::find_effect("touchdesigner") else {
        return Err(bad("clip.touchDesigner", "TouchDesigner effect is not available"));
    };
    let at = s.playhead();
    let applied = s.edit_sequence("TouchDesigner Chain", |q, _, _| {
        let mut applied = Vec::new();
        for t in q.all_tracks_mut() {
            if t.kind != TrackKind::Video {
                continue;
            }
            for i in t.items.iter_mut().filter(|i| clips.contains(&i.id)) {
                write_chain(i, def, &edit, at)?;
                applied.push(i.id.0);
            }
        }
        if applied.is_empty() {
            return Err(bad("clip.touchDesigner", "select a video clip"));
        }
        Ok(applied)
    })?;
    Ok(json!({"modules": edit.links.len(), "clips": applied}))
}

fn write_chain(item: &mut filmcraft_project::TrackItem, def: &filmcraft_project::EffectDef, edit: &ChainEdit, at: Tick) -> Result<()> {
    if edit.links.is_empty() {
        item.effects.retain(|e| e.effect != "touchdesigner");
        return Ok(());
    }
    let mt = effect_time(item, at);
    let e = if let Some(e) = item.effects.iter_mut().find(|e| e.effect == "touchdesigner") {
        e
    } else {
        item.effects.push(def.instance());
        item.effects.last_mut().ok_or_else(|| bad("clip.touchDesigner", "the effect could not be added"))?
    };
    e.enabled = true;
    if let Some(process) = edit.links.first().map(|l| l.module)
        && let Some(param) = e.param_mut("process")
    {
        param.value = ParamValue::Choice(process);
    }
    let text = filmcraft_project::effect::chain_json(&edit.links);
    if let Some(param) = e.param_mut(filmcraft_project::effect::CHAIN) {
        param.value = ParamValue::Text(text);
    }
    let cables = edit.cables.as_ref().map_or(String::new(), |cables| filmcraft_project::effect::cables_json(cables));
    if let Some(param) = e.param_mut(filmcraft_project::effect::CABLES) {
        param.value = ParamValue::Text(cables);
    }
    put_text(e, filmcraft_project::effect::SOURCES, filmcraft_project::effect::sources_json(&edit.sources));
    put_text(e, filmcraft_project::effect::GRID, filmcraft_project::effect::grid_json(&edit.grid));
    put_text(e, filmcraft_project::effect::MODS, filmcraft_project::effect::mods_json(&edit.mods));
    if let Some(host) = &edit.host
        && let Some(param) = e.param_mut("host")
    {
        param.value = ParamValue::Text(host.clone());
    }
    if let Some(port) = edit.port
        && let Some(param) = e.param_mut("port")
    {
        param.value = ParamValue::Float(port);
    }
    let keep: BTreeSet<&str> = edit.values.iter().map(|(k, _)| k.as_str()).collect();
    e.params.retain(|k, _| !filmcraft_project::effect::is_link_key(k) || keep.contains(k.as_str()));
    for (key, value) in &edit.values {
        match e.params.get_mut(key) {
            Some(param) if param.value_at(mt) == *value => {}
            Some(param) => param.set_at(mt, value.clone()),
            None => {
                e.params.insert(key.clone(), Param::new(value.clone()));
            }
        }
    }
    Ok(())
}

fn effect_time(item: &filmcraft_project::TrackItem, at: Tick) -> Tick {
    let end = (item.end() - Tick(1)).max(item.start);
    item.effect_time_at(at.clamp(item.start, end))
}

fn read_chain(p: &Value) -> Result<ChainEdit> {
    let arr = p.get("links").and_then(Value::as_array).ok_or_else(|| bad("clip.touchDesigner", "links must be a list of modules"))?;
    if arr.len() > filmcraft_project::effect::MAX_LINKS {
        return Err(bad("clip.touchDesigner", "too many modules"));
    }
    let Some(def) = filmcraft_project::find_effect("touchdesigner") else {
        return Err(bad("clip.touchDesigner", "TouchDesigner effect is not available"));
    };
    let mut links = Vec::new();
    let mut values = Vec::new();
    let mut seen = BTreeSet::new();
    for item in arr {
        let id =
            item.get("id").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("clip.touchDesigner", "each module needs an id"))?;
        if id == 0 || id == filmcraft_project::effect::OUT_PORT || !seen.insert(id) {
            return Err(bad("clip.touchDesigner", "module ids must be unique and non-zero"));
        }
        let module = item
            .get("module")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| bad("clip.touchDesigner", "each module needs a module"))?;
        let Some(name) = filmcraft_project::effect::PROCESSES.get(module as usize).copied() else {
            return Err(bad("clip.touchDesigner", "unknown module"));
        };
        let mut link = filmcraft_project::effect::TdLink::new(id, module);
        link.col = cell_at(item, "col", filmcraft_project::effect::MAX_COLS);
        link.row = cell_at(item, "row", filmcraft_project::effect::MAX_ROWS);
        link.placed = item.get("placed").and_then(Value::as_bool).unwrap_or(false);
        links.push(link);
        let given = item.get("params").and_then(Value::as_object);
        for pd in def.params.iter().filter(|pd| pd.group == Some(name)) {
            let value = match given.and_then(|m| m.get(pd.id)) {
                Some(v) => param_value(pd, v).ok_or_else(|| bad("clip.touchDesigner", format!("`{}` has the wrong type", pd.id)))?,
                None => pd.default.clone(),
            };
            values.push((filmcraft_project::effect::link_key(id, pd.id), value));
        }
        if let Some(obj) = given {
            for key in obj.keys() {
                if def.params.iter().any(|pd| pd.id == key && pd.group == Some(name)) {
                    continue;
                }
                return Err(bad("clip.touchDesigner", format!("unknown parameter `{key}`")));
            }
        }
    }
    let sources = read_sources(p, &links)?;
    let cables = read_cables(p, &links, &sources)?;
    let mods = match p.get("mods") {
        None => Vec::new(),
        Some(v) => filmcraft_project::effect::mods_from_value(v, &links).map_err(|e| bad("clip.touchDesigner", e))?,
    };
    Ok(ChainEdit { links, cables, sources, grid: read_grid(p), values, mods, host: read_host(p)?, port: read_port(p)? })
}

fn cell_at(item: &Value, key: &str, max: u16) -> u16 {
    item.get(key).and_then(Value::as_u64).and_then(|n| u16::try_from(n).ok()).unwrap_or(0).min(max.saturating_sub(1))
}

fn read_grid(p: &Value) -> filmcraft_project::effect::TdGrid {
    let Some(grid) = p.get("grid") else { return filmcraft_project::effect::TdGrid::default() };
    filmcraft_project::effect::TdGrid {
        clip_col: cell_at(grid, "clip_col", filmcraft_project::effect::MAX_COLS),
        clip_row: cell_at(grid, "clip_row", filmcraft_project::effect::MAX_ROWS),
        out_col: cell_at(grid, "out_col", filmcraft_project::effect::MAX_COLS),
        out_row: cell_at(grid, "out_row", filmcraft_project::effect::MAX_ROWS),
        placed: grid.get("placed").and_then(Value::as_bool).unwrap_or(false),
    }
}

fn put_text(e: &mut filmcraft_project::EffectInstance, key: &str, text: String) {
    match e.param_mut(key) {
        Some(param) => param.value = ParamValue::Text(text),
        None => {
            e.params.insert(key.to_string(), Param::new(ParamValue::Text(text)));
        }
    }
}

fn read_sources(p: &Value, links: &[filmcraft_project::effect::TdLink]) -> Result<Vec<filmcraft_project::effect::TdSource>> {
    let Some(arr) = p.get("sources").and_then(Value::as_array) else { return Ok(Vec::new()) };
    if arr.len() > filmcraft_project::effect::MAX_LINKS {
        return Err(bad("clip.touchDesigner", "too many video inputs"));
    }
    let mut sources = Vec::new();
    let mut seen = BTreeSet::new();
    for item in arr {
        let id =
            item.get("id").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("clip.touchDesigner", "a video input needs an id"))?;
        if id == 0 || id == filmcraft_project::effect::OUT_PORT || links.iter().any(|link| link.id == id) || !seen.insert(id) {
            return Err(bad("clip.touchDesigner", "video input ids must be unique and not a module"));
        }
        let media = item.get("item").and_then(Value::as_u64).unwrap_or(0);
        sources.push(filmcraft_project::effect::TdSource {
            id,
            item: media,
            col: cell_at(item, "col", filmcraft_project::effect::MAX_COLS),
            row: cell_at(item, "row", filmcraft_project::effect::MAX_ROWS),
            placed: item.get("placed").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    Ok(sources)
}

fn connector(item: &Value, key: &str) -> Result<u8> {
    match item.get(key) {
        None => Ok(0),
        Some(v) => v.as_u64().and_then(|n| u8::try_from(n).ok()).ok_or_else(|| bad("clip.touchDesigner", "that connector does not exist")),
    }
}

fn read_cables(
    p: &Value,
    links: &[filmcraft_project::effect::TdLink],
    sources: &[filmcraft_project::effect::TdSource],
) -> Result<Option<Vec<filmcraft_project::effect::TdCable>>> {
    use filmcraft_project::effect::{CLIP_PORT, OUT_PORT, TdCable, cable_would_cycle};
    let Some(arr) = p.get("cables").and_then(Value::as_array) else { return Ok(None) };
    let limit = filmcraft_project::effect::MAX_LINKS.saturating_mul(2).saturating_add(2);
    if arr.len() > limit {
        return Err(bad("clip.touchDesigner", "too many cables"));
    }
    let module = |port: u32| links.iter().any(|link| link.id == port);
    let mut cables = Vec::new();
    for item in arr {
        let from =
            item.get("from").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("clip.touchDesigner", "a cable needs from"))?;
        let to = item.get("to").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("clip.touchDesigner", "a cable needs to"))?;
        let from_port = connector(item, "from_port")?;
        let to_port = connector(item, "to_port")?;
        let from_ok = from == CLIP_PORT || module(from) || sources.iter().any(|source| source.id == from);
        let to_ok = to == OUT_PORT || module(to);
        if !from_ok || !to_ok || from == OUT_PORT || to == CLIP_PORT || from_port != 0 {
            return Err(bad("clip.touchDesigner", "a cable runs from the clip or a module to a module or Out"));
        }
        let inputs = if to == OUT_PORT {
            1
        } else {
            links.iter().find(|link| link.id == to).map(|link| filmcraft_project::effect::module_inputs(link.module).len()).unwrap_or(0)
        };
        if usize::from(to_port) >= inputs {
            return Err(bad("clip.touchDesigner", "that input does not exist"));
        }
        if cable_would_cycle(&cables, from, to) {
            return Err(bad("clip.touchDesigner", "that cable would loop"));
        }
        cables.retain(|cable: &TdCable| !(cable.to == to && cable.to_port == to_port));
        cables.push(TdCable { from, from_port, to, to_port });
    }
    Ok(Some(cables))
}

fn param_value(pd: &filmcraft_project::ParamDef, v: &Value) -> Option<ParamValue> {
    let mut value = crate::commands::json_to_param(&pd.default, v)?;
    if let (filmcraft_project::ParamKind::Float { min, max, .. }, ParamValue::Float(x)) = (&pd.kind, &mut value) {
        if !x.is_finite() {
            return None;
        }
        if min <= max {
            *x = x.clamp(*min, *max);
        }
    }
    if let (filmcraft_project::ParamKind::Choice(opts), ParamValue::Choice(c)) = (&pd.kind, &value)
        && *c as usize >= opts.len()
    {
        return None;
    }
    Some(value)
}

fn read_host(p: &Value) -> Result<Option<String>> {
    let Some(host) = p.get("host").and_then(Value::as_str) else { return Ok(None) };
    let host = host.trim();
    if host.is_empty() || host.len() > 64 || host.parse::<std::net::IpAddr>().is_err() {
        return Err(bad("clip.touchDesigner", "host must be an IP address"));
    }
    Ok(Some(host.to_string()))
}

fn read_port(p: &Value) -> Result<Option<f64>> {
    let Some(port) = p.get("port").and_then(Value::as_f64) else { return Ok(None) };
    if !port.is_finite() || !(1.0..=65535.0).contains(&port) {
        return Err(bad("clip.touchDesigner", "port must be from 1 to 65535"));
    }
    Ok(Some(port.round()))
}

#[cfg(test)]
mod tests {
    use filmcraft_project::ParamValue;
    use serde_json::json;

    use super::*;
    use crate::Session;

    const DISTORTION: &str = filmcraft_project::effect::COMMANDS[0];
    const RGB_SPLIT: &str = filmcraft_project::effect::COMMANDS[1];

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

    #[test]
    fn every_process_is_one_clip_command() {
        assert_eq!(filmcraft_project::effect::PROCESSES.len(), RUNS.len());
        assert_eq!(filmcraft_project::effect::PROCESSES.len(), filmcraft_project::effect::COMMANDS.len());
        let (mut s, clip) = demo();
        let last = filmcraft_project::effect::COMMANDS.len() - 1;
        let name = filmcraft_project::effect::PROCESSES[last];
        let r = s.execute(filmcraft_project::effect::COMMANDS[last], json!({})).unwrap();
        assert_eq!(r["process"], name);
        assert_eq!(process_of(&s, clip), Some(last as u32));
        assert_eq!(s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects.iter().filter(|e| e.effect == "touchdesigner").count(), 1);
    }

    fn touchdesigner(s: &Session, clip: u64) -> Option<&filmcraft_project::EffectInstance> {
        s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects.iter().find(|e| e.effect == "touchdesigner")
    }

    #[test]
    fn a_chain_keeps_each_link_and_a_keyed_parameter() {
        let (mut s, clip) = demo();
        let body = json!({
            "links": [
                {"id": 3, "module": 2, "params": {"td.blur.size": 25.0, "td.blur.extend": 1}},
                {"id": 9, "module": 8, "params": {"td.mono.amount": 80.0}}
            ]
        });
        let r = s.execute("clip.touchDesigner", body).unwrap();
        assert_eq!(r["modules"], 2);
        let e = touchdesigner(&s, clip).unwrap();
        assert_eq!(filmcraft_project::effect::chain_of(e).iter().map(|l| l.id).collect::<Vec<_>>(), vec![3, 9]);
        assert_eq!(e.param("td.l3.td.blur.size").unwrap().value, ParamValue::Float(25.0));
        assert_eq!(e.param("process").unwrap().value, ParamValue::Choice(2));

        s.execute("effects.setParam", json!({"clip": clip, "effect": "touchdesigner", "param": "td.l3.td.blur.size", "value": 60.0, "keyframe": true}))
            .unwrap();
        s.execute(
            "clip.touchDesigner",
            json!({"links":[{"id":3,"module":2,"params":{"td.blur.size":25.0,"td.blur.extend":1}},{"id":9,"module":8,"params":{"td.mono.amount":80.0}}]}),
        )
        .unwrap();
        let keyed = touchdesigner(&s, clip).unwrap().param("td.l3.td.blur.size").unwrap();
        assert_eq!(keyed.keyframes.len(), 1, "saving the chain does not drop keyframes");
        assert_eq!(keyed.keyframes.first().map(|k| &k.value), Some(&ParamValue::Float(25.0)));

        s.execute("clip.touchDesigner", json!({"links":[{"id":3,"module":2,"params":{"td.blur.size":25.0,"td.blur.extend":1}}]})).unwrap();
        let e = touchdesigner(&s, clip).unwrap();
        assert!(e.param("td.l9.td.mono.amount").is_none(), "a removed link takes its parameters with it");
        assert_eq!(e.param("td.l3.td.blur.size").unwrap().keyframes.len(), 1);

        s.execute("clip.touchDesigner", json!({"links":[]})).unwrap();
        assert!(touchdesigner(&s, clip).is_none());
        s.execute("edit.undo", json!({})).unwrap();
        assert!(touchdesigner(&s, clip).is_some());
    }

    #[test]
    fn a_modulator_is_stored_and_a_bad_target_is_refused() {
        let (mut s, clip) = demo();
        let body = json!({
            "links": [{"id": 1, "module": 2, "params": {"td.blur.size": 40.0, "td.blur.extend": 0}}],
            "mods": [{
                "id": 1,
                "kind": "envelope",
                "link": 1,
                "param": "td.blur.size",
                "depth": 80.0,
                "note": 4,
                "attackMs": 20.0,
                "decayMs": 40.0,
                "sustain": 50.0,
                "releaseMs": 30.0
            }]
        });
        s.execute("clip.touchDesigner", body).unwrap();
        let mods = filmcraft_project::effect::mods_of(touchdesigner(&s, clip).unwrap());
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].kind, filmcraft_project::effect::TdModKind::Envelope);
        assert_eq!(mods[0].param, "td.blur.size");
        assert_eq!(mods[0].attack_ms, 20.0);
        assert_eq!(mods[0].note, 4);
        let err = s
            .execute("clip.touchDesigner", json!({"links":[{"id":1,"module":2}],"mods":[{"id":1,"kind":"lfo","link":9,"param":"td.blur.size"}]}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("module"), "{err}");
        let err = s
            .execute("clip.touchDesigner", json!({"links":[{"id":1,"module":2}],"mods":[{"id":1,"kind":"lfo","link":1,"param":"td.blur.extend"}]}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("parameter"), "{err}");
        assert_eq!(filmcraft_project::effect::mods_of(touchdesigner(&s, clip).unwrap()).len(), 1, "a refused edit leaves the stored modulator");
    }

    #[test]
    fn a_single_process_command_clears_a_chain() {
        let (mut s, clip) = demo();
        s.execute("clip.touchDesigner", json!({"links":[{"id":1,"module":2},{"id":2,"module":0}]})).unwrap();
        s.execute(DISTORTION, json!({})).unwrap();
        let e = touchdesigner(&s, clip).unwrap();
        assert!(filmcraft_project::effect::chain_of(e).is_empty());
        assert_eq!(process_of(&s, clip), Some(0));
        let err = s.execute("clip.touchDesigner", json!({})).unwrap_err().to_string();
        assert!(err.contains("links"), "{err}");
    }

    #[test]
    fn a_cable_is_stored_and_a_loop_is_refused() {
        let (mut s, clip) = demo();
        let out = filmcraft_project::effect::OUT_PORT;
        s.execute(
            "clip.touchDesigner",
            json!({"links":[{"id":1,"module":0},{"id":2,"module":1}],"cables":[{"from":0,"to":2},{"from":2,"to":1},{"from":1,"to":out}]}),
        )
        .unwrap();
        let e = touchdesigner(&s, clip).unwrap();
        let cables = filmcraft_project::effect::cables_of(e).unwrap();
        assert_eq!(filmcraft_project::effect::cook_order(&filmcraft_project::effect::chain_of(e), &cables).unwrap(), vec![2, 1]);
        let err = s
            .execute("clip.touchDesigner", json!({"links":[{"id":1,"module":0},{"id":2,"module":1}],"cables":[{"from":1,"to":2},{"from":2,"to":1}]}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("loop"), "{err}");
    }
}
