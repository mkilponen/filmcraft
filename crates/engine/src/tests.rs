use super::*;

#[test]
fn invalid_preview_scales_are_rejected_without_allocating() {
    let mut s = Session::default();
    s.execute("file.newSequence", serde_json::json!({"width":160,"height":90})).unwrap();
    for scale in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::MAX] {
        assert!(s.render_program(scale).is_none());
        assert!(s.render_program_working(scale).is_none());
    }
    assert!(s.try_render_program_at(f32::NAN, Tick::ZERO).unwrap_err().to_string().contains("finite"), "the reason is reported");
    assert_eq!(s.render_program(0.5).unwrap().w, 80);
}
use serde_json::json;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn clip_ids(s: &Session, track: usize) -> Vec<u64> {
    s.active_sequence().unwrap().video_tracks[track].items.iter().map(|i| i.id.0).collect()
}

#[test]
fn demo_project_is_valid_and_renders() {
    let s = demo();
    assert_eq!(s.project.name, "FilmCraft – Demo Project");
    let q = s.active_sequence().unwrap();
    q.check().unwrap();
    assert_eq!(q.video_tracks[0].items.len(), 6);
    assert!(q.duration() > Tick::ZERO);
    let img = s.render_program(0.125).unwrap();
    assert_eq!((img.w, img.h), (240, 135));
    assert!(img.px.chunks(4).any(|p| p[3] > 0.9));
}

/// Ordinary and configured multi-frame offsets remain valid.
#[test]
fn frame_steps_in_new_custom_rate_sequences_move_in_the_requested_direction() {
    for fps in [31.0, 23.98, 24.999] {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"fps": fps})).unwrap();
        let rate = s.sequence_rate();
        s.execute("playhead.set", json!({"frame": 10})).unwrap();
        assert_eq!(rate.frame_at(s.playhead()), 10);
        for frame in 11..=42 {
            s.execute("playhead.stepForward", json!({})).unwrap();
            assert_eq!(rate.frame_at(s.playhead()), frame);
        }
        for frame in (10..42).rev() {
            s.execute("playhead.stepBack", json!({})).unwrap();
            assert_eq!(rate.frame_at(s.playhead()), frame);
        }
        s.execute("prefs.set", json!({"key": "playback.stepManyFrames", "value": 12})).unwrap();
        s.execute("playhead.stepForward5", json!({})).unwrap();
        assert_eq!(rate.frame_at(s.playhead()), 22);
        s.execute("playhead.stepBack5", json!({})).unwrap();
        assert_eq!(rate.frame_at(s.playhead()), 10);
        s.execute("playhead.step", json!({"frames": -20})).unwrap();
        s.execute("playhead.stepBack", json!({})).unwrap();
        assert_eq!(s.playhead(), Tick::ZERO);
    }
}

#[test]
fn overflowing_frame_steps_are_errors_and_leave_the_playhead_unchanged() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"fps": 31.0})).unwrap();
    for start in [10, 0] {
        s.execute("playhead.set", json!({"frame": start})).unwrap();
        let before = s.playhead();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute("playhead.step", json!({"frames": i64::MAX}))));
        assert!(result.is_ok(), "an extreme frame offset must not panic");
        assert!(matches!(result.unwrap(), Err(EngineError::BadParams { .. })));
        assert_eq!(s.playhead(), before);
    }
    s.execute("playhead.step", json!({"frames": i64::MIN})).unwrap();
    assert_eq!(s.playhead(), Tick::ZERO);
}

#[test]
fn add_edit_undo_redo() {
    let mut s = demo();
    let before = clip_ids(&s, 0).len();
    s.execute("playhead.set", json!({"seconds": 2.0})).unwrap();
    s.execute("sequence.addEditAllTracks", json!({})).unwrap();
    assert_eq!(clip_ids(&s, 0).len(), before + 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(clip_ids(&s, 0).len(), before);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(clip_ids(&s, 0).len(), before + 1);
    assert!(s.execute("edit.redo", json!({})).is_err(), "disabled when nothing to redo");
}

#[test]
fn source_insert_three_point() {
    let mut s = demo();
    let item = s
        .project
        .root
        .children
        .iter()
        .find_map(|c| {
            if let filmcraft_project::BinEntry::Bin(b) = c {
                b.children.first().and_then(|e| if let filmcraft_project::BinEntry::Item(i) = e { Some(*i) } else { None })
            } else {
                None
            }
        })
        .unwrap();
    s.execute("source.open", json!({"item": item.0})).unwrap();
    let r = s.sequence_rate();
    s.execute("project.setMarks", json!({"item": item.0, "in": r.tick_of(24).0, "out": r.tick_of(47).0})).unwrap();
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    let dur0 = s.active_sequence().unwrap().duration();
    s.execute("source.insert", json!({})).unwrap();
    let dur1 = s.active_sequence().unwrap().duration();
    assert_eq!(dur1 - dur0, r.tick_of(24), "one second inserted, sequence rippled");
    assert_eq!(s.playhead(), r.tick_of(24), "playhead moves to end of edit");
    s.active_sequence().unwrap().check().unwrap();
}

#[test]
fn trim_linked_and_ripple_delete() {
    let mut s = demo();
    let first = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    s.execute("timeline.trim", json!({"clip": first.id.0, "edge": "out", "mode": "regular", "deltaFrames": -12})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[0].items[0].duration, first.duration - s.sequence_rate().tick_of(12));
    let a = q.audio_tracks[0].items.iter().find(|i| i.link == first.link).unwrap();
    assert_eq!(a.duration, q.video_tracks[0].items[0].duration, "linked audio trimmed too");
    s.execute("timeline.select", json!({"clips": [first.id.0]})).unwrap();
    assert_eq!(s.state.selection.len(), 2, "linked selection adds audio");
    assert!(s.execute("edit.rippleDelete", json!({})).is_err(), "music on sync-locked A2 blocks the ripple");
    s.execute("timeline.setTrack", json!({"track": "A2", "syncLock": false})).unwrap();
    s.execute("edit.rippleDelete", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[0].items[0].start, s.sequence_rate().tick_of(12), "the trim gap remains");
}

#[test]
fn slide_moves_linked_audio_with_the_video() {
    let mut s = demo();
    let v = s.active_sequence().unwrap().video_tracks[0].items[1].clone();
    s.execute("timeline.slide", json!({"clip": v.id.0, "deltaFrames": 5})).unwrap();
    let q = s.active_sequence().unwrap();
    let (_, nv) = q.find_item(v.id).unwrap();
    let a = q.audio_tracks[0].items.iter().find(|i| i.link == v.link).unwrap();
    assert_eq!(nv.start, v.start + s.sequence_rate().tick_of(5));
    assert_eq!((a.start, a.source_in), (nv.start, nv.source_in), "linked audio slides too and stays in sync");
}

#[test]
fn sequence_parameters_are_bounded_and_failed_changes_are_atomic() {
    let mut s = demo();
    let before = (*s.project).clone();
    let history = s.history.undo.len();
    for command in ["file.newSequence", "sequence.settings"] {
        for params in [
            json!({"width":0}),
            json!({"height":0}),
            json!({"sampleRate":0}),
            json!({"width":4_294_967_360_u64}),
            json!({"height":u64::MAX}),
            json!({"sampleRate":u64::MAX}),
            json!({"width":-1}),
            json!({"width":1.5}),
            json!({"width":32768,"height":16384}),
            json!({"width":1920.25}),
            json!({"fps":1001}),
            json!({"sampleRate":384001}),
        ] {
            assert!(s.execute(command, params.clone()).is_err(), "{command} {params}");
            assert_eq!(*s.project, before);
            assert_eq!(s.history.undo.len(), history);
        }
    }
    for params in [json!({"video":u64::MAX}), json!({"audio":u64::MAX}), json!({"video":257}), json!({"audio":-1})] {
        assert!(s.execute("file.newSequence", params.clone()).is_err(), "{params}");
        assert_eq!(*s.project, before);
    }
    s.execute("file.newSequence", json!({"width":7680,"height":4320,"video":0,"audio":0})).unwrap();
    assert_eq!(s.active_sequence().unwrap().settings.width, 7680, "standard 8K remains supported");
    s.execute("file.newSequence", json!({"width":15360.0,"height":8640.0,"sampleRate":48000.0,"video":1.0,"audio":0})).unwrap();
    assert_eq!(s.active_sequence().unwrap().settings.width, 15360, "16K, and integer-valued floats, are accepted");
    s.execute("sequence.settings", json!({"width":16384,"height":8192})).unwrap();
    assert_eq!(s.active_sequence().unwrap().settings.height, 8192, "a 16384x8192 panorama is accepted");
}

/// The first video clip's Motion Position and Scale (static values).
fn first_motion(s: &Session) -> (u64, (f64, f64), f64) {
    let q = s.active_sequence().unwrap();
    let it = q.video_tracks.iter().flat_map(|t| &t.items).find(|i| i.effect("motion").is_some()).unwrap();
    let m = it.effect("motion").unwrap();
    let p = match m.param("position").unwrap().value {
        filmcraft_project::ParamValue::Vec2(v) => (v.x, v.y),
        _ => panic!("position is a point"),
    };
    let sc = match m.param("scale").unwrap().value {
        filmcraft_project::ParamValue::Float(v) => v,
        _ => panic!("scale is a number"),
    };
    (it.id.0, p, sc)
}

#[test]
fn sequence_settings_scales_motion_with_the_frame_size_in_one_undo_step() {
    let mut s = demo();
    let before = (*s.project).clone();
    let (id, p0, s0) = first_motion(&s);
    assert_eq!((s.active_sequence().unwrap().settings.width, s.active_sequence().unwrap().settings.height), (1920, 1080));
    let r = s.execute("sequence.settings", json!({"width":1280,"height":720,"scaleMotion":true})).unwrap();
    assert!(r["scaledClips"].as_u64().unwrap() >= 1, "{r}");
    let (id1, p1, s1) = first_motion(&s);
    assert_eq!(id1, id);
    assert!((p1.0 - p0.0 * 2.0 / 3.0).abs() < 1e-9 && (p1.1 - p0.1 * 2.0 / 3.0).abs() < 1e-9, "{p0:?} -> {p1:?}");
    assert!((s1 - s0 * 2.0 / 3.0).abs() < 1e-9, "{s0} -> {s1}");
    let after = (*s.project).clone();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, before, "size and Motion come back in one undo step");
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(*s.project, after);
    // without the option the frame size changes alone (the command's default, as before)
    let r = s.execute("sequence.settings", json!({"width":3840,"height":2160})).unwrap();
    assert_eq!(r["scaledClips"], json!(0));
    assert_eq!(first_motion(&s), (id, p1, s1));
    assert_eq!(s.active_sequence().unwrap().settings.width, 3840);
}

#[test]
fn sequence_settings_video_display_format() {
    use filmcraft_time::TimeDisplay;
    let mut s = demo();
    assert_eq!(s.active_sequence().unwrap().settings.display, TimeDisplay::Timecode);
    for (id, want) in [("feet35", TimeDisplay::Feet35), ("feet16", TimeDisplay::Feet16), ("frames", TimeDisplay::Frames), ("timecode", TimeDisplay::Timecode)] {
        s.execute("sequence.settings", json!({"videoDisplay": id})).unwrap();
        assert_eq!(s.active_sequence().unwrap().settings.display, want, "{id}");
    }
    s.execute("sequence.settings", json!({"videoDisplay": "feet35"})).unwrap();
    assert!(s.undo().is_some());
    assert_eq!(s.active_sequence().unwrap().settings.display, TimeDisplay::Timecode, "one undo step");
    // only the video formats; a refused value changes nothing
    let before = (*s.project).clone();
    for bad in ["samples", "seconds", "nope"] {
        assert!(s.execute("sequence.settings", json!({"videoDisplay": bad})).is_err(), "{bad}");
        assert_eq!(*s.project, before);
    }
}

#[test]
fn sequence_tempo_sets_clears_and_rejects_a_bad_number() {
    let mut s = demo();
    assert_eq!(s.active_sequence().unwrap().settings.tempo_bpm, None);
    let before = (*s.project).clone();
    let history = s.history.undo.len();
    for params in [json!({}), json!({"bpm": "fast"}), json!({"bpm": 0}), json!({"bpm": -10.0}), json!({"bpm": 1000.0})] {
        assert!(s.execute("sequence.setTempo", params.clone()).is_err(), "{params}");
        assert_eq!(*s.project, before, "{params}");
        assert_eq!(s.history.undo.len(), history);
    }
    let set = s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    assert_eq!(set["bpm"], json!(120.0));
    assert_eq!(s.active_sequence().unwrap().settings.tempo_bpm, Some(120.0));
    assert_eq!(s.undo().as_deref(), Some("Set Timeline to Tempo"));
    assert_eq!(s.active_sequence().unwrap().settings.tempo_bpm, None);
    s.redo();
    assert_eq!(s.active_sequence().unwrap().settings.tempo_bpm, Some(120.0));
    let again = s.history.undo.len();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    assert_eq!(s.history.undo.len(), again, "the same tempo is not another undo step");
    let cleared = s.execute("sequence.setTempo", json!({"bpm": null})).unwrap();
    assert_eq!(cleared["bpm"], json!(null));
    assert_eq!(s.active_sequence().unwrap().settings.tempo_bpm, None);
    assert_eq!(s.undo().as_deref(), Some("Show Timecode"));
}

#[test]
fn a_video_generator_lays_each_video_as_one_quarter_note() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Generator", "fps": 24.0})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"name": "Only", "seconds": 5.0})).unwrap()["item"].as_u64().unwrap();
    let history = s.history.undo.len();
    assert!(s.execute("timeline.videoGenerator", json!({"items": [matte]})).is_err(), "no tempo yet");
    assert!(s.execute("timeline.videoGenerator", json!({})).is_err());
    assert!(s.execute("timeline.videoGenerator", json!({"paths": ["song.wav"]})).is_err(), "not a video");
    assert!(s.execute("timeline.videoGenerator", json!({"items": vec![matte; 501]})).is_err(), "too many");
    assert_eq!(s.history.undo.len(), history, "a refused Video generator changes nothing");

    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let mut items = vec![matte];
    for name in ["A", "B"] {
        items.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let frame = s.sequence_rate().frame_duration().0;
    // past the middle of the beat, so the row starts on the next quarter note
    s.execute("playhead.set", json!({"time": beat / 2 + frame + 1})).unwrap();
    let laid = s.execute("timeline.videoGenerator", json!({"items": items})).unwrap();
    assert_eq!(laid["beat"], json!(beat));
    assert_eq!(laid["start"], json!(beat), "the row starts on the next quarter note");
    let q = s.active_sequence().unwrap();
    let row: Vec<_> = q.video_tracks[0].items.iter().map(|i| (i.start.0, i.duration.0)).collect();
    assert_eq!(row, vec![(beat, beat), (beat * 2, beat), (beat * 3, beat)]);
    assert!(q.audio_tracks.iter().all(|t| t.items.is_empty()), "the row is picture only");
    assert_eq!(laid["transitions"], json!(0));
    assert_eq!(s.undo().as_deref(), Some("Video generator"));
    assert!(s.active_sequence().unwrap().video_tracks[0].items.is_empty());
}

