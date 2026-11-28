//! Randomize Clip. The tool stays on until it is clicked again. A click on a video clip points
//! that clip at a different video imported into the project.

use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::state::Tool;
use filmcraft_project::ClipId;

/// The tool was picked while it was already on.
pub fn turn_off(app: &mut FilmcraftApp) -> Result<Value, String> {
    app.ui.tool = Tool::Selection;
    app.ui.status = tl!("Randomize Clip is off.").to_string();
    Ok(json!({"tool": "Selection"}))
}

/// First press of the tool.
pub fn announce(app: &mut FilmcraftApp) -> Result<Value, String> {
    app.ui.status = tl!("Randomize Clip is on. Click a video clip to replace its source. Click the tool again to turn it off.").to_string();
    Ok(json!({"tool": "RandomizeClip"}))
}

/// Replace `clip` with a random imported video. The status line reports the result.
pub fn apply(app: &mut FilmcraftApp, clip: ClipId) {
    match app.session.execute("timeline.randomizeClip", json!({"clip": clip.0})) {
        Ok(v) => {
            let name = v.get("name").and_then(Value::as_str).unwrap_or("");
            app.ui.status = tlf!("Replaced the clip with {name}.", name = name).to_string();
        }
        Err(e) => app.ui.status = e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn randomize_clip_toggles_and_replaces_the_clicked_clip() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        app.session.execute("file.newSequence", json!({"name": "Random", "fps": 24.0})).unwrap();
        crate::panels::shuffle::on_tool_picked(&mut app, Tool::RandomizeClip).unwrap();
        assert_eq!(app.ui.tool, Tool::RandomizeClip);
        assert!(app.ui.status.contains("on"), "{}", app.ui.status);
        crate::panels::shuffle::on_tool_picked(&mut app, Tool::RandomizeClip).unwrap();
        assert_eq!(app.ui.tool, Tool::Selection);
        assert!(app.ui.status.contains("off"), "{}", app.ui.status);

        crate::panels::shuffle::on_tool_picked(&mut app, Tool::RandomizeClip).unwrap();
        let mut ids = Vec::new();
        for name in ["A", "B", "C"] {
            ids.push(app.session.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
        }
        app.session
            .edit("paths", |p, _| {
                for id in &ids {
                    let Some(item) = p.item_mut(filmcraft_project::ItemId(*id)) else { continue };
                    let name = item.name.clone();
                    let Some(media) = item.as_media_mut() else { continue };
                    media.media = filmcraft_project::MediaRef::File { path: format!("/imports/shot/{name}.mp4") };
                }
                Ok(())
            })
            .unwrap();
        let dur = filmcraft_time::TICKS_PER_SECOND;
        app.session.execute("timeline.place", json!({"item": ids[0], "time": 0, "duration": dur, "video": true, "audio": false})).unwrap();
        let clip = app.session.active_sequence().unwrap().video_tracks[0].items[0].id;
        apply(&mut app, clip);
        let item = app.session.active_sequence().unwrap().video_tracks[0].items[0].item.0;
        assert!(item == ids[1] || item == ids[2], "the clicked clip takes another imported video, got {item}");
        assert!(app.ui.status.starts_with("Replaced the clip with"), "{}", app.ui.status);
        assert_eq!(app.session.undo().as_deref(), Some("Randomize clip"));
    }
}
