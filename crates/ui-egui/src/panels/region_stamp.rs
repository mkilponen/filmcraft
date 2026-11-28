//! Region stamp. While the tool is on, the pointer carries a stamp of the chosen width and the
//! tool lists the widths, then a clip-density slider. A click cuts that span. Clicking the tool
//! again turns it off.

use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::state::Tool;
use filmcraft_time::Tick;

pub const NOTES: [&str; 5] = ["bar4", "bar3", "bar2", "bar", "quarter"];
/// Notes the alternate pass can cut the section into.
pub const ALTERNATE_NOTES: [&str; 4] = ["bar", "quarter", "eighth", "sixteenth"];

/// The width name drawn on the stamp and in the tool's list.
pub fn caption(note: &str) -> String {
    match note {
        "bar4" => tl!("4 bars").to_string(),
        "bar3" => tl!("3 bars").to_string(),
        "bar2" => tl!("2 bars").to_string(),
        "bar" => tl!("1 bar").to_string(),
        "eighth" => tl!("8th note").to_string(),
        "sixteenth" => tl!("16th note").to_string(),
        _ => tl!("Quarter note").to_string(),
    }
}

/// Pick the stamp width. The tool's on or off state is left to the main button.
pub fn set_note(app: &mut FilmcraftApp, note: &str) -> Result<Value, String> {
    if !NOTES.contains(&note) {
        return Err(format!("unknown note `{note}`"));
    }
    app.ui.stamp_note = note.to_string();
    let label = caption(note);
    app.ui.status = tlf!("Region stamp width: {note}.", note = label).to_string();
    Ok(json!({"tool": format!("{:?}", app.ui.tool), "note": app.ui.stamp_note}))
}

/// The tool was picked while it was already on.
pub fn turn_off(app: &mut FilmcraftApp) -> Result<Value, String> {
    app.ui.tool = Tool::Selection;
    app.ui.status = tl!("Region stamp is off.").to_string();
    Ok(json!({"tool": "Selection", "note": app.ui.stamp_note}))
}

/// First press of the tool. A stored width that is not in the list falls back to one bar.
pub fn announce(app: &mut FilmcraftApp) -> Result<Value, String> {
    if !NOTES.contains(&app.ui.stamp_note.as_str()) {
        app.ui.stamp_note = "bar".into();
    }
    let note = caption(&app.ui.stamp_note);
    app.ui.status =
        tlf!("Region stamp: {note}. Choose a width and a clip density, then click the timeline. Click the tool again to turn it off.", note = note).to_string();
    Ok(json!({"tool": "RegionStamp", "note": app.ui.stamp_note}))
}

/// Stamp the note that contains `tick`.
pub fn stamp_at(app: &mut FilmcraftApp, tick: Tick) {
    let note = app.ui.stamp_note.clone();
    let density = f64::from(app.ui.stamp_density) / 100.0;
    let mut params = json!({"time": tick.0, "note": note, "density": density});
    if app.ui.stamp_alternate {
        if !ALTERNATE_NOTES.contains(&app.ui.stamp_alternate_note.as_str()) {
            app.ui.stamp_alternate_note = "quarter".into();
        }
        params["alternate"] = json!(true);
        params["alternateNote"] = json!(app.ui.stamp_alternate_note);
    }
    match app.session.execute("timeline.regionStamp", params) {
        Ok(v) => {
            let n = v.get("clips").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
            let shuffled = v.get("shuffled").and_then(Value::as_bool).unwrap_or(false);
            let alternate = v.get("alternate").and_then(Value::as_bool).unwrap_or(false);
            app.ui.status = if alternate && shuffled {
                tlf!("{n} clips cut, every other one replaced", n = n).to_string()
            } else if alternate {
                tlf!("{n} clips cut. Import another video to replace every other one.", n = n).to_string()
            } else if shuffled {
                tlf!("{n} clips cut and randomized", n = n).to_string()
            } else {
                tlf!("{n} clips cut to the note", n = n).to_string()
            };
        }
        Err(e) => app.ui.status = e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Tool;

    #[test]
    fn the_region_stamp_toggles_off_and_stamps_the_chosen_note() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        app.session.execute("file.newSequence", json!({"name": "Stamp", "fps": 24.0})).unwrap();
        app.session.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
        let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
        let item = app.session.execute("file.newColorMatte", json!({"name": "A", "seconds": 5.0})).unwrap()["item"].as_u64().unwrap();
        app.session.execute("timeline.place", json!({"item": item, "time": 0, "duration": beat * 3, "video": true, "audio": false})).unwrap();

        crate::panels::shuffle::on_tool_picked(&mut app, Tool::RegionStamp).unwrap();
        assert_eq!(app.ui.tool, Tool::RegionStamp);
        assert_eq!(app.ui.stamp_note, "bar");
        assert_eq!(app.ui.stamp_density, 50.0);
        assert!(!app.ui.stamp_alternate);
        assert_eq!(app.ui.stamp_alternate_note, "quarter");
        assert!(app.ui.status.contains("1 bar"), "{}", app.ui.status);

        set_note(&mut app, "bar2").unwrap();
        assert_eq!(app.ui.tool, Tool::RegionStamp);
        assert_eq!(app.ui.stamp_note, "bar2");
        assert!(app.ui.status.contains("2 bars"), "{}", app.ui.status);
        assert!(set_note(&mut app, "thirtySecond").is_err());
        assert!(set_note(&mut app, "eighth").is_err());

        crate::panels::shuffle::on_tool_picked(&mut app, Tool::RegionStamp).unwrap();
        assert_eq!(app.ui.tool, Tool::Selection, "picking the tool again turns it off");
        assert_eq!(app.ui.stamp_note, "bar2");
        crate::panels::shuffle::on_tool_picked(&mut app, Tool::RegionStamp).unwrap();
        set_note(&mut app, "quarter").unwrap();
        app.ui.stamp_density = 100.0;

        stamp_at(&mut app, Tick(0));
        assert!(app.ui.status.contains("cut"), "{}", app.ui.status);
        let items: Vec<_> = app.session.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.start.0, it.duration.0)).collect();
        let sixteenth = beat / 4;
        let inside: Vec<_> = items.iter().copied().filter(|it| it.0 < beat).collect();
        assert!(inside.len() > 1, "{items:?}");
        assert!(inside.iter().all(|it| it.1 == sixteenth), "full density cuts a quarter into 16ths: {items:?}");
        assert_eq!(inside.iter().map(|it| it.1).sum::<i64>(), beat);
        assert_eq!(app.session.undo().as_deref(), Some("Region stamp"));
    }
}