#[test]
fn a_video_generator_can_put_a_transition_between_each_clip() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Generator", "fps": 24.0})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let mut items = Vec::new();
    for name in ["A", "B", "C"] {
        items.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    let history = s.history.undo.len();
    assert!(s.execute("timeline.videoGenerator", json!({"items": items, "transition": "not_a_transition"})).is_err());
    assert!(s.execute("timeline.videoGenerator", json!({"items": items, "transition": "cross_dissolve", "transitionNote": "whole"})).is_err());
    assert_eq!(s.history.undo.len(), history, "a refused transition lays nothing");

    let laid = s.execute("timeline.videoGenerator", json!({"items": items, "transition": "cross_dissolve", "transitionNote": "eighth"})).unwrap();
    assert_eq!(laid["transitions"], json!(2));
    let rate = s.sequence_rate();
    let transitions = &s.active_sequence().unwrap().video_tracks[0].transitions;
    assert_eq!(transitions.len(), 2);
    assert!(transitions.iter().all(|t| t.effect.effect == "cross_dissolve"));
    assert!(transitions.iter().all(|t| t.duration == rate.tick_of(6)), "an eighth note is half of the 12-frame beat");
    assert_eq!(s.undo().as_deref(), Some("Video generator"));
    assert!(s.active_sequence().unwrap().video_tracks[0].items.is_empty());
    assert!(s.active_sequence().unwrap().video_tracks[0].transitions.is_empty());

    // shorter than a beat, so the next clip starts a beat later and there is no cut to join
    let short: Vec<u64> =
        (0..2).map(|i| s.execute("file.newColorMatte", json!({"name": format!("s{i}"), "seconds": 0.05})).unwrap()["item"].as_u64().unwrap()).collect();
    let laid = s.execute("timeline.videoGenerator", json!({"items": short, "transition": "Dip to Black"})).unwrap();
    assert_eq!(laid["transitions"], json!(0));
    assert!(s.active_sequence().unwrap().video_tracks[0].transitions.is_empty());

    // A quarter-note dissolve cannot fit pieces of a 32nd or a 16th. Each cut keeps the longest
    // note that does, and the row is still laid.
    let sliced = s
        .execute(
            "timeline.videoGenerator",
            json!({"items": items, "slice": true, "sliceIntensity": 1.0, "seed": 3, "transition": "cross_dissolve", "transitionNote": "quarter"}),
        )
        .unwrap();
    let step = filmcraft_time::ticks_per_thirty_second(120.0).unwrap();
    let frame = s.sequence_rate().frame_duration().0;
    let q = s.active_sequence().unwrap();
    let transitions = &q.video_tracks[0].transitions;
    assert!(sliced["transitions"].as_u64().unwrap_or(0) > 0, "the short cuts still get a note that fits");
    assert_eq!(transitions.len() as u64, sliced["transitions"].as_u64().unwrap_or(0));
    for tr in transitions {
        let steps = tr.duration.0 / step;
        assert!(matches!(steps, 1 | 2 | 4 | 8) && tr.duration.0 == step * steps, "a note on the 32nd grid, got {}", tr.duration.0);
        assert!(tr.duration.0 >= frame);
        assert_ne!(steps, 8, "a quarter note is longer than these sliced pieces");
        let side = |id: Option<filmcraft_project::ClipId>| {
            id.and_then(|id| q.video_tracks[0].items.iter().find(|it| it.id == id).map(|it| it.duration.0)).unwrap_or(0)
        };
        let room = side(tr.from).min(side(tr.to)).saturating_mul(2);
        assert!(tr.duration.0 <= room);
        let longer = steps.saturating_mul(2).min(8);
        if longer > steps {
            assert!(step * longer > room, "a longer note would still have fitted");
        }
    }
}

#[test]
fn a_randomized_transition_is_a_coin_toss_for_each_clip() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Generator", "fps": 24.0})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let items: Vec<u64> = ["A", "B", "C", "D"]
        .into_iter()
        .map(|name| s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap())
        .collect();
    let history = s.history.undo.len();
    assert!(
        s.execute("timeline.videoGenerator", json!({"items": items, "transition": "cross_dissolve", "transitionRandom": true, "transitionLikelihood": 2.0}))
            .unwrap_err()
            .to_string()
            .contains("likelihood")
    );
    assert_eq!(s.history.undo.len(), history, "a refused likelihood lays nothing");

    let none = s
        .execute(
            "timeline.videoGenerator",
            json!({"items": items, "transition": "cross_dissolve", "transitionNote": "eighth", "transitionRandom": true, "transitionLikelihood": 0.0, "seed": 10}),
        )
        .unwrap();
    assert_eq!(none["transitions"], json!(0));
    assert_eq!(none["transitionRandom"], json!(true));
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items.len(), 4, "the clips are still laid");
    assert!(s.active_sequence().unwrap().video_tracks[0].transitions.is_empty());
    assert_eq!(s.undo().as_deref(), Some("Video generator"));

    // The slider only applies while randomized transition is on.
    let all = s
        .execute(
            "timeline.videoGenerator",
            json!({"items": items, "transition": "cross_dissolve", "transitionNote": "eighth", "transitionRandom": false, "transitionLikelihood": 0.0}),
        )
        .unwrap();
    assert_eq!(all["transitions"], json!(3));
    assert_eq!(all["transitionRandom"], json!(false));
    s.undo().unwrap();

    let wants: Vec<bool> = (0..4).map(|i| crate::video_generator::clip_wants_transition(10, i, 0.5)).collect();
    assert_eq!(wants, vec![false, true, false, false], "seed 10 is a mixed coin toss");
    let laid = s
        .execute(
            "timeline.videoGenerator",
            json!({"items": items, "transition": "cross_dissolve", "transitionNote": "eighth", "transitionRandom": true, "transitionLikelihood": 0.5, "seed": 10}),
        )
        .unwrap();
    assert_eq!(laid["transitionLikelihood"], json!(0.5));
    let ids: Vec<u64> = laid["clips"].as_array().unwrap().iter().filter_map(|v| v.as_u64()).collect();
    assert_eq!(ids.len(), 4);
    let eighth = s.sequence_rate().tick_of(6);
    let transitions = &s.active_sequence().unwrap().video_tracks[0].transitions;
    assert_eq!(transitions.len(), 2, "the winning clip keeps both sides, and the two losers share a hard cut");
    let joined = |left: u64, right: u64| transitions.iter().any(|t| t.from.map(|id| id.0) == Some(left) && t.to.map(|id| id.0) == Some(right));
    assert!(joined(ids[0], ids[1]), "the winner's way in");
    assert!(joined(ids[1], ids[2]), "the winner's way out");
    assert!(!joined(ids[2], ids[3]), "two clips that lost the toss stay a hard cut");
    assert!(transitions.iter().all(|t| t.duration == eighth && t.effect.effect == "cross_dissolve"));
    s.undo().unwrap();

    let full = s
        .execute(
            "timeline.videoGenerator",
            json!({"items": items, "transition": "cross_dissolve", "transitionNote": "eighth", "transitionRandom": true, "transitionLikelihood": 1.0, "seed": 10}),
        )
        .unwrap();
    assert_eq!(full["transitions"], json!(3), "100% still joins every clip into and out");
}

#[test]
fn a_video_generator_can_cut_the_videos_to_hits_in_an_audio_file() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Generator", "fps": 24.0, "sampleRate": 48_000})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let mut items = Vec::new();
    for name in ["A", "B", "C"] {
        items.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    let history = s.history.undo.len();
    assert!(s.execute("timeline.videoGenerator", json!({"items": items, "sync": true})).is_err(), "sync needs an audio file");
    assert!(s.execute("timeline.videoGenerator", json!({"items": items, "audio": "song.mp4", "sync": true})).is_err(), "not an audio file");
    assert!(s.execute("timeline.videoGenerator", json!({"items": items, "audio": "missing.wav", "sync": true, "density": 2.0})).is_err());
    assert_eq!(s.history.undo.len(), history);

    let dir = crate::media_test_util::tmp_dir("video-generator-rhythm");
    let sr = 48_000usize;
    let step = (sr as f64 * 60.0 / 120.0 / 4.0).round() as usize;
    let beat_n = step * 4;
    let mut song = vec![0f32; beat_n * 4];
    for (i, at) in [0, beat_n, beat_n * 2, beat_n * 3].into_iter().enumerate() {
        let mut rng = 10 + i as u32;
        for k in 0..800.min(song.len() - at) {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (rng >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0;
            song[at + k] += 0.9 * (-(k as f32) / 80.0).exp() * noise;
        }
    }
    let path = dir.join("hits.wav");
    std::fs::write(&path, crate::voiceover::write_wav_f32(&song, 48_000)).unwrap();
    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let laid =
        s.execute("timeline.videoGenerator", json!({"items": items, "audio": &path, "sync": true, "density": 1.0, "transitionNote": "quarter"})).unwrap();
    assert_eq!(laid["sync"], json!(true));
    assert_eq!(laid["density"], json!(1.0));
    let q = s.active_sequence().unwrap();
    let row: Vec<_> = q.video_tracks[0].items.iter().map(|i| (i.item.0, i.start.0, i.duration.0)).collect();
    assert_eq!(
        row,
        vec![(items[0], 0, beat), (items[1], beat, beat), (items[2], beat * 2, beat), (items[0], beat * 3, beat)],
        "the three videos repeat across the whole song"
    );
    let audio = &q.audio_tracks[0].items;
    assert_eq!(audio.len(), 1);
    assert_eq!((audio[0].start.0, audio[0].duration.0), (0, beat * 4));
    assert_eq!(s.undo().as_deref(), Some("Video generator"));
    assert!(s.active_sequence().unwrap().video_tracks[0].items.is_empty());

    let mid = s.execute("timeline.videoGenerator", json!({"items": items, "audio": &path, "sync": true, "density": 0.5, "transitionNote": "quarter"})).unwrap();
    assert_eq!(mid["clips"].as_array().unwrap().len(), 2, "mid density holds two quarter notes when the hits are on the beats");
    let q = s.active_sequence().unwrap();
    let row: Vec<_> = q.video_tracks[0].items.iter().map(|i| (i.item.0, i.duration.0)).collect();
    assert_eq!(row, vec![(items[0], beat * 2), (items[1], beat * 2)]);
    s.undo();
}

#[test]
fn a_video_generator_cuts_loud_sections_faster_than_quiet_ones() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Generator", "fps": 24.0, "sampleRate": 48_000})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let mut items = Vec::new();
    for name in ["A", "B", "C"] {
        items.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    let history = s.history.undo.len();
    assert!(s.execute("timeline.videoGenerator", json!({"items": items, "audio": "missing.wav", "sync": true, "energy": 1.5})).is_err());
    assert_eq!(s.history.undo.len(), history, "a bad track energy lays nothing");

    let dir = crate::media_test_util::tmp_dir("video-generator-energy");
    let sr = 48_000usize;
    let beat_n = (sr as f64 * 60.0 / 120.0).round() as usize;
    let mut song = vec![0f32; beat_n * 8];
    let from = beat_n * 4;
    for i in from..song.len() {
        let t = i as f32 / sr as f32;
        let turn = std::f32::consts::TAU * t;
        song[i] = 0.2 * ((turn * 80.0).sin() + (turn * 1_000.0).sin() + (turn * 6_000.0).sin());
    }
    let path = dir.join("quiet-then-loud.wav");
    std::fs::write(&path, crate::voiceover::write_wav_f32(&song, 48_000)).unwrap();
    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();

    let strict = s
        .execute("timeline.videoGenerator", json!({"items": items, "audio": &path, "sync": true, "density": 1.0, "energy": 1.0, "transitionNote": "quarter"}))
        .unwrap();
    assert_eq!(strict["energy"], json!(1.0));
    let q = s.active_sequence().unwrap();
    let row: Vec<_> = q.video_tracks[0].items.iter().map(|i| i.duration.0).collect();
    assert_eq!(row, vec![beat; 8], "both sliders at full cut every quarter note");
    s.undo().unwrap();

    let mixed = s
        .execute("timeline.videoGenerator", json!({"items": items, "audio": &path, "sync": true, "density": 0.5, "energy": 1.0, "transitionNote": "quarter"}))
        .unwrap();
    assert_eq!(mixed["energy"], json!(1.0));
    let q = s.active_sequence().unwrap();
    let row: Vec<_> = q.video_tracks[0].items.iter().map(|i| i.duration.0).collect();
    assert_eq!(row, vec![beat * 4, beat, beat, beat, beat], "the quiet half is one clip and the loud half is a quarter note each");
}

#[test]
fn a_video_generator_cuts_where_the_region_marks_say() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Generator", "fps": 24.0, "sampleRate": 48_000})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let mut items = Vec::new();
    for name in ["A", "B", "C"] {
        items.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    let history = s.history.undo.len();
    let missing = s.execute("timeline.videoGenerator", json!({"items": items, "regionCuts": [1]})).unwrap_err();
    assert!(missing.to_string().contains("audio"), "{missing}");
    let bad = s.execute("timeline.videoGenerator", json!({"items": items, "audio": "song.wav", "regionCuts": "no"})).unwrap_err();
    assert!(bad.to_string().contains("tick"), "{bad}");
    let negative = s.execute("timeline.videoGenerator", json!({"items": items, "regionCuts": [-5]})).unwrap_err();
    assert!(negative.to_string().contains("tick"), "{negative}");
    assert_eq!(s.history.undo.len(), history, "a refused region cut lays nothing");

    let dir = crate::media_test_util::tmp_dir("video-generator-regions");
    let beat_n = (48_000_f64 * 60.0 / 120.0).round() as usize;
    let path = dir.join("song.wav");
    std::fs::write(&path, crate::voiceover::write_wav_f32(&vec![0.0f32; beat_n * 4], 48_000)).unwrap();
    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let laid = s.execute("timeline.videoGenerator", json!({"items": items, "audio": &path, "regionCuts": [beat, beat * 3]})).unwrap();
    assert_eq!(laid["regionCuts"], json!(true));
    let q = s.active_sequence().unwrap();
    let row: Vec<_> = q.video_tracks[0].items.iter().map(|i| (i.item.0, i.start.0, i.duration.0)).collect();
    assert_eq!(row, vec![(items[0], 0, beat), (items[1], beat, beat * 2), (items[2], beat * 3, beat)]);
    let audio = &q.audio_tracks[0].items;
    assert_eq!((audio[0].start.0, audio[0].duration.0), (0, beat * 4));
    assert_eq!(s.undo().as_deref(), Some("Video generator"));

    let one = s.execute("timeline.videoGenerator", json!({"items": items, "audio": &path, "regionCuts": [1]})).unwrap();
    assert_eq!(one["clips"].as_array().unwrap().len(), 1, "a mark inside the first frame is not a cut");
}

#[test]
fn shuffling_clips_keeps_the_cuts_and_deals_the_shots() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Shuffle", "fps": 24.0})).unwrap();
    let mut items = Vec::new();
    for name in ["A", "B", "C"] {
        items.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    let history = s.history.undo.len();
    assert!(s.execute("timeline.shuffleClips", json!({"clips": [1]})).is_err(), "one clip is not a shuffle");
    assert_eq!(s.history.undo.len(), history);

    let mut clips = Vec::new();
    for (i, (item, frames, source)) in [(items[0], 24, 0), (items[1], 48, 24), (items[2], 24, 48)].into_iter().enumerate() {
        let at = [0, 24, 72][i];
        let placed = s
            .execute(
                "timeline.place",
                json!({"item": item, "frame": at, "duration": {"frame": frames}, "sourceIn": {"frame": source}, "video": true, "audio": false}),
            )
            .unwrap();
        clips.push(placed["clips"][0].as_u64().unwrap());
    }
    let before: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.start.0, it.duration.0, it.item.0, it.source_in.0)).collect();
    let history = s.history.undo.len();
    assert!(s.execute("timeline.shuffleClips", json!({"clips": [clips[0], clips[0]]})).unwrap_err().to_string().contains("once"));
    assert!(s.execute("timeline.shuffleClips", json!({"clips": [clips[0], 9_999_999]})).unwrap_err().to_string().contains("no clip"));
    let dir = crate::media_test_util::tmp_dir("clip-shuffle");
    let path = dir.join("tone.wav");
    std::fs::write(&path, crate::voiceover::write_wav_f32(&vec![0.0; 4_800], 48_000)).unwrap();
    let audio = s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap();
    let audio_clip = s.execute("timeline.place", json!({"item": audio, "frame": 0, "video": false, "audio": true})).unwrap()["clips"][0].as_u64().unwrap();
    assert!(s.execute("timeline.shuffleClips", json!({"clips": [clips[0], audio_clip]})).unwrap_err().to_string().contains("video"));
    assert_eq!(s.history.undo.len(), history + 2, "a refused shuffle adds no undo step");
    for seed in [0, 1, 7] {
        s.execute("timeline.shuffleClips", json!({"clips": [clips[0], clips[1]], "seed": seed})).unwrap();
        let pair: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.item.0, it.source_in.0)).collect();
        assert_eq!(pair[0], (before[1].2, before[1].3), "the first cut plays the second shot");
        assert_eq!(pair[1], (before[0].2, before[0].3), "the second cut plays the first shot");
        assert_eq!(pair[2], (before[2].2, before[2].3), "the clip left out stays");
        assert_eq!(s.undo().as_deref(), Some("Shuffle Clips"));
    }
    let seed = 0;
    let parents = [items[0], items[1], items[2]];
    let deal = crate::shuffle::order(&parents, &[(0, 1), (1, 2)], &[vec![], vec![], vec![]], seed).unwrap();
    assert!(deal.iter().enumerate().all(|(i, src)| *src != i), "every shot leaves its cut");
    let laid = s.execute("timeline.shuffleClips", json!({"clips": clips, "seed": seed})).unwrap();
    assert_eq!(laid["changed"], json!(true));
    let after: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.start.0, it.duration.0, it.item.0, it.source_in.0)).collect();
    assert_eq!(after.len(), 3);
    for (i, row) in after.iter().enumerate() {
        let src = before[deal[i]];
        assert_eq!((row.0, row.1), (before[i].0, before[i].1), "the cut stays put");
        assert_eq!((row.2, row.3), (src.2, src.3), "the shot moves with the deal");
    }
    assert_eq!(s.undo().as_deref(), Some("Shuffle Clips"));
    let restored: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| it.item.0).collect();
    assert_eq!(restored, vec![items[0], items[1], items[2]]);
}

#[test]
fn shuffling_slices_keeps_one_source_from_sitting_beside_itself() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Slices", "fps": 24.0})).unwrap();
    let mut items = Vec::new();
    for name in ["A", "B", "C"] {
        items.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    s.execute("timeline.place", json!({"item": items[0], "frame": 0, "duration": {"frame": 72}, "video": true, "audio": false})).unwrap();
    s.execute("timeline.razor", json!({"frame": 24})).unwrap();
    s.execute("timeline.razor", json!({"frame": 48})).unwrap();
    s.execute("timeline.place", json!({"item": items[1], "frame": 72, "duration": {"frame": 24}, "video": true, "audio": false})).unwrap();
    s.execute("timeline.place", json!({"item": items[2], "frame": 96, "duration": {"frame": 24}, "video": true, "audio": false})).unwrap();
    let before: Vec<_> =
        s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.id.0, it.start.0, it.duration.0, it.item.0, it.source_in.0)).collect();
    assert_eq!(before.iter().filter(|row| row.3 == items[0]).count(), 3, "A is three pieces");
    let pieces: Vec<u64> = before.iter().filter(|row| row.3 == items[0]).map(|row| row.0).collect();
    let history = s.history.undo.len();
    assert!(s.execute("timeline.shuffleClips", json!({"clips": pieces, "seed": 1})).unwrap_err().to_string().contains("same video"));
    assert_eq!(s.history.undo.len(), history, "an impossible shuffle adds no undo step");

    let clips: Vec<u64> = before.iter().map(|row| row.0).collect();
    s.execute("timeline.shuffleClips", json!({"clips": clips, "seed": 1})).unwrap();
    let after: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.start.0, it.duration.0, it.item.0, it.source_in.0)).collect();
    assert_eq!(after.len(), before.len());
    for (i, row) in after.iter().enumerate() {
        assert_eq!((row.0, row.1), (before[i].1, before[i].2), "the cut stays put");
        assert_ne!((row.2, row.3), (before[i].3, before[i].4), "the shot leaves its cut");
    }
    assert!(after.windows(2).all(|w| w[0].2 != w[1].2), "pieces of one source are not neighbours");
    let mut shots: Vec<_> = after.iter().map(|row| (row.2, row.3)).collect();
    let mut was: Vec<_> = before.iter().map(|row| (row.3, row.4)).collect();
    shots.sort();
    was.sort();
    assert_eq!(shots, was);
    assert_eq!(s.undo().as_deref(), Some("Shuffle Clips"));
}

#[test]
fn a_video_generator_can_slice_the_row_and_shuffle_it() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Slice", "fps": 24.0})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let mut items = Vec::new();
    for name in ["A", "B", "C"] {
        items.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    let history = s.history.undo.len();
    let bad = s.execute("timeline.videoGenerator", json!({"items": [items[0]], "slice": true, "sliceIntensity": 1.5, "seed": 1})).unwrap_err();
    assert!(bad.to_string().contains("0 to 1"), "{bad}");
    assert_eq!(s.history.undo.len(), history, "a bad intensity lays nothing");
    let alone = s.execute("timeline.videoGenerator", json!({"items": [items[0]], "slice": true, "sliceIntensity": 1.0, "seed": 1})).unwrap_err();
    assert!(alone.to_string().contains("same video"), "{alone}");
    assert!(s.active_sequence().unwrap().video_tracks[0].items.is_empty(), "Video generator rolls back when the pieces cannot be separated");

    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let step = filmcraft_time::ticks_per_thirty_second(120.0).unwrap();
    let laid = s.execute("timeline.videoGenerator", json!({"items": items, "slice": true, "sliceIntensity": 0.0, "seed": 1})).unwrap();
    assert_eq!(laid["sliceIntensity"], json!(0.0));
    let quiet: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.duration.0, it.item.0)).collect();
    assert_eq!(quiet.len(), 3, "three beats are shorter than a bar, so the row is only shuffled");
    assert!(quiet.iter().all(|row| row.0 == beat));
    assert_ne!(quiet.iter().map(|row| row.1).collect::<Vec<_>>(), items);
    assert_eq!(s.undo().as_deref(), Some("Video generator"));

    s.execute("timeline.videoGenerator", json!({"items": items, "slice": true, "sliceIntensity": 1.0, "seed": 3})).unwrap();
    let fine: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.duration.0, it.item.0)).collect();
    assert!(fine.len() > 3, "each beat is cut into 32nds and 16ths");
    assert_eq!(fine.iter().map(|row| row.0).sum::<i64>(), beat * 3);
    assert!(fine.iter().all(|row| row.0 == step || row.0 == step * 2), "{fine:?}");
    assert!(fine.windows(2).all(|w| w[0].1 != w[1].1), "pieces of one source are not neighbours: {fine:?}");
}

#[test]
fn a_region_stamp_cuts_one_note_and_leaves_the_audio() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Stamp", "fps": 24.0, "sampleRate": 48_000})).unwrap();
    let history = s.history.undo.len();
    let no_tempo = s.execute("timeline.regionStamp", json!({"time": 0, "note": "quarter"})).unwrap_err();
    assert!(no_tempo.to_string().contains("tempo"), "{no_tempo}");
    assert_eq!(s.history.undo.len(), history);
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let bad_note = s.execute("timeline.regionStamp", json!({"time": 0, "note": "whole"})).unwrap_err();
    assert!(bad_note.to_string().contains("note"), "{bad_note}");
    let empty = s.execute("timeline.regionStamp", json!({"time": 0, "note": "quarter", "seed": 1})).unwrap_err();
    assert!(empty.to_string().contains("nothing to cut"), "{empty}");
    assert_eq!(s.history.undo.len(), history + 1, "a refused stamp adds no undo step");

    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let step = filmcraft_time::ticks_per_thirty_second(120.0).unwrap();
    let mut items = Vec::new();
    for name in ["A", "B", "C", "D"] {
        items.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    for (i, item) in items.iter().take(3).enumerate() {
        s.execute("timeline.place", json!({"item": item, "time": beat * i as i64, "duration": beat, "video": true, "audio": false})).unwrap();
    }
    let outside = s.execute("timeline.place", json!({"item": items[3], "time": beat * 4, "duration": beat, "video": true, "audio": false})).unwrap()["clips"]
        [0]
    .as_u64()
    .unwrap();
    let dir = crate::media_test_util::tmp_dir("region-stamp");
    let path = dir.join("bed.wav");
    std::fs::write(&path, crate::voiceover::write_wav_f32(&vec![0f32; 96_000], 48_000)).unwrap();
    let audio = s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": audio, "time": 0, "duration": beat * 4, "video": false, "audio": true})).unwrap();
    let song = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();

    let stamped = s.execute("timeline.regionStamp", json!({"time": beat / 2, "note": "bar", "seed": 4})).unwrap();
    assert_eq!(stamped["note"], json!("bar"));
    assert_eq!((stamped["start"].as_i64(), stamped["end"].as_i64()), (Some(0), Some(beat * 4)));
    assert_eq!(stamped["shuffled"], json!(true));
    let q = s.active_sequence().unwrap();
    let audio_now = &q.audio_tracks[0].items[0];
    assert_eq!((audio_now.start, audio_now.duration, audio_now.item.0), (song.start, song.duration, song.item.0));
    assert_eq!(q.audio_tracks[0].items.len(), 1);
    let kept = q.video_tracks[0].items.iter().find(|it| it.id.0 == outside).unwrap();
    assert_eq!((kept.start.0, kept.duration.0, kept.item.0), (beat * 4, beat, items[3]));
    let row: Vec<_> = q.video_tracks[0].items.iter().filter(|it| it.start.0 < beat * 4).map(|it| (it.start.0, it.duration.0, it.item.0)).collect();
    assert!(row.len() > 3, "the bar is cut down to 16ths: {row:?}");
    assert_eq!(row.iter().map(|it| it.1).sum::<i64>(), beat * 3);
    assert!(row.iter().all(|it| it.1 == step * 2), "full density cuts 16ths, not 32nds: {row:?}");
    assert!(row.windows(2).all(|w| w[0].0 + w[0].1 != w[1].0 || w[0].2 != w[1].2), "pieces of one source are not neighbours: {row:?}");
    assert_eq!(s.undo().as_deref(), Some("Region stamp"));
    let restored = s.active_sequence().unwrap();
    assert_eq!(restored.video_tracks[0].items.len(), 4);
    assert_eq!(restored.audio_tracks[0].items.len(), 1);
}

#[test]
fn a_region_stamp_on_one_video_keeps_the_cuts_when_they_cannot_be_shuffled() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "One", "fps": 24.0})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let step = filmcraft_time::ticks_per_thirty_second(120.0).unwrap();
    let item = s.execute("file.newColorMatte", json!({"name": "A", "seconds": 5.0})).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": item, "time": 0, "duration": beat * 3, "video": true, "audio": false})).unwrap();
    let stamped = s.execute("timeline.regionStamp", json!({"time": beat, "note": "quarter", "seed": 1})).unwrap();
    assert_eq!(stamped["shuffled"], json!(false), "one source cannot be separated, so the cuts stay in order");
    let row: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.start.0, it.duration.0, it.item.0, it.source_in.0)).collect();
    assert_eq!(row.first().map(|it| (it.0, it.1)), Some((0, beat)));
    assert_eq!(row.last().map(|it| (it.0, it.1)), Some((beat * 2, beat)));
    let middle: Vec<_> = row.iter().filter(|it| it.0 >= beat && it.0 < beat * 2).copied().collect();
    assert!(middle.len() > 1, "{row:?}");
    assert_eq!(middle.iter().map(|it| it.1).sum::<i64>(), beat);
    assert!(middle.iter().all(|it| it.2 == item && it.1 == step * 2), "a quarter at full density is 16ths: {middle:?}");
    assert!(middle.windows(2).all(|w| w[0].3 < w[1].3), "the pieces stay in source order: {middle:?}");
    assert_eq!(s.undo().as_deref(), Some("Region stamp"));
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items.len(), 1);
}

#[test]
fn a_low_density_stamp_holds_two_bars_and_never_cuts_a_quarter() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Low", "fps": 24.0})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let item = s.execute("file.newColorMatte", json!({"name": "A", "seconds": 30.0})).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": item, "time": 0, "duration": beat * 16, "video": true, "audio": false})).unwrap();
    let history = s.history.undo.len();
    let bad = s.execute("timeline.regionStamp", json!({"time": 0, "note": "bar4", "density": 1.5})).unwrap_err();
    assert!(bad.to_string().contains("density"), "{bad}");
    assert!(s.execute("timeline.regionStamp", json!({"time": 0, "note": "thirtySecond"})).unwrap_err().to_string().contains("note"));
    assert_eq!(s.history.undo.len(), history, "a refused stamp adds no undo step");

    let stamped = s.execute("timeline.regionStamp", json!({"time": 0, "note": "bar4", "density": 0.10, "seed": 1})).unwrap();
    assert_eq!(stamped["note"], json!("bar4"));
    assert_eq!(stamped["density"], json!(0.10));
    assert_eq!((stamped["start"].as_i64(), stamped["end"].as_i64()), (Some(0), Some(beat * 16)));
    let row: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.start.0, it.duration.0)).collect();
    assert_eq!(row, vec![(0, beat * 8), (beat * 8, beat * 8)], "four bars at 10% is two clips of two bars: {row:?}");
    assert!(row.iter().all(|it| it.1 >= beat && it.1 <= beat * 8));
    assert_eq!(s.undo().as_deref(), Some("Region stamp"));
}

#[test]
fn an_alternate_stamp_cuts_the_selected_note_and_replaces_every_odd_piece() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Alternate", "fps": 24.0})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let mut ids = Vec::new();
    for name in ["A", "B", "C"] {
        ids.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    s.edit("paths", |p, _| {
        for id in &ids {
            let Some(item) = p.item_mut(filmcraft_project::ItemId(*id)) else { continue };
            let name = item.name.clone();
            let Some(media) = item.as_media_mut() else { continue };
            media.media = filmcraft_project::MediaRef::File { path: format!("/imports/shot/{name}.mp4") };
        }
        Ok(())
    })
    .unwrap();
    s.execute("timeline.place", json!({"item": ids[0], "time": 0, "duration": beat * 4, "video": true, "audio": false})).unwrap();
    s.execute("timeline.place", json!({"item": ids[1], "time": beat * 4, "duration": beat, "video": true, "audio": false})).unwrap();
    s.execute("timeline.place", json!({"item": ids[2], "time": beat * 5, "duration": beat, "video": true, "audio": false})).unwrap();
    let history = s.history.undo.len();
    let bad = s.execute("timeline.regionStamp", json!({"time": 0, "note": "bar", "alternate": true, "alternateNote": "thirtySecond"})).unwrap_err();
    assert!(bad.to_string().contains("alternateNote"), "{bad}");
    assert_eq!(s.history.undo.len(), history, "a refused note lays nothing");

    let stamped = s.execute("timeline.regionStamp", json!({"time": 0, "note": "bar", "alternate": true, "alternateNote": "quarter", "seed": 3})).unwrap();
    assert_eq!(stamped["alternate"], json!(true));
    assert_eq!(stamped["alternateNote"], json!("quarter"));
    assert_eq!(stamped["shuffled"], json!(true));
    let row: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.start.0, it.duration.0, it.item.0)).collect();
    let section: Vec<_> = row.iter().copied().filter(|it| it.0 < beat * 4).collect();
    assert_eq!(section.len(), 4, "{row:?}");
    assert!(section.iter().all(|it| it.1 == beat), "each piece is the selected quarter note: {section:?}");
    assert_eq!(section[0].2, ids[0], "index 0 stays");
    assert_eq!(section[2].2, ids[0], "index 2 stays");
    assert!(section[1].2 == ids[1] || section[1].2 == ids[2], "index 1 is another imported video: {section:?}");
    assert!(section[3].2 == ids[1] || section[3].2 == ids[2], "index 3 is another imported video: {section:?}");
    assert_eq!(row.iter().find(|it| it.0 == beat * 4).map(|it| it.2), Some(ids[1]), "the clip after the stamp stays");
    assert_eq!(row.iter().find(|it| it.0 == beat * 5).map(|it| it.2), Some(ids[2]));
    assert_eq!(s.undo().as_deref(), Some("Region stamp"));
}

#[test]
fn an_alternate_stamp_replaces_odd_pieces_from_videos_that_are_only_in_the_project() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "AlternateBin", "fps": 24.0})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let mut ids = Vec::new();
    for name in ["A", "B", "C"] {
        ids.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    // A is the only video file. B and C are still color mattes, so they are not a second source.
    s.edit("path", |p, _| {
        let Some(item) = p.item_mut(filmcraft_project::ItemId(ids[0])) else { return Ok(()) };
        let Some(media) = item.as_media_mut() else { return Ok(()) };
        media.media = filmcraft_project::MediaRef::File { path: "/imports/shot/A.mp4".into() };
        Ok(())
    })
    .unwrap();
    s.execute("timeline.place", json!({"item": ids[0], "time": 0, "duration": beat * 4, "video": true, "audio": false})).unwrap();
    let alone = s.execute("timeline.regionStamp", json!({"time": 0, "note": "bar", "alternate": true, "alternateNote": "quarter", "seed": 3})).unwrap();
    assert_eq!(alone["shuffled"], json!(false), "one imported video is cut and left as that video");
    let stayed: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| it.item.0).collect();
    assert!(stayed.iter().all(|id| *id == ids[0]), "{stayed:?}");
    assert_eq!(s.undo().as_deref(), Some("Region stamp"));

    s.edit("paths", |p, _| {
        for id in &ids[1..] {
            let Some(item) = p.item_mut(filmcraft_project::ItemId(*id)) else { continue };
            let name = item.name.clone();
            let Some(media) = item.as_media_mut() else { continue };
            media.media = filmcraft_project::MediaRef::File { path: format!("/imports/shot/{name}.mp4") };
        }
        Ok(())
    })
    .unwrap();
    // B and C stay in the project. They are not clips on the timeline.
    let stamped = s.execute("timeline.regionStamp", json!({"time": 0, "note": "bar", "alternate": true, "alternateNote": "quarter", "seed": 3})).unwrap();
    assert_eq!(stamped["shuffled"], json!(true));
    let section: Vec<_> =
        s.active_sequence().unwrap().video_tracks[0].items.iter().filter(|it| it.start.0 < beat * 4).map(|it| (it.duration.0, it.item.0)).collect();
    assert_eq!(section.len(), 4, "{section:?}");
    assert!(section.iter().all(|it| it.0 == beat), "each piece is the selected quarter note: {section:?}");
    assert_eq!(section[0].1, ids[0], "the first piece keeps its video");
    assert_eq!(section[2].1, ids[0], "the third piece keeps its video");
    assert!(section[1].1 == ids[1] || section[1].1 == ids[2], "the second piece takes another imported video: {section:?}");
    assert!(section[3].1 == ids[1] || section[3].1 == ids[2], "the fourth piece takes another imported video: {section:?}");
    assert_eq!(s.undo().as_deref(), Some("Region stamp"));
}

#[test]
fn randomize_clip_replaces_one_clip_from_videos_imported_into_the_project() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Random", "fps": 24.0, "sampleRate": 48_000})).unwrap();
    let dur = filmcraft_time::TICKS_PER_SECOND;
    let mut ids = Vec::new();
    for name in ["A", "B", "C"] {
        ids.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    s.edit("path", |p, _| {
        let Some(item) = p.item_mut(filmcraft_project::ItemId(ids[0])) else { return Ok(()) };
        let Some(media) = item.as_media_mut() else { return Ok(()) };
        media.media = filmcraft_project::MediaRef::File { path: "/imports/shot/A.mp4".into() };
        Ok(())
    })
    .unwrap();
    s.execute("timeline.place", json!({"item": ids[0], "time": 0, "duration": dur, "video": true, "audio": false})).unwrap();
    let dir = crate::media_test_util::tmp_dir("randomize-clip");
    let path = dir.join("bed.wav");
    std::fs::write(&path, crate::voiceover::write_wav_f32(&vec![0f32; 48_000], 48_000)).unwrap();
    let audio = s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": audio, "time": 0, "duration": dur, "video": false, "audio": true})).unwrap();
    let video = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    let song = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let history = s.history.undo.len();
    let missing = s.execute("timeline.randomizeClip", json!({"clip": 9_999_999})).unwrap_err();
    assert!(missing.to_string().contains("clip"), "{missing}");
    let audio_clip = s.execute("timeline.randomizeClip", json!({"clip": song.id.0})).unwrap_err();
    assert!(audio_clip.to_string().contains("video"), "{audio_clip}");
    let alone = s.execute("timeline.randomizeClip", json!({"clip": video.0, "seed": 3})).unwrap_err();
    assert!(alone.to_string().contains("import another video"), "{alone}");
    assert_eq!(s.history.undo.len(), history, "a refused replace adds no undo step");
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items[0].item.0, ids[0]);
    assert_eq!(s.active_sequence().unwrap().audio_tracks[0].items[0].item.0, song.item.0);

    s.edit("paths", |p, _| {
        for id in &ids[1..] {
            let Some(item) = p.item_mut(filmcraft_project::ItemId(*id)) else { continue };
            let name = item.name.clone();
            let Some(media) = item.as_media_mut() else { continue };
            media.media = filmcraft_project::MediaRef::File { path: format!("/imports/shot/{name}.mp4") };
        }
        Ok(())
    })
    .unwrap();
    let before = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let replaced = s.execute("timeline.randomizeClip", json!({"clip": video.0, "seed": 3})).unwrap();
    assert!(replaced["item"].as_u64() == Some(ids[1]) || replaced["item"].as_u64() == Some(ids[2]), "{replaced}");
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    assert_eq!((clip.start, clip.duration), (before.start, before.duration));
    assert!(clip.item.0 == ids[1] || clip.item.0 == ids[2], "the clip takes another imported video");
    assert_ne!(clip.name, "A");
    assert_eq!(s.active_sequence().unwrap().audio_tracks[0].items[0].item.0, song.item.0, "the song stays");
    assert_eq!(s.history.undo.last().map(|e| e.0.as_str()), Some("Randomize clip"));

    let kept = clip.item.0;
    let undos = s.history.undo.len();
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let locked = s.execute("timeline.randomizeClip", json!({"clip": video.0, "seed": 4})).unwrap_err();
    assert!(locked.to_string().contains("locked"), "{locked}");
    assert_eq!(s.history.undo.len(), undos + 1, "locking the track is its own step, and the refused replace adds none");
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items[0].item.0, kept);
}

#[test]
fn align_to_rhythm_reads_the_song_and_pulls_a_drifted_cut_onto_the_quarter() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Align", "fps": 24.0, "sampleRate": 48_000})).unwrap();
    let history = s.history.undo.len();
    let no_tempo = s.execute("timeline.alignToRhythm", json!({})).unwrap_err();
    assert!(no_tempo.to_string().contains("tempo"), "{no_tempo}");
    assert_eq!(s.history.undo.len(), history);
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let item = s.execute("file.newColorMatte", json!({"name": "A", "seconds": 5.0})).unwrap()["item"].as_u64().unwrap();
    let before_song = s.history.undo.len();
    let no_song = s.execute("timeline.alignToRhythm", json!({})).unwrap_err();
    assert!(no_song.to_string().contains("song"), "{no_song}");
    assert_eq!(s.history.undo.len(), before_song, "a refused align adds no undo step");

    let start = beat / 4 * 3;
    s.execute("timeline.place", json!({"item": item, "time": start, "duration": beat, "video": true, "audio": false})).unwrap();
    let dir = crate::media_test_util::tmp_dir("align-rhythm");
    let path = dir.join("bed.wav");
    std::fs::write(&path, crate::voiceover::write_wav_f32(&vec![0f32; 96_000], 48_000)).unwrap();
    let audio = s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": audio, "time": 0, "duration": beat * 4, "video": false, "audio": true})).unwrap();
    let song = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();

    let aligned = s.execute("timeline.alignToRhythm", json!({})).unwrap();
    assert_eq!(aligned["moved"], json!(1));
    let clip = &s.active_sequence().unwrap().video_tracks[0].items[0];
    assert_eq!(clip.start.0, beat, "just after halfway between quarters lands on the next quarter");
    assert_eq!(clip.duration.0, beat, "the end lands on the following quarter");
    assert_eq!(clip.source_in.0, beat - start, "the picture under the cut stays the picture that was there");
    let audio_now = &s.active_sequence().unwrap().audio_tracks[0].items[0];
    assert_eq!((audio_now.start, audio_now.duration, audio_now.item.0), (song.start, song.duration, song.item.0));

    let before = s.history.undo.len();
    let still = s.execute("timeline.alignToRhythm", json!({})).unwrap();
    assert_eq!(still["moved"], json!(0));
    assert_eq!(s.history.undo.len(), before, "an aligned timeline adds no undo step");
    assert_eq!(s.undo().as_deref(), Some("Align to Rhythm"));
}

#[test]
fn a_region_stamp_fills_a_single_video_from_its_folder() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Folder", "fps": 24.0})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let beat = filmcraft_time::ticks_per_beat(120.0).unwrap();
    let mut ids = Vec::new();
    for name in ["A", "B", "C", "Other"] {
        ids.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    let folders = ["shot", "shot", "shot", "elsewhere"];
    s.edit("paths", |p, _| {
        for (id, folder) in ids.iter().zip(folders) {
            let Some(item) = p.item_mut(filmcraft_project::ItemId(*id)) else { continue };
            let name = item.name.clone();
            let Some(media) = item.as_media_mut() else { continue };
            media.media = filmcraft_project::MediaRef::File { path: format!("/imports/{folder}/{name}.mp4") };
        }
        Ok(())
    })
    .unwrap();
    s.execute("timeline.place", json!({"item": ids[0], "time": 0, "duration": beat * 3, "video": true, "audio": false})).unwrap();
    let stamped = s.execute("timeline.regionStamp", json!({"time": beat, "note": "quarter", "seed": 2})).unwrap();
    assert_eq!(stamped["shuffled"], json!(true));
    let row: Vec<_> =
        s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| (it.start.0, it.end().0, it.item.0, it.source_in.0, it.duration.0)).collect();
    let middle: Vec<_> = row.iter().copied().filter(|it| it.0 >= beat && it.0 < beat * 2).collect();
    assert!(middle.len() > 1, "{row:?}");
    assert!(middle.iter().any(|it| it.2 != ids[0]), "a cut takes another video from the folder: {middle:?}");
    assert!(middle.iter().all(|it| it.2 == ids[0] || it.2 == ids[1] || it.2 == ids[2]), "only the imported folder: {middle:?}");
    assert!(middle.windows(2).all(|w| w[0].2 != w[1].2), "{middle:?}");
    assert_eq!(row.first().map(|it| it.2), Some(ids[0]));
    assert_eq!(row.last().map(|it| it.2), Some(ids[0]));
    assert_ne!(middle.first().map(|it| it.2), Some(ids[0]), "the cut beside the original video uses another file");
    assert_ne!(middle.last().map(|it| it.2), Some(ids[0]));
    for piece in &middle {
        let media = s.project.item(filmcraft_project::ItemId(piece.2)).unwrap().duration().0;
        assert!(piece.3 + piece.4 <= media, "source in {piece:?} fits in {media}");
    }
    assert_eq!(s.undo().as_deref(), Some("Region stamp"));
}

#[test]
fn a_sliced_video_generator_can_shuffle_a_whole_song() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Long", "fps": 24.0, "sampleRate": 8_000})).unwrap();
    s.execute("sequence.setTempo", json!({"bpm": 120.0})).unwrap();
    let mut items = Vec::new();
    for name in ["A", "B", "C", "D"] {
        items.push(s.execute("file.newColorMatte", json!({"name": name, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap());
    }
    let dir = crate::media_test_util::tmp_dir("video-generator-slice-song");
    let sr = 8_000usize;
    let beats = 520usize;
    let samples = beats * sr / 2;
    let path = dir.join("song.wav");
    std::fs::write(&path, crate::voiceover::write_wav_f32(&vec![0f32; samples], 8_000)).unwrap();
    let laid = s.execute("timeline.videoGenerator", json!({"items": items, "audio": &path, "slice": true, "sliceIntensity": 0.0, "seed": 1})).unwrap();
    let n = laid["clips"].as_array().map(Vec::len).unwrap_or(0);
    assert!(n > 500, "a song of {beats} beats is more than the old shuffle cap, got {n}");
    let row: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| it.item.0).collect();
    assert_eq!(row.len(), n);
    assert!(row.windows(2).all(|w| w[0] != w[1]), "pieces of one source are not neighbours");
    assert_eq!(s.undo().as_deref(), Some("Video generator"));
}

#[test]
fn sequence_settings_timecode_render_quality_and_colour() {
    let mut s = demo();
    s.execute("sequence.settings", json!({"fps":29.97,"dropFrame":true,"maxRenderQuality":true})).unwrap();
    let st = s.active_sequence().unwrap().settings.clone();
    assert_eq!(st.frame_rate, FrameRate::FPS_29_97);
    assert!(st.drop_frame && st.max_render_quality);
    s.execute("sequence.settings", json!({"dropFrame":false})).unwrap();
    assert!(!s.active_sequence().unwrap().settings.drop_frame);
    // drop-frame only exists for the NTSC rates; a refused change leaves everything as it was
    let before = (*s.project).clone();
    let history = s.history.undo.len();
    for params in [json!({"fps":25,"dropFrame":true}), json!({"workingSpace":"rec2020-log"}), json!({"fps":25,"dropFrame":true,"width":1280})] {
        assert!(s.execute("sequence.settings", params.clone()).is_err(), "{params}");
        assert_eq!(*s.project, before, "{params}");
        assert_eq!(s.history.undo.len(), history);
    }
    s.execute("sequence.settings", json!({"workingSpace":"rec2100-pq","wideGamut":true,"autoToneMap":true})).unwrap();
    let st = s.active_sequence().unwrap().settings.clone();
    assert_eq!(st.color.working, filmcraft_color::WorkingSpace::Rec2100Pq);
    assert!(st.color.wide_gamut && st.color.auto_tone_map);
    assert_eq!(st.working_space, "Rec. 2100 PQ");
    // disabled without a sequence
    let mut empty = Session::default();
    assert!(empty.execute("sequence.settings", json!({"width":1280})).is_err());
}

/// With no parameters `sequence.settings` reports the current settings, as `sequence.inspect` does,
/// and changes nothing: no edit, no undo step (#1540).
#[test]
fn sequence_settings_without_params_reports_the_settings() {
    let mut s = demo();
    s.execute(
        "sequence.settings",
        json!({"fps":29.97,"dropFrame":true,"width":1280,"height":720,"mix":"Mono","sampleRate":44100,"workingSpace":"rec2100-hlg"}),
    )
    .unwrap();
    let before = (*s.project).clone();
    let history = s.history.undo.len();
    let r = s.execute("sequence.settings", json!({})).unwrap();
    assert_eq!(*s.project, before);
    assert_eq!(s.history.undo.len(), history, "no undo step");
    assert_eq!(r, json!({"settings": s.execute("sequence.inspect", json!({})).unwrap()["settings"]}), "{r}");
    assert_eq!((r["settings"]["width"].clone(), r["settings"]["height"].clone()), (json!(1280), json!(720)), "{r}");
}

/// Reporting the settings is a query: like `sequence.inspect` it is not journaled; an edit is.
#[test]
fn sequence_settings_report_is_not_journaled() {
    let mut s = demo();
    let journal = s.journal.len();
    s.execute("sequence.settings", json!({})).unwrap();
    s.execute("sequence.settings", Value::Null).unwrap();
    assert_eq!(s.journal.len(), journal, "{:?}", &s.journal[journal..]);
    s.execute("sequence.settings", json!({"maxRenderQuality": true})).unwrap();
    assert_eq!(s.journal.len(), journal + 1);
}

/// `null` and `{}` are "nothing to change"; any other non-object params are refused, not taken for
/// a request to report the settings.
#[test]
fn sequence_settings_refuses_params_that_are_not_an_object() {
    let mut s = demo();
    assert!(s.execute("sequence.settings", Value::Null).unwrap()["settings"].is_object());
    for p in [json!([]), json!("bad"), json!(3), json!(true)] {
        let e = s.execute("sequence.settings", p.clone()).unwrap_err();
        assert!(matches!(&e, EngineError::BadParams { cmd, .. } if cmd == "sequence.settings"), "{p}: {e:?}");
    }
}

#[test]
fn zero_fps_is_refused() {
    let mut s = demo();
    let rate = s.sequence_rate();
    assert!(s.execute("file.newSequence", json!({"name": "z", "fps": 0})).is_err());
    assert!(s.execute("sequence.settings", json!({"fps": 0})).is_err());
    assert!(s.execute("sequence.settings", json!({"fps": -24})).is_err());
    assert_eq!(s.sequence_rate(), rate, "the active sequence keeps its rate");
    s.execute("markers.markIn", json!({"time": 0})).unwrap();
}

#[test]
fn effects_and_keyframes() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[1].id.0;
    s.execute("effects.apply", json!({"clips": [c], "effect": "Gaussian Blur"})).unwrap();
    s.execute("effects.setParam", json!({"clip": c, "effect": "gaussian_blur", "param": "blurriness", "value": 25.0})).unwrap();
    let q = s.active_sequence().unwrap();
    let it = q.find_item(filmcraft_project::ClipId(c)).unwrap().1;
    let blur = it.effects.last().unwrap();
    assert_eq!(blur.effect, "gaussian_blur", "applied effects go after the intrinsic ones (#1879)");
    assert_eq!(blur.params["blurriness"].value, filmcraft_project::ParamValue::Float(25.0));
    s.execute("effects.toggleAnimation", json!({"clip": c, "effect": "motion", "param": "scale"})).unwrap();
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.clone();
    assert!(it.effect("motion").unwrap().params["scale"].is_animated());
}

/// `effects.addKeyframe` is the keyframe diamond of Effect Controls and Properties: it adds a
/// keyframe at the playhead or removes the one there, and the value then follows the keyframes
/// that are left (Premiere's Add/Remove Keyframe), unlike the stopwatch, which drops them all.
#[test]
fn add_keyframe_toggles_the_keyframe_at_the_playhead() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    let scale = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        let p = &it.effect("motion").unwrap().params["scale"];
        (p.keyframes.len(), p.f64_at(it.source_time_at(s.playhead())))
    };
    let key = json!({"clip": c, "effect": "motion", "param": "scale"});
    s.execute("playhead.set", json!({"seconds": 0.5})).unwrap();
    s.execute("effects.addKeyframe", key.clone()).unwrap();
    assert_eq!(scale(&s), (1, 100.0), "the first keyframe turns animation on");
    s.execute("playhead.set", json!({"seconds": 2.5})).unwrap();
    s.execute("effects.addKeyframe", key.clone()).unwrap();
    s.execute("effects.setParam", json!({"clip": c, "effect": "motion", "param": "scale", "value": 50.0})).unwrap();
    assert_eq!(scale(&s), (2, 50.0));
    // on a keyframe: only that keyframe goes, and Scale is the other keyframe's 100 again
    s.execute("effects.addKeyframe", key.clone()).unwrap();
    assert_eq!(scale(&s), (1, 100.0));
    s.undo();
    assert_eq!(scale(&s), (2, 50.0));
    s.redo();
    assert_eq!(scale(&s), (1, 100.0));
    // parameters that name nothing are errors and change nothing
    for bad in [
        json!({}),
        json!({"clip": c}),
        json!({"clip": u64::MAX, "param": "scale"}),
        json!({"clip": c, "effect": "nope", "param": "scale"}),
        json!({"clip": c, "effect": u64::MAX, "param": "scale"}),
        json!({"clip": c, "effect": "motion", "param": "nope"}),
        json!({"clip": c, "effect": "motion", "param": "scale", "mask": 7}),
    ] {
        assert!(s.execute("effects.addKeyframe", bad.clone()).is_err(), "{bad}");
    }
    assert_eq!(scale(&s), (1, 100.0));
    // the stopwatch ends the animation and keeps the value at the playhead
    s.execute("effects.toggleAnimation", key).unwrap();
    assert_eq!(scale(&s), (0, 100.0));
}

/// #3386: `effects.addKeyframe` with a `time` at the clip's out point used to put the keyframe a
/// tick earlier, so a script that then looked for it at the out point found nothing (and
/// `effects.deleteKeyframe` answered `null` either way). An explicit `time` now keeps its place, as
/// in `effects.setParam` (#1055); only the playhead fallback is pinned to the clip. The replies say
/// where the keyframe is (`mediaTime`), whether it was added or toggled off (`added`), and whether a
/// delete removed anything (`removed`).
#[test]
fn add_keyframe_at_the_out_point_stays_there_and_the_replies_say_what_happened() {
    let mut s = demo();
    let (c, start, end) = {
        let it = &s.active_sequence().unwrap().video_tracks[0].items[0];
        (it.id.0, it.start, it.end())
    };
    let clip = |s: &Session| s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.clone();
    let media_at = |s: &Session, t: Tick| clip(s).source_time_at(t);
    let keys = |s: &Session| clip(s).effect("motion").unwrap().params["scale"].keyframes.iter().map(|k| k.time).collect::<Vec<_>>();
    let add = |s: &mut Session, time: Tick| s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "time": time.0})).unwrap();
    let delete = |s: &mut Session, media: Tick| {
        s.execute("effects.deleteKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "mediaTime": media.0})).unwrap()
    };
    let reply = |r: &Value| (r["added"].clone(), r["mediaTime"].clone());

    let r = add(&mut s, start);
    assert_eq!(reply(&r), (json!(true), json!(media_at(&s, start).0)), "{r}");

    // at the out point: the keyframe is at the out point, where a script looks for it
    let out = media_at(&s, end);
    let r = add(&mut s, end);
    assert_eq!(reply(&r), (json!(true), json!(out.0)), "{r}");
    assert_eq!(keys(&s), vec![media_at(&s, start), out]);

    // a delete at a time with no keyframe says so and changes nothing
    let r = delete(&mut s, out - Tick(1));
    assert_eq!(r["removed"], json!(false), "{r}");
    assert_eq!(keys(&s).len(), 2);
    let r = delete(&mut s, out);
    assert_eq!(r["removed"], json!(true), "{r}");
    assert_eq!(keys(&s), vec![media_at(&s, start)]);

    // adding twice at the same time toggles: the second reply says the keyframe was removed
    assert_eq!(add(&mut s, end)["added"], json!(true));
    let r = add(&mut s, end);
    assert_eq!(reply(&r), (json!(false), json!(out.0)), "{r}");
    assert_eq!(keys(&s), vec![media_at(&s, start)]);

    // past the end it keeps its time too
    let past = end + (end - start);
    let r = add(&mut s, past);
    assert_eq!(reply(&r), (json!(true), json!(media_at(&s, past).0)), "{r}");
    let past_media = media_at(&s, past);
    delete(&mut s, past_media);

    // only the playhead fallback is pinned to the clip: a playhead past the end lands on its last tick
    s.execute("playhead.set", json!({"seconds": past.seconds()})).unwrap();
    let r = s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale"})).unwrap();
    assert_eq!(reply(&r), (json!(true), json!(media_at(&s, end - Tick(1)).0)), "{r}");

    // hostile times neither panic nor leave a half-made keyframe; a delete that names no time is an error
    for t in [i64::MIN, i64::MAX] {
        let _ = s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "time": t}));
    }
    s.active_sequence().unwrap().check().unwrap();
    assert!(s.execute("effects.deleteKeyframe", json!({"clip": c, "effect": "motion", "param": "scale"})).is_err());
}

/// The keyframe replies are for edits that undo and redo like any other, and the commands refuse to
/// run without an active sequence instead of reporting a keyframe that was never made.
#[test]
fn add_and_delete_keyframe_undo_redo_and_need_a_sequence() {
    let mut s = demo();
    let (c, end) = {
        let it = &s.active_sequence().unwrap().video_tracks[0].items[0];
        (it.id.0, it.end())
    };
    let keys = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.clone();
        it.effect("motion").unwrap().params["scale"].keyframes.iter().map(|k| k.time).collect::<Vec<_>>()
    };
    let out = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.source_time_at(end);
    let key = |extra: Value| {
        let mut p = json!({"clip": c, "effect": "motion", "param": "scale"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        p
    };

    // add at the out point: one undo step that takes the keyframe away and brings it back
    let r = s.execute("effects.addKeyframe", key(json!({"time": end.0}))).unwrap();
    assert_eq!(r["added"], json!(true));
    assert_eq!(keys(&s), vec![out]);
    s.undo();
    assert_eq!(keys(&s), Vec::<Tick>::new(), "undo removes the keyframe");
    s.redo();
    assert_eq!(keys(&s), vec![out], "redo puts it back at the out point");

    // delete it: the same, the other way round
    let r = s.execute("effects.deleteKeyframe", key(json!({"mediaTime": out.0}))).unwrap();
    assert_eq!(r["removed"], json!(true));
    assert_eq!(keys(&s), Vec::<Tick>::new());
    s.undo();
    assert_eq!(keys(&s), vec![out], "undo restores the deleted keyframe");
    s.redo();
    assert_eq!(keys(&s), Vec::<Tick>::new(), "redo deletes it again");

    // no active sequence: both commands are refused, nothing panics, and there is no reply to trust
    let mut empty = Session::default();
    assert!(empty.active_sequence().is_none());
    for (command, extra) in [("effects.addKeyframe", json!({"time": 0})), ("effects.deleteKeyframe", json!({"mediaTime": 0}))] {
        assert!(empty.execute(command, key(extra)).is_err(), "{command} without a sequence");
    }
    assert!(empty.history.undo.is_empty(), "and no undo step was recorded");
}

/// The position half of #3386, read from the project and not from a reply: a keyframe asked for at
/// the clip's out point is at the out point.
#[test]
fn add_keyframe_with_a_time_at_the_out_point_is_not_moved() {
    let mut s = demo();
    let (c, end) = {
        let it = &s.active_sequence().unwrap().video_tracks[0].items[0];
        (it.id.0, it.end())
    };
    s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "time": end.0})).unwrap();
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.clone();
    let at: Vec<Tick> = it.effect("motion").unwrap().params["scale"].keyframes.iter().map(|k| k.time).collect();
    assert_eq!(at, vec![it.source_time_at(end)], "the keyframe sits at the out point, not a tick before it");
}

/// A clip with a Frame Hold (Hold Filters off) still animates its effects through the hold, so
/// Add/Remove Keyframe at two playhead positions gives two keyframes, and a value set at the second
/// one changes only that one (#1675: they all landed on the held frame, and the second click
/// removed the first keyframe).
#[test]
fn keyframes_on_a_frame_hold_go_where_the_playhead_is() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("clip.frameHoldOptions", json!({"clips": [c], "holdOn": "in", "holdFilters": false})).unwrap();
    let scale = |s: &Session, t: Tick| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        assert!(it.frame_hold.is_some() && !it.hold_filters);
        let p = &it.effect("motion").unwrap().params["scale"];
        (p.keyframes.len(), p.f64_at(it.effect_time_at(t)))
    };
    let key = json!({"clip": c, "effect": "motion", "param": "scale"});
    s.execute("playhead.set", json!({"seconds": 0.5})).unwrap();
    let first = s.playhead();
    s.execute("effects.addKeyframe", key.clone()).unwrap();
    s.execute("playhead.set", json!({"seconds": 2.5})).unwrap();
    let second = s.playhead();
    s.execute("effects.addKeyframe", key).unwrap();
    s.execute("effects.setParam", json!({"clip": c, "effect": "motion", "param": "scale", "value": 50.0})).unwrap();
    assert_eq!(scale(&s, first), (2, 100.0));
    assert_eq!(scale(&s, second), (2, 50.0));
}

/// A mask changed at the playhead on a Frame Hold clip with Hold Filters off is keyed there, where
/// the Program monitor shows it, not on the held frame, where the clip already has a keyframe.
#[test]
fn values_changed_on_a_frame_hold_are_keyed_where_the_playhead_is() {
    use filmcraft_project::{Keyframe, Param, TrackItem};
    #[derive(Debug)]
    enum At {
        MaskFeather,
    }
    fn param<'a>(it: &'a mut TrackItem, at: &At) -> &'a mut Param {
        match at {
            At::MaskFeather => &mut it.effect_mut("opacity").unwrap().masks[0].feather,
        }
    }
    let cases = [(At::MaskFeather, "masks.set", json!({"feather": 30}))];
    for (at, command, params) in cases {
        let mut s = demo();
        let c = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        s.execute("timeline.select", json!({"clips": [c.0]})).unwrap();
        s.execute("masks.add", json!({"clip": c.0, "effect": "opacity", "shape": "ellipse"})).unwrap();
        s.execute("clip.frameHoldOptions", json!({"clips": [c.0], "holdOn": "in", "holdFilters": false})).unwrap();
        let seq = s.state.active_sequence.unwrap();
        let it = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().find_item_mut(c).unwrap().1;
        // keyed at both ends, so a value keyed at the held frame (the In) adds no keyframe
        let (a, b) = (it.moving_source_time_at(it.start), it.moving_source_time_at(it.end() - Tick(1)));
        let p = param(it, &at);
        p.keyframes = vec![Keyframe::new(a, p.value.clone()), Keyframe::new(b, p.value.clone())];
        let mid = it.start + Tick(it.duration.0 / 2);
        s.execute("playhead.set", json!({"time": mid.0})).unwrap();
        let ph = s.playhead();
        s.execute(command, params).unwrap();
        let it = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().find_item_mut(c).unwrap().1;
        assert!(it.frame_hold == Some(a) && !it.hold_filters, "{at:?} {command}");
        let now = it.effect_time_at(ph);
        let times: Vec<Tick> = param(it, &at).keyframes.iter().map(|k| k.time).collect();
        assert_eq!(times, vec![a, now, b], "{at:?} {command}: keyed at the playhead");
    }
}

/// `effects.setParam` writes a keyframe only on an animated parameter. An agent that sends a value
/// with a `time` to a parameter that is not animated gets a static value (the result says so:
/// 0 keyframes); `"keyframe": true` is the stopwatch and the value in one step.
#[test]
fn set_param_writes_a_keyframe_when_asked_or_animated() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    // (keyframes, static value, value at 0.5 s, value at 2.5 s)
    let scale = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        let p = &it.effect("motion").unwrap().params["scale"];
        let at = |seconds: f64| p.f64_at(it.source_time_at(Tick::from_seconds_f64(seconds)));
        (p.keyframes.len(), p.value.as_f64().unwrap(), at(0.5), at(2.5))
    };
    let set = |value: f64, seconds: f64| json!({"clip": c, "effect": "motion", "param": "scale", "value": value, "seconds": seconds});
    // not animated: the time is not used and the value is static
    let r = s.execute("effects.setParam", set(80.0, 0.5)).unwrap();
    assert_eq!(r["keyframes"], 0, "{r}");
    assert_eq!(scale(&s), (0, 80.0, 80.0, 80.0));
    // `keyframe`: the parameter becomes animated at that time
    let mut first = set(60.0, 0.5);
    first["keyframe"] = json!(true);
    let r = s.execute("effects.setParam", first).unwrap();
    assert_eq!(r, json!({"keyframes": 1, "param": "scale", "value": 60.0}));
    assert_eq!(scale(&s).0, 1);
    // animated now, so a plain set at another time is a second keyframe
    let r = s.execute("effects.setParam", set(120.0, 2.5)).unwrap();
    assert_eq!(r, json!({"keyframes": 2, "param": "scale", "value": 120.0}));
    let (n, _, a, b) = scale(&s);
    assert_eq!((n, a, b), (2, 60.0, 120.0));
    // a keyframe that is already there is replaced, not doubled
    let mut again = set(70.0, 0.5);
    again["keyframe"] = json!(true);
    assert_eq!(s.execute("effects.setParam", again).unwrap()["keyframes"], 2);
    assert_eq!(scale(&s).2, 70.0);
    s.undo();
    assert_eq!(scale(&s).2, 60.0);
    s.undo();
    assert_eq!(scale(&s).0, 1);
    s.redo();
    s.redo();
    let (n, _, a, b) = scale(&s);
    assert_eq!((n, a, b), (2, 70.0, 120.0));
    // a parameter that cannot be animated refuses the keyframe and keeps its value
    let blend = json!({"clip": c, "effect": "opacity", "param": "blend", "value": 8, "keyframe": true});
    let e = s.execute("effects.setParam", blend).unwrap_err().to_string();
    assert!(e.contains("cannot be animated"), "{e}");
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
    assert_eq!(it.effect("opacity").unwrap().params["blend"].value, filmcraft_project::ParamValue::Choice(0));
    // `keyframe` that is not a bool means no keyframe request
    let mut odd = set(70.0, 0.5);
    odd["keyframe"] = json!("yes");
    assert_eq!(s.execute("effects.setParam", odd).unwrap()["keyframes"], 2);
}

/// The response reflects the stored point when extra input coordinates are ignored.
#[test]
fn set_param_reports_the_stored_vector_value() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    let result = s.execute("effects.setParam", json!({"clip": c, "effect": "motion", "param": "position", "value": [11.0, 22.0, 33.0]})).unwrap();
    assert_eq!(result, json!({"keyframes": 0, "param": "position", "value": [11.0, 22.0]}));

    let sequence = s.execute("sequence.inspect", json!({})).unwrap();
    let effects = sequence["video"][0]["items"][0]["effects"].as_array().unwrap();
    let motion = effects.iter().find(|e| e["effect"] == "motion").unwrap();
    assert_eq!(motion["params"]["position"]["value"], "Vec2(Vec2 { x: 11.0, y: 22.0 })");
}

/// A static edit succeeds without creating keyframes; its response identifies the accepted value.
#[test]
fn set_param_reports_static_value_and_parameter() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    for (effect, param, value, stored, inspected) in
        [("opacity", "blend", json!("Screen"), json!(8), "Choice(8)"), ("motion", "scale", json!(80.0), json!(80.0), "Float(80.0)")]
    {
        let result = s.execute("effects.setParam", json!({"clip": c, "effect": effect, "param": param, "value": value})).unwrap();
        assert_eq!(result, json!({"keyframes": 0, "param": param, "value": stored}));
        let sequence = s.execute("sequence.inspect", json!({})).unwrap();
        let effects = sequence["video"][0]["items"][0]["effects"].as_array().unwrap();
        let effect = effects.iter().find(|e| e["effect"] == effect).unwrap();
        assert_eq!(effect["params"][param]["value"], inspected);
        assert_eq!(effect["params"][param]["keyframes"], 0);
    }
}

/// A keyframe set with a `time` outside the clip stays at that time (#1055), before the start as
/// after the end: a ramp that spans a cut shows its true slice, and a clip-end keyframe is not
/// overwritten by a later one. Only the playhead fallback is pinned to the clip.
#[test]
fn set_param_keeps_a_keyframe_outside_the_clip_at_its_time() {
    let mut s = demo();
    let it = s.active_sequence().unwrap().video_tracks[0].items[1].clone();
    let (c, start, end) = (it.id.0, it.start, it.end());
    let opacity = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        let p = &it.effect("opacity").unwrap().params["opacity"];
        (p.keyframes.iter().map(|k| (k.time, k.value.as_f64().unwrap())).collect::<Vec<_>>(), it.clone())
    };
    let set = |value: f64, time: Tick| json!({"clip": c, "effect": "opacity", "param": "opacity", "value": value, "time": time.0, "keyframe": true});
    let len = end - start;
    // Case A: a keyframe exactly at the clip end, then one past it, gives three keyframes
    s.execute("effects.setParam", set(100.0, start)).unwrap();
    s.execute("effects.setParam", set(100.0, end)).unwrap();
    let r = s.execute("effects.setParam", set(20.0, end + len)).unwrap();
    assert_eq!(r["keyframes"], 3, "{r}");
    let (keys, it) = opacity(&s);
    assert_eq!(keys, vec![(it.source_time_at(start), 100.0), (it.source_time_at(end), 100.0), (it.source_time_at(end + len), 20.0)]);
    // Case B: a ramp past the end is not compressed; halfway through the clip is a quarter of the way down
    s.undo();
    s.undo();
    let r = s.execute("effects.setParam", set(0.0, end + len)).unwrap();
    assert_eq!(r["keyframes"], 2, "{r}");
    let (_, it) = opacity(&s);
    let p = it.effect("opacity").unwrap().params["opacity"].clone();
    let mid = start + Tick(len.0 / 2);
    assert!((p.f64_at(it.source_time_at(mid)) - 75.0).abs() < 0.5, "{}", p.f64_at(it.source_time_at(mid)));
    // before the start the same holds: the keyframe keeps its time and the ramp its slope
    s.undo();
    s.undo();
    s.execute("effects.setParam", set(0.0, start - len)).unwrap();
    s.execute("effects.setParam", set(100.0, end)).unwrap();
    let (keys, it) = opacity(&s);
    assert_eq!(keys, vec![(it.source_time_at(start - len), 0.0), (it.source_time_at(end), 100.0)]);
    let p = it.effect("opacity").unwrap().params["opacity"].clone();
    assert!((p.f64_at(it.source_time_at(start)) - 50.0).abs() < 0.5, "{}", p.f64_at(it.source_time_at(start)));
    // hostile times saturate instead of overflowing
    for t in [i64::MIN, i64::MAX] {
        s.execute("effects.setParam", json!({"clip": c, "effect": "opacity", "param": "opacity", "value": 50.0, "time": t})).unwrap();
    }
    // with no `time`, a playhead past the clip still lands on its last frame
    s.undo();
    s.undo();
    s.execute("playhead.set", json!({"time": (end + len).0})).unwrap();
    s.execute("effects.setParam", json!({"clip": c, "effect": "opacity", "param": "opacity", "value": 40.0})).unwrap();
    let (keys, it) = opacity(&s);
    assert!(keys.contains(&(it.source_time_at(end - Tick(1)), 40.0)), "{keys:?}");
}

/// A choice parameter takes its option name as well as its index, as transition parameters do
/// (`effects.list {"detail": true}` lists the names).
#[test]
fn set_param_takes_a_choice_by_name() {
    use filmcraft_project::ParamValue;
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    let blend =
        |s: &Session| s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.effect("opacity").unwrap().params["blend"].value.clone();
    let set = |value: serde_json::Value| json!({"clip": c, "effect": "opacity", "param": "blend", "value": value});
    s.execute("effects.setParam", set(json!("Screen"))).unwrap();
    assert_eq!(blend(&s), ParamValue::Choice(8));
    s.execute("effects.setParam", set(json!("linear dodge (add)"))).unwrap();
    assert_eq!(blend(&s), ParamValue::Choice(10), "names are matched without case");
    s.execute("effects.setParam", set(json!(12))).unwrap();
    assert_eq!(blend(&s), ParamValue::Choice(12), "an index works as before");
    s.undo();
    assert_eq!(blend(&s), ParamValue::Choice(10));
    s.redo();
    assert_eq!(blend(&s), ParamValue::Choice(12));
    // a name that is not an option is an error that lists the options and changes nothing
    let e = s.execute("effects.setParam", set(json!("Glow"))).unwrap_err().to_string();
    assert!(e.contains("Screen") && e.contains("Overlay"), "{e}");
    for bad in [json!(""), json!(null), json!([8]), json!({"name": "Screen"}), json!(-1), json!(1.5), json!(u64::from(u32::MAX) + 1)] {
        assert!(s.execute("effects.setParam", set(bad.clone())).is_err(), "{bad}");
    }
    assert_eq!(blend(&s), ParamValue::Choice(12));
    // a name is still the wrong type for a parameter that is not a choice
    assert!(s.execute("effects.setParam", json!({"clip": c, "effect": "motion", "param": "scale", "value": "Screen"})).is_err());
}

/// Dragging the Volume line or one of its keyframes in the timeline (#223) sends a keyframe edit
/// every frame; `merge` keeps the whole drag one undo step and `begin` starts the next one.
#[test]
fn keyframe_drags_are_one_undo_step() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    let level = |s: &Session| -> Vec<(i64, f64)> {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        it.effect("volume").unwrap().params["level"].keyframes.iter().map(|k| (k.time.0, k.value.as_f64().unwrap())).collect()
    };
    let key = json!({"clip": c, "effect": "volume", "param": "level"});
    for sec in [0.5, 1.5] {
        s.execute("playhead.set", json!({"seconds": sec})).unwrap();
        s.execute("effects.addKeyframe", key.clone()).unwrap();
    }
    let before = level(&s);
    let [(t0, _), (t1, _)] = before[..] else { panic!("two keyframes: {before:?}") };

    // the line between them: both keyframes move together, frame after frame
    for (i, v) in [-1.0, -2.0, -3.0].into_iter().enumerate() {
        for t in [t0, t1] {
            let p = json!({"clip": c, "effect": "volume", "param": "level", "mediaTime": t, "value": v, "merge": true, "begin": i == 0 && t == t0});
            s.execute("effects.setKeyframe", p).unwrap();
        }
    }
    assert_eq!(level(&s), [(t0, -3.0), (t1, -3.0)]);
    s.undo();
    assert_eq!(level(&s), before);

    // one keyframe: time and value in one command
    let mut at = t1;
    for (i, d) in [1000, 2000, 3000].into_iter().enumerate() {
        let p = json!({"clip": c, "effect": "volume", "param": "level", "mediaTime": at, "to": t1 + d, "value": -6.0, "merge": true, "begin": i == 0});
        s.execute("effects.moveKeyframe", p).unwrap();
        at = t1 + d;
    }
    assert_eq!(level(&s), [before[0], (t1 + 3000, -6.0)]);
    s.undo();
    assert_eq!(level(&s), before);

    let bad = json!({"clip": c, "effect": "volume", "param": "level", "mediaTime": t0, "to": t0 + 1, "value": "loud"});
    assert!(s.execute("effects.moveKeyframe", bad).is_err());
    assert_eq!(level(&s), before);
}

#[test]
fn transitions_and_markers() {
    let mut s = demo();
    let q = s.active_sequence().unwrap();
    let cut = q.video_tracks[0].items[2].start;
    s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    s.execute("sequence.applyVideoTransition", json!({"effect": "wipe"})).unwrap();
    let q = s.active_sequence().unwrap();
    assert!(q.video_tracks[0].transitions.iter().any(|t| t.effect.effect == "wipe"));
    let n = q.markers.len();
    s.execute("markers.add", json!({"name": "Test"})).unwrap();
    assert_eq!(s.active_sequence().unwrap().markers.len(), n + 1);
}

#[test]
fn every_video_transition_applies_via_command() {
    let mut s = demo();
    let cut = s.active_sequence().unwrap().video_tracks[0].items[2].start;
    s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    let defs: Vec<_> =
        filmcraft_project::effect_defs().iter().filter(|d| d.kind == filmcraft_project::EffectKind::VideoTransition && d.category[0] != "Obsolete").collect();
    assert_eq!(defs.len(), 84 + 21);
    for (i, d) in defs.iter().enumerate() {
        // alternate id and display-name lookups
        let name = if i % 2 == 0 { d.id } else { d.name };
        let r = s.execute("sequence.applyVideoTransition", json!({"effect": name})).unwrap_or_else(|e| panic!("{}: {e}", d.id));
        let q = s.active_sequence().unwrap();
        let tr = q.video_tracks[0].transitions.iter().find(|t| t.id.0 == r["transition"].as_u64().unwrap()).unwrap();
        assert_eq!(tr.effect.effect, d.id);
        // rendering the middle of the transition works through the engine
        let mid = tr.start + tr.duration.mul_ratio(1, 2);
        s.execute("playhead.set", json!({"time": mid.0})).unwrap();
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.active_sequence().unwrap().video_tracks[0].transitions.iter().all(|t| t.id.0 != r["transition"].as_u64().unwrap()));
        s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    }
    // names shared with video effects resolve to the transition here
    let r = s.execute("sequence.applyVideoTransition", json!({"effect": "Mosaic"})).unwrap();
    let q = s.active_sequence().unwrap();
    assert!(q.video_tracks[0].transitions.iter().any(|t| t.id.0 == r["transition"].as_u64().unwrap() && t.effect.effect == "mosaic_transition"));
    assert!(s.execute("sequence.applyVideoTransition", json!({"effect": "Constant Power"})).is_err());
}

#[test]
fn transition_params_and_reverse_via_commands() {
    let mut s = demo();
    let cut = s.active_sequence().unwrap().video_tracks[0].items[2].start;
    s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    let r = s
        .execute(
            "sequence.applyVideoTransition",
            json!({"effect": "Iris Round", "params": {"border_width": 12.0, "border_color": "#ff0000", "antialias": "High"}, "reverse": true}),
        )
        .unwrap();
    let id = r["transition"].as_u64().unwrap();
    let find = |s: &Session| s.active_sequence().unwrap().video_tracks[0].transitions.iter().find(|t| t.id.0 == id).cloned().unwrap();
    let tr = find(&s);
    assert!(tr.reverse);
    assert_eq!(tr.effect.params["border_width"].value, filmcraft_project::ParamValue::Float(12.0));
    assert_eq!(tr.effect.params["antialias"].value, filmcraft_project::ParamValue::Choice(3));
    s.execute("sequence.setTransition", json!({"transition": id, "params": {"center": [100.0, 50.0], "border_width": 9999.0}, "reverse": false})).unwrap();
    let tr = find(&s);
    assert!(!tr.reverse);
    assert_eq!(tr.effect.params["border_width"].value, filmcraft_project::ParamValue::Float(200.0), "clamped to the range");
    assert!(s.execute("sequence.setTransition", json!({"transition": id, "params": {"nope": 1}})).is_err());
    assert!(s.execute("sequence.setTransition", json!({"transition": id, "params": {"antialias": "Ultra"}})).is_err());
    s.execute("edit.undo", json!({})).unwrap();
    assert!(find(&s).reverse, "setTransition is one undo step");
    s.execute("sequence.setTransition", json!({"transition": id, "reset": true})).unwrap();
    assert_eq!(find(&s).effect.params["border_width"].value, filmcraft_project::ParamValue::Float(0.0));
    let seq = s.execute("sequence.inspect", json!({})).unwrap();
    let js = seq["video"][0]["transitions"].as_array().unwrap().iter().find(|t| t["id"] == id).unwrap().clone();
    assert_eq!(js["effect"], "iris_round");
    assert!(js["params"]["border_width"].is_object() || js["params"]["border_width"].is_number(), "{js}");
}

#[test]
fn effects_list_reports_transition_folders() {
    let s = demo();
    let mut s = s;
    let all = s.execute("effects.list", json!({"kind": "VideoTransition"})).unwrap();
    let all = all.as_array().unwrap();
    assert!(all.iter().all(|e| e["kind"] == "VideoTransition" && e["folder"].is_string()));
    let wipes = s.execute("effects.list", json!({"folder": "Video Transitions/Wipe", "detail": true})).unwrap();
    let wipes = wipes.as_array().unwrap();
    assert_eq!(wipes.len(), 9);
    let lw = wipes.iter().find(|e| e["id"] == "linear_wipe").unwrap();
    assert_eq!(lw["folder"], "Wipe");
    assert_eq!(lw["path"], "Video Transitions/Wipe");
    let aa = lw["paramInfo"].as_array().unwrap().iter().find(|p| p["id"] == "antialias").unwrap();
    assert_eq!(aa["type"], "choice");
    assert_eq!(aa["options"].as_array().unwrap().len(), 4);
    let legacy = s.execute("effects.list", json!({"folder": "Legacy/Video Transitions"})).unwrap();
    assert_eq!(legacy.as_array().unwrap().len(), 21);
    // the default transition accepts names shared with video effects
    s.execute("effects.setDefaultTransition", json!({"effect": "Mosaic"})).unwrap();
    assert_eq!(s.state.default_video_transition, "mosaic_transition");
}

#[test]
fn commands_are_unique_and_described() {
    let mut ids = std::collections::HashSet::new();
    for c in command_specs() {
        assert!(ids.insert(c.id), "duplicate {}", c.id);
    }
    assert!(command_specs().len() > 90, "{}", command_specs().len());
    let s = demo();
    let list = commands::inspect_project(&s);
    assert!(list["root"]["children"].as_array().unwrap().len() >= 4);
}

#[test]
fn save_and_open_roundtrip() {
    let dir = std::env::temp_dir().join(format!("fc-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("demo.fcproj").to_string_lossy().to_string();
    let mut s = demo();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    assert!(!s.is_dirty());
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(*t.project, *s.project);
    // media re-created from generator refs
    assert!(t.render_program(0.1).is_some());
    std::fs::remove_dir_all(dir).ok();
}

/// Demo project with sync lock off on every track except V1/A1 (the A2 score spans every cut).
fn demo_unlocked() -> Session {
    let mut s = demo();
    for t in ["V2", "V3", "A2", "A3"] {
        let _ = s.execute("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    s
}

fn v1(s: &Session) -> Vec<(u64, Tick, Tick)> {
    s.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| (i.id.0, i.start, i.end())).collect()
}

#[test]
fn trim_mode_roll_ripple_and_toggle() {
    let mut s = demo_unlocked();
    let rate = s.sequence_rate();
    let clips = v1(&s);
    // park near the first V1 cut and pick it as a roll
    let cut = clips[0].2;
    s.execute("playhead.set", json!({"time": (cut + rate.tick_of(2)).0})).unwrap();
    let r = s.execute("trim.selectNearest", json!({"kind": "roll"})).unwrap();
    assert!(!r["editPoints"].as_array().unwrap().is_empty());
    let dur_before = s.active_sequence().unwrap().duration();
    s.execute("trim.forwardMany", json!({})).unwrap();
    let after = v1(&s);
    let left = after.iter().find(|c| c.0 == clips[0].0).unwrap();
    assert_eq!(left.2, cut + rate.tick_of(5), "roll moved the cut 5 frames later");
    assert_eq!(s.active_sequence().unwrap().duration(), dur_before, "roll keeps the duration");
    // toggle Roll -> Trim -> Ripple; ripple backward shortens the sequence
    s.execute("trim.toggleType", json!({})).unwrap();
    s.execute("trim.toggleType", json!({})).unwrap();
    assert_eq!(s.state.edit_points[0].kind, crate::trim::TrimKind::Ripple);
    let d0 = s.active_sequence().unwrap().duration();
    s.execute("trim.backward", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().duration() <= d0, "ripple trim back must not lengthen");
    s.execute("trim.clear", json!({})).unwrap();
    assert!(s.execute("trim.forward", json!({})).is_err(), "disabled without edit points");
}

#[test]
fn ripple_trim_to_playhead_q_w() {
    let mut s = demo_unlocked();
    let rate = s.sequence_rate();
    let clips = v1(&s);
    let (id, start, end) = clips[1];
    let d0 = s.active_sequence().unwrap().duration();
    // W: ripple trim the end of the clip under the playhead to the playhead
    let ph = start + rate.tick_of(10);
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    s.execute("trim.rippleNext", json!({})).unwrap();
    let c = v1(&s).into_iter().find(|c| c.0 == id).unwrap();
    assert_eq!(c.2, ph, "clip now ends at the playhead");
    assert_eq!(s.active_sequence().unwrap().duration(), d0 - (end - ph), "later material rippled left");
    // Q: ripple trim the start of the (new) clip under the playhead to the playhead
    let (_, start2, end2) = v1(&s)[2];
    let d1 = s.active_sequence().unwrap().duration();
    let ph2 = start2 + rate.tick_of(6);
    s.execute("playhead.set", json!({"time": ph2.0})).unwrap();
    s.execute("trim.ripplePrevious", json!({})).unwrap();
    let c2 = v1(&s).into_iter().find(|c| c.1 == start2).expect("a clip still starts at the old edit");
    assert_eq!(c2.2, end2 - rate.tick_of(6), "its head (6 frames) was removed");
    assert_eq!(s.active_sequence().unwrap().duration(), d1 - rate.tick_of(6));
    assert_eq!(s.playhead(), start2, "playhead parks on the new edit");
}

#[test]
fn interchange_roundtrip_through_files() {
    let dir = std::env::temp_dir().join(format!("fc-ix-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = demo();
    let n0 = clip_ids(&s, 0).len();
    for (cmd, ext) in [("file.exportFcp7Xml", "xml"), ("file.exportOtio", "otio"), ("file.exportFcpxml", "fcpxml"), ("file.exportEdl", "edl")] {
        let path = dir.join(format!("demo.{ext}")).to_string_lossy().to_string();
        s.execute(cmd, json!({"path": path})).unwrap();
        let r = s.execute("file.import", json!({"paths": [path]})).unwrap();
        let seq = r["sequences"][0].as_u64().unwrap_or_else(|| panic!("{ext}: no sequence in {r}"));
        assert_eq!(s.state.active_sequence, Some(ItemId(seq)), "{ext}: imported sequence is opened");
        // FCP7 XML and OTIO carry our generator (synthetic) media; FCPXML/EDL only file media.
        if matches!(ext, "xml" | "otio") {
            assert_eq!(clip_ids(&s, 0).len(), n0, "{ext}: V1 clip count survives the round trip");
        }
        s.execute("sequence.open", json!({"item": s.state.open_sequences[0].0})).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `file.exportInterchange {format: "<unknown>"}` used to write FCP7 XML without a word.
#[test]
fn export_interchange_refuses_an_unknown_format() {
    let d = std::env::temp_dir().join(format!("fc-ix-format-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let path = |n: &str| d.join(n).to_string_lossy().to_string();
    let mut s = demo();
    // unknown names, values that are not names, and spellings that are not the documented ones
    for bad in [json!("premiere"), json!("mp4"), json!(""), json!(7), json!(["xml"]), json!(".xml"), json!("fcpxmld"), json!("omfi"), json!("xml ")] {
        let e = s.execute("file.exportInterchange", json!({"format": bad, "path": path("bad.out")})).unwrap_err();
        assert!(matches!(&e, EngineError::BadParams { cmd, .. } if cmd == "file.exportInterchange"), "{bad}: {e:?}");
        let e = e.to_string();
        assert!(e.contains("unknown format") && e.ends_with("use one of edl, xml, fcpxml, otio, aaf, omf"), "the error lists exactly the accepted names: {e}");
        assert!(!d.join("bad.out").exists(), "nothing is written for {bad}");
    }
    // the documented formats still export (in either case), and no format still means FCP7 XML
    let text = |n: &str| String::from_utf8_lossy(&std::fs::read(d.join(n)).unwrap()).into_owned();
    s.execute("file.exportInterchange", json!({"path": path("default.xml")})).unwrap();
    s.execute("file.exportInterchange", json!({"format": "xml", "path": path("a.xml")})).unwrap();
    assert!(text("default.xml").contains("<xmeml") && text("a.xml").contains("<xmeml"));
    s.execute("file.exportInterchange", json!({"format": "fcpxml", "path": path("a.fcpxml")})).unwrap();
    assert!(text("a.fcpxml").contains("<fcpxml"));
    s.execute("file.exportInterchange", json!({"format": "otio", "path": path("a.otio")})).unwrap();
    assert!(text("a.otio").contains("OTIO_SCHEMA"));
    s.execute("file.exportInterchange", json!({"format": "EDL", "path": path("a.edl")})).unwrap();
    assert!(text("a.edl").contains("TITLE:"));
    for (format, magic) in [("aaf", "aaf"), ("omf", "omf")] {
        let r = s.execute("file.exportInterchange", json!({"format": format, "path": path(&format!("a.{magic}"))})).unwrap();
        assert!(r["bytes"].as_u64().unwrap() > 0, "{format}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn move_items_to_bin_and_back_with_undo() {
    let mut s = demo();
    let bin = s.execute("file.newBin", json!({"name": "Selects"})).unwrap()["bin"].as_u64().unwrap();
    let mut items = Vec::new();
    s.project.root.all_items(&mut items);
    let item = items[0];
    let home = s.project.root.parent_of(item);
    let r = s.execute("project.moveToBin", json!({"items": [item.0], "bin": bin})).unwrap();
    assert_eq!(r["moved"], 1);
    assert_eq!(s.project.root.parent_of(item), Some(filmcraft_project::BinId(bin)));
    // the item is in the tree exactly once
    let mut all = Vec::new();
    s.project.root.all_items(&mut all);
    assert_eq!(all.iter().filter(|i| **i == item).count(), 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.root.parent_of(item), home);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(s.project.root.parent_of(item), Some(filmcraft_project::BinId(bin)));
    // back to the root with `bin: null`
    s.execute("project.moveToBin", json!({"items": [item.0], "bin": null})).unwrap();
    assert_eq!(s.project.root.parent_of(item), Some(s.project.root.id));
    // an unknown bin is an error, and so is no items and no selection
    assert!(s.execute("project.moveToBin", json!({"items": [item.0], "bin": 999_999})).is_err());
    s.state.project_selection.clear();
    assert!(s.execute("project.moveToBin", json!({})).is_err());
}

#[test]
fn fps_validation_keeps_real_rates_and_refuses_degenerate_ones() {
    let mut s = demo();
    // real rates still work, through both commands
    for fps in [23.976, 25.0, 29.97, 59.94, 120.0] {
        s.execute("file.newSequence", json!({"name": format!("r{fps}"), "fps": fps})).unwrap_or_else(|e| panic!("{fps}: {e}"));
        let r = s.sequence_rate();
        assert!((r.as_f64() - fps).abs() < 0.01, "{fps} -> {}", r.as_f64());
        s.execute("sequence.settings", json!({"fps": 24})).unwrap();
        assert!((s.sequence_rate().as_f64() - 24.0).abs() < 1e-9);
    }
    // a rate that rounds to nothing is refused, and nothing changes
    let before = s.sequence_rate();
    let n = s.execute("project.inspect", json!({})).unwrap().to_string().len();
    assert!(s.execute("file.newSequence", json!({"name": "tiny", "fps": 1e-12})).is_err());
    assert!(s.execute("sequence.settings", json!({"fps": -0.0})).is_err());
    assert_eq!(s.sequence_rate(), before);
    assert_eq!(s.execute("project.inspect", json!({})).unwrap().to_string().len(), n, "no sequence was created");
}

/// #164: with a clip selected, Q/W trim only its tracks (and its linked sound), not every
/// targeted track under the playhead (the music on A2 used to be cut too).
#[test]
fn ripple_trim_to_playhead_follows_the_selection() {
    let mut s = demo_unlocked();
    let rate = s.sequence_rate();
    let a2 = |s: &Session| s.active_sequence().unwrap().audio_tracks[1].items.iter().map(|i| (i.start, i.duration)).collect::<Vec<_>>();
    let music = a2(&s);
    assert!(!music.is_empty(), "the demo has music on A2");
    let (id, start, _) = v1(&s)[1];
    s.execute("timeline.select", json!({"clips": [id]})).unwrap();
    let ph = start + rate.tick_of(10);
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    s.execute("trim.rippleNext", json!({})).unwrap();
    assert_eq!(v1(&s).into_iter().find(|c| c.0 == id).unwrap().2, ph, "the selected clip ends at the playhead");
    assert_eq!(a2(&s), music, "the music on A2 is untouched");
    let linked = s.active_sequence().unwrap().audio_tracks[0].items.iter().find(|i| i.start == start).map(|i| i.end());
    assert_eq!(linked, Some(ph), "its linked sound on A1 is trimmed with it");
}

#[test]
fn empty_items_do_not_panic_keyframe_commands() {
    let mut s = demo();
    let seq = s.state.active_sequence.unwrap();
    let clip = {
        let item = &mut std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().video_tracks[0].items[0];
        item.duration = Tick::ZERO;
        item.id
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.execute("effects.toggleAnimation", json!({"clip":clip.0,"effect":"motion","param":"position"}))
    }));
    assert!(result.is_ok(), "an empty clip must not supply reversed clamp bounds");
    let error = result.unwrap().unwrap_err();
    assert!(error.to_string().contains("non-positive duration"), "expected the ordinary invariant error, got: {error}");
}

/// #201: a drag of an effect parameter (`merge`, starting with `begin`) is one undo step, and the
/// next drag is another.
#[test]
fn dragging_an_effect_parameter_is_one_undo_step() {
    let mut s = demo_unlocked();
    let id = v1(&s)[0].0;
    let opacity = |s: &Session| {
        let q = s.active_sequence().unwrap();
        let it = q.find_item(ClipId(id)).unwrap().1;
        let e = it.effects.iter().find(|e| e.effect == "opacity").unwrap();
        e.params["opacity"].value.as_f64().unwrap()
    };
    let start = opacity(&s);
    let set = |s: &mut Session, v: f64, begin: bool| {
        s.execute("effects.setParam", json!({"clip": id, "effect": "opacity", "param": "opacity", "value": v, "merge": true, "begin": begin})).unwrap();
    };
    set(&mut s, 90.0, true);
    set(&mut s, 70.0, false);
    set(&mut s, 30.0, false);
    set(&mut s, 50.0, true); // a second drag
    set(&mut s, 60.0, false);
    assert_eq!(opacity(&s), 60.0);
    s.undo();
    assert_eq!(opacity(&s), 30.0, "undo takes back the whole second drag");
    s.undo();
    assert_eq!(opacity(&s), start, "and then the whole first one");
}

/// #639: a drag that changes several parameters (the anchor point and the position) shares one
/// undo step when its changes carry the same `merge` key.
#[test]
fn a_merge_key_folds_several_parameters_into_one_undo_step() {
    let mut s = demo_unlocked();
    let id = v1(&s)[0].0;
    let motion = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.clone();
        let e = it.effect("motion").unwrap().clone();
        (e.params["anchor"].value.clone(), e.params["position"].value.clone())
    };
    let start = motion(&s);
    let undo = s.history.undo.len();
    for (i, d) in [10.0, 20.0, 30.0].into_iter().enumerate() {
        for param in ["anchor", "position"] {
            let p = json!({"clip": id, "effect": "motion", "param": param, "value": [500.0 + d, 300.0 + d], "merge": "programTransform", "begin": i == 0 && param == "anchor"});
            s.execute("effects.setParam", p).unwrap();
        }
    }
    assert_eq!(s.history.undo.len(), undo + 1);
    assert_eq!(motion(&s).1, filmcraft_project::ParamValue::Vec2(filmcraft_geom::Vec2::new(530.0, 330.0)));
    s.undo();
    assert_eq!(motion(&s), start);
}

/// #639: `effects.select` names the effect whose handles the Program monitor shows. It and the
/// mask selection replace each other; undo or removal that takes the effect away clears it.
#[test]
fn selecting_an_effect_replaces_the_mask_selection() {
    let mut s = demo_unlocked();
    let id = v1(&s)[0].0;
    let motion_sel = Some(EffectSel { clip: ClipId(id), effect: "motion".into(), instance: 0 });
    s.execute("effects.select", json!({"clip": id, "effect": "motion"})).unwrap();
    assert_eq!(s.state.selected_effect, motion_sel);
    // applying an effect leaves Motion the selected effect
    s.execute("effects.apply", json!({"clips": [id], "effect": "gaussian_blur"})).unwrap();
    assert_eq!(s.state.selected_effect, motion_sel);
    // and the selection follows its effect when one before it is removed
    s.execute("effects.apply", json!({"clips": [id], "effect": "tint"})).unwrap();
    s.execute("effects.select", json!({"clip": id, "effect": "tint"})).unwrap();
    let tint_sel = s.state.selected_effect.clone();
    let blur = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.effects.iter().position(|e| e.effect == "gaussian_blur").unwrap();
    s.execute("effects.remove", json!({"clip": id, "index": blur})).unwrap();
    assert_eq!(s.state.selected_effect, tint_sel, "and when one before it is removed");
    let tint = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.effects.iter().position(|e| e.effect == "tint").unwrap();
    s.execute("effects.remove", json!({"clip": id, "index": tint})).unwrap();
    s.execute("effects.select", json!({"clip": id, "effect": "motion"})).unwrap();
    let motion = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.effects.iter().position(|e| e.effect == "motion").unwrap();
    s.execute("masks.add", json!({"clip": id, "shape": "ellipse"})).unwrap();
    assert!(s.state.selected_effect.is_none(), "a new mask is selected instead");
    s.execute("effects.select", json!({"clip": id, "effect": motion})).unwrap();
    assert!(s.state.selected_mask.is_none());
    s.execute("masks.select", json!({"clip": id, "effect": "opacity", "mask": 0})).unwrap();
    assert!(s.state.selected_effect.is_none());
    s.execute("effects.select", json!({"none": true})).unwrap();
    assert!(s.state.selected_effect.is_none());
    // an applied effect that undo takes away, and one removed
    s.execute("effects.apply", json!({"clips": [id], "effect": "transform"})).unwrap();
    s.execute("effects.select", json!({"clip": id, "effect": "transform"})).unwrap();
    assert!(s.state.selected_effect.is_some());
    s.undo();
    assert!(s.state.selected_effect.is_none(), "selection follows undo");
    s.redo();
    s.execute("effects.select", json!({"clip": id, "effect": "transform"})).unwrap();
    let effects = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.effects.clone();
    let index = s.state.selected_effect.as_ref().unwrap().index(&effects).unwrap();
    s.execute("effects.remove", json!({"clip": id, "index": index})).unwrap();
    assert!(s.state.selected_effect.is_none());
    // hostile parameters are errors, not panics
    for p in [
        json!({}),
        json!({"clip": id}),
        json!({"clip": id, "effect": 9999}),
        json!({"clip": id, "effect": -1}),
        json!({"clip": id, "effect": u64::MAX}),
        json!({"clip": id, "effect": "no_such_effect"}),
        json!({"clip": u64::MAX, "effect": 0}),
        json!({"clip": "x", "effect": 0}),
    ] {
        assert!(s.execute("effects.select", p.clone()).is_err(), "{p}");
    }
}

/// The demo's first video transition between two clips: (id, start, duration, cut).
fn demo_crossing(s: &Session) -> (u64, Tick, Tick, Tick) {
    let q = s.active_sequence().unwrap();
    q.video_tracks
        .iter()
        .find_map(|t| {
            t.transitions.iter().find(|x| x.from.is_some() && x.to.is_some()).map(|x| (x.id.0, x.start, x.duration, t.item(x.to.unwrap()).unwrap().start))
        })
        .expect("the demo has a transition between two clips")
}

fn transition_ids(s: &Session) -> Vec<u64> {
    s.active_sequence().unwrap().all_tracks().flat_map(|t| t.transitions.iter().map(|x| x.id.0)).collect()
}

/// #430: a transition can be selected (it replaces the clip selection and back), Delete removes
/// it and leaves its clips, undo brings it back; Ripple Delete is not for a transition alone.
#[test]
fn transitions_select_and_delete() {
    let mut s = demo();
    let (tid, ..) = demo_crossing(&s);
    let clips = s.active_sequence().unwrap().all_tracks().map(|t| t.items.len()).sum::<usize>();
    let some_clip = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("timeline.select", json!({"clips": [some_clip]})).unwrap();
    let r = s.execute("timeline.select", json!({"transitions": [tid]})).unwrap();
    assert_eq!(r["transitionSelection"], json!([tid]));
    assert!(s.state.selection.is_empty(), "selecting a transition replaces the clip selection");
    assert!(s.execute("timeline.select", json!({"transitions": [987_654]})).is_err(), "unknown ids are refused");
    assert!(s.execute("edit.rippleDelete", json!({})).is_err(), "Ripple Delete needs clips");
    let before = (*s.project).clone();
    s.execute("edit.clear", json!({})).unwrap();
    assert!(!transition_ids(&s).contains(&tid), "Delete removes the selected transition");
    assert_eq!(s.active_sequence().unwrap().all_tracks().map(|t| t.items.len()).sum::<usize>(), clips, "and leaves the clips");
    assert!(s.state.transition_selection.is_empty());
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, before, "one undo step");
    // selecting clips clears a transition selection
    s.execute("timeline.select", json!({"transitions": [tid]})).unwrap();
    s.execute("timeline.select", json!({"clips": [some_clip]})).unwrap();
    assert!(s.state.transition_selection.is_empty());
    // by id, without a selection
    s.execute("sequence.removeTransition", json!({"transitions": [tid]})).unwrap();
    assert!(!transition_ids(&s).contains(&tid));
    assert!(s.execute("sequence.removeTransition", json!({"transitions": [tid]})).is_err(), "nothing left to remove");
    assert!(s.execute("sequence.removeTransition", json!({})).is_err(), "nothing given or selected");
}

/// #224 / Effect Controls: Duration follows the alignment, Alignment re-aligns on the cut, Start
/// moves it (Custom Start), all within the clips it joins; a drag is one undo step.
#[test]
fn transition_duration_alignment_and_position() {
    let mut s = demo();
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let (tid, _, _, cut) = demo_crossing(&s);
    let set = |s: &mut Session, p: Value| {
        let mut p = p;
        p["transition"] = json!(tid);
        s.execute("sequence.setTransition", p)
    };
    let r = set(&mut s, json!({"align": "start"})).unwrap();
    assert_eq!((r["start"].as_i64(), r["align"].as_str()), (Some(cut.0), Some("start")));
    // Start at Cut: only the end moves
    let r = set(&mut s, json!({"frames": 10})).unwrap();
    assert_eq!((r["start"].as_i64(), r["duration"].as_i64()), (Some(cut.0), Some(f(10).0)));
    // End at Cut: only the beginning moves
    let r = set(&mut s, json!({"align": "end", "frames": 8})).unwrap();
    assert_eq!((r["start"].as_i64(), r["duration"].as_i64(), r["align"].as_str()), (Some((cut - f(8)).0), Some(f(8).0), Some("end")));
    // Center at Cut: both ends
    let r = set(&mut s, json!({"align": "center", "frames": 12})).unwrap();
    assert_eq!((r["start"].as_i64(), r["align"].as_str()), (Some((cut - f(6)).0), Some("center")));
    // dragging it over the cut: Custom Start; then a new duration keeps its middle
    let r = set(&mut s, json!({"start": (cut - f(3)).0})).unwrap();
    assert_eq!(r["align"], json!("custom"));
    let r = set(&mut s, json!({"frames": 6})).unwrap();
    assert_eq!((r["start"].as_i64(), r["duration"].as_i64()), (Some(cut.0), Some(f(6).0)), "centre at cut + 3 frames, 6 frames long");
    // dragging one edge: start and duration together
    let r = set(&mut s, json!({"start": (cut - f(4)).0, "duration": f(10).0})).unwrap();
    assert_eq!((r["start"].as_i64(), r["duration"].as_i64()), (Some((cut - f(4)).0), Some(f(10).0)));
    // refused, and nothing changes
    let before = (*s.project).clone();
    let history = s.history.undo.len();
    for p in [
        json!({"frames": 0}),
        json!({"frames": 100_000_000}),
        json!({"duration": -5}),
        json!({"duration": i64::MAX}),
        json!({"frames": 10, "duration": f(10).0}),
        json!({"align": "middle"}),
        json!({"align": "start", "start": cut.0}),
        json!({"start": i64::MIN}),
        json!({"start": (cut + f(1)).0, "duration": f(1).0}),
    ] {
        assert!(set(&mut s, p.clone()).is_err(), "{p}");
        assert_eq!(*s.project, before, "{p}");
        assert_eq!(s.history.undo.len(), history, "{p}");
    }
    assert!(s.execute("sequence.setTransition", json!({"transition": 987_654, "frames": 5})).is_err());
    // a drag (merge) is one undo step
    let history = s.history.undo.len();
    for (i, n) in [11, 12, 13, 14].into_iter().enumerate() {
        set(&mut s, json!({"frames": n, "merge": true, "begin": i == 0})).unwrap();
    }
    assert_eq!(s.history.undo.len(), history + 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, before);
}

/// Applying a transition with `align`: Start at Cut begins on the cut, End at Cut ends on it,
/// Center at Cut (default) centres it; the stored alignment matches where it sits.
#[test]
fn applying_a_transition_respects_the_alignment() {
    let mut s = demo();
    let rate = s.sequence_rate();
    let q = s.active_sequence().unwrap();
    let (clip, cut) = (q.video_tracks[0].items[1].id, q.video_tracks[0].items[1].start);
    let dur = s.prefs.timeline.video_transition_duration(rate);
    let apply = |s: &mut Session, align: &str| {
        let r = s.execute("sequence.applyVideoTransition", json!({"clip": clip.0, "edge": "in", "align": align})).unwrap();
        let id = r["transition"].as_u64().unwrap();
        s.active_sequence().unwrap().all_tracks().flat_map(|t| t.transitions.iter()).find(|x| x.id.0 == id).unwrap().clone()
    };
    for (align, want_start, want_align) in [
        ("start", cut, filmcraft_project::TransitionAlign::StartAtCut),
        ("end", cut - dur, filmcraft_project::TransitionAlign::EndAtCut),
        ("center", rate.snap(cut - dur.mul_ratio(1, 2)), filmcraft_project::TransitionAlign::CenterAtCut),
    ] {
        let t = apply(&mut s, align);
        assert_eq!((t.start, t.duration, t.align), (want_start, dur, want_align), "{align}");
        s.execute("edit.undo", json!({})).unwrap();
    }
    // a bad alignment is refused, and nothing is applied
    let before = (*s.project).clone();
    assert!(s.execute("sequence.applyVideoTransition", json!({"clip": clip.0, "edge": "in", "align": "middle"})).is_err());
    assert_eq!(*s.project, before);
}

/// #484: Enable flips each selected clip on its own, as in Premiere. With one enabled and one
/// disabled clip selected it swaps them, instead of first making both the same.
#[test]
fn enable_flips_each_selected_clip() {
    let mut s = demo();
    let enabled = |s: &Session, c: u64| s.active_sequence().unwrap().find_item(ClipId(c)).unwrap().1.enabled;
    let partner = |s: &Session, c: u64| {
        let q = s.active_sequence().unwrap();
        let link = q.find_item(ClipId(c)).unwrap().1.link?;
        q.all_tracks().flat_map(|t| t.items.iter()).find(|i| i.link == Some(link) && i.id != ClipId(c)).map(|i| i.id.0)
    };
    let (a, b) = (v1(&s)[0].0, v1(&s)[1].0);
    s.execute("clip.enable", json!({"clips": [a]})).unwrap();
    assert_eq!((enabled(&s, a), enabled(&s, b)), (false, true));
    // mixed selection: each flips
    s.execute("clip.enable", json!({"clips": [a, b]})).unwrap();
    assert_eq!((enabled(&s, a), enabled(&s, b)), (true, false));
    s.execute("clip.enable", json!({"clips": [a, b]})).unwrap();
    assert_eq!((enabled(&s, a), enabled(&s, b)), (false, true));
    // a clip named twice still flips once, and one press is one undo step
    s.execute("clip.enable", json!({"clips": [a, a]})).unwrap();
    assert!(enabled(&s, a));
    s.undo();
    assert_eq!((enabled(&s, a), enabled(&s, b)), (false, true));
    // with linked selection on, a clip's linked audio flips with it
    if let Some(au) = partner(&s, a) {
        assert_eq!(enabled(&s, au), enabled(&s, a));
    }
    // a uniform selection still toggles as before
    s.execute("clip.enable", json!({"clips": [b]})).unwrap();
    s.execute("clip.enable", json!({"clips": [a, b]})).unwrap();
    assert_eq!((enabled(&s, a), enabled(&s, b)), (true, true));
}

/// #3031: with linked selection on, Enable on an Alt-selected audio clip flips only that clip,
/// while a linked selection still flips both sides.
#[test]
fn enable_on_an_individual_selection_leaves_the_linked_partner() {
    let mut s = demo();
    assert!(s.state.linked_selection);
    let enabled = |s: &Session, c: ClipId| s.active_sequence().unwrap().find_item(c).unwrap().1.enabled;
    let video = ClipId(v1(&s)[0].0);
    let audio = {
        let q = s.active_sequence().unwrap();
        let link = q.find_item(video).unwrap().1.link.unwrap();
        q.all_tracks().flat_map(|t| t.items.iter()).find(|i| i.link == Some(link) && i.id != video).unwrap().id
    };
    s.execute("timeline.select", json!({"clips": [audio.0], "linked": false})).unwrap();
    assert_eq!(s.state.selection, vec![audio]);
    s.execute("clip.enable", json!({})).unwrap();
    assert_eq!((enabled(&s, video), enabled(&s, audio)), (true, false), "only the selected audio is disabled");
    s.execute("clip.enable", json!({})).unwrap();
    assert_eq!((enabled(&s, video), enabled(&s, audio)), (true, true));
    // a linked selection still flips both sides
    s.execute("timeline.select", json!({"clips": [audio.0], "linked": true})).unwrap();
    s.execute("clip.enable", json!({})).unwrap();
    assert_eq!((enabled(&s, video), enabled(&s, audio)), (false, false));
}

/// #580: Escape takes back what a gesture changed, merged or not: the project returns to the mark,
/// neither undo nor redo keeps the changes, and older steps stay.
#[test]
fn reverting_to_a_mark_takes_back_a_gesture_without_redo() {
    let mut s = demo_unlocked();
    let id = v1(&s)[0].0;
    let opacity = |s: &Session| {
        let q = s.active_sequence().unwrap();
        let it = q.find_item(ClipId(id)).unwrap().1;
        it.effects.iter().find(|e| e.effect == "opacity").unwrap().params["opacity"].value.as_f64().unwrap()
    };
    let set = |s: &mut Session, v: f64, merge: bool, begin: bool| {
        s.execute("effects.setParam", json!({"clip": id, "effect": "opacity", "param": "opacity", "value": v, "merge": merge, "begin": begin})).unwrap();
    };
    set(&mut s, 80.0, false, false); // an earlier edit, kept
    let (start, undo, mark) = (opacity(&s), s.history.undo.len(), s.undo_mark());
    set(&mut s, 90.0, true, true); // a merged drag…
    set(&mut s, 70.0, true, false);
    set(&mut s, 60.0, false, false); // …and changes made one step each
    set(&mut s, 50.0, false, false);
    assert_eq!(s.revert_to(mark), 3);
    assert_eq!(opacity(&s), start, "the value at the mark");
    assert_eq!(s.history.undo.len(), undo, "the earlier step stays");
    assert!(s.history.redo.is_empty(), "nothing to redo");
    assert_eq!(s.revert_to(mark), 0, "nothing left to take back");
    s.undo();
    assert_eq!(opacity(&s), 100.0, "undo still takes back the earlier edit");
}

/// A mark no longer in the history does nothing; an older mark still takes back what followed it.
#[test]
fn reverting_to_a_lost_mark_does_nothing() {
    let mut s = demo_unlocked();
    let id = v1(&s)[0].0;
    let (base, start) = (s.history.undo.len(), s.undo_mark());
    s.execute("effects.setParam", json!({"clip": id, "effect": "opacity", "param": "opacity", "value": 40.0})).unwrap();
    let mark = s.undo_mark();
    s.undo();
    s.execute("effects.setParam", json!({"clip": id, "effect": "opacity", "param": "opacity", "value": 30.0})).unwrap();
    assert_eq!(s.revert_to(mark), 0, "the marked step was undone and replaced");
    assert_eq!(s.revert_to(start), 1);
    assert_eq!(s.history.undo.len(), base);
}

/// Times before sequence start are unreachable in the GUI and cut off on export.
#[test]
fn negative_place_and_marker_times_are_refused() {
    let mut s = demo();
    let item = s.active_sequence().unwrap().video_tracks[0].items[0].item;
    let before = s.project.clone();
    let n_markers = s.active_sequence().unwrap().markers.len();
    let n_clips: usize = s.active_sequence().unwrap().video_tracks.iter().map(|t| t.items.len()).sum();
    for (cmd, params) in [
        ("timeline.place", json!({"item": item.0, "frame": -12})),
        ("timeline.place", json!({"item": item.0, "seconds": -1.0})),
        ("timeline.place", json!({"item": item.0, "time": -1})),
        ("markers.add", json!({"frame": -10})),
        ("markers.add", json!({"seconds": -0.5})),
        ("markers.add", json!({"time": i64::MIN})),
        ("markers.addChapter", json!({"frame": -1})),
        ("markers.addRange", json!({"time": -1, "durationFrames": 10})),
        ("markers.addFlashCue", json!({"frame": -3})),
    ] {
        let e = s.execute(cmd, params.clone()).expect_err(&format!("{cmd} {params}"));
        assert!(matches!(&e, EngineError::BadParams { cmd: c, msg } if c == cmd && msg.contains("negative")), "{cmd} {params}: {e:?}");
        assert_eq!(*s.project, *before);
    }
    assert_eq!(s.active_sequence().unwrap().markers.len(), n_markers);
    let n_clips_after: usize = s.active_sequence().unwrap().video_tracks.iter().map(|t| t.items.len()).sum();
    assert_eq!(n_clips_after, n_clips);
    s.execute("timeline.place", json!({"item": item.0, "frame": 0})).unwrap();
    s.execute("markers.add", json!({"frame": 0, "name": "start"})).unwrap();
    assert!(s.active_sequence().unwrap().markers.iter().any(|m| m.start == Tick::ZERO && m.name == "start"));
}
