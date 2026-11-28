//! TouchDesigner bridge effect: a clip picks a process, and a TouchDesigner script cooks the frame.
//!
//! The pixel work is not done here. [`crate::effect::effect_defs`] only publishes the controls.
//! `filmcraft-render` sends the picture to `docs/touchdesigner/filmcraft_bridge.py`.

use super::{EffectDef, EffectKind, ParamDef, ParamKind, ch, f};
use crate::keyframe::ParamValue;

/// Default address of `docs/touchdesigner/filmcraft_bridge.py`.
pub const DEFAULT_HOST: &str = "127.0.0.1";
/// Default TCP port. The bridge script listens here unless it is given another port.
pub const DEFAULT_PORT: u16 = 47321;

/// Process menu, in wire order. Index 0 is distortion, index 1 is an RGB split.
pub const PROCESSES: &[&str] = &["Distortion", "RGB Split"];

pub(super) fn def() -> EffectDef {
    let mut port = super::fs("port", "Port", f64::from(DEFAULT_PORT), (1.0, 65535.0), (40_000.0, 50_000.0), "", 0);
    port.animatable = false;
    port.group = Some("Bridge");
    EffectDef {
        id: "touchdesigner",
        name: "TouchDesigner",
        kind: EffectKind::Video,
        category: &["TouchDesigner"],
        params: vec![
            ch("process", "Process", PROCESSES, 0),
            f("amount", "Amount", 40.0, 0.0, 100.0, "%"),
            ParamDef {
                id: "host",
                label: "Host",
                kind: ParamKind::Text,
                default: ParamValue::Text(DEFAULT_HOST.to_string()),
                animatable: false,
                group: Some("Bridge"),
            },
            port,
        ],
        intrinsic: false,
        accelerated: false,
        float32: false,
        yuv: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::{effect_defs, find_effect};

    #[test]
    fn touchdesigner_is_its_own_folder_with_a_process_menu() {
        let d = find_effect("touchdesigner").unwrap();
        assert_eq!(d.category, &["TouchDesigner"]);
        assert_eq!(d.name, "TouchDesigner");
        assert!(!d.accelerated);
        assert!(!d.intrinsic);
        let process = d.param("process").unwrap();
        assert_eq!(process.kind, ParamKind::Choice(PROCESSES));
        assert_eq!(process.default, ParamValue::Choice(0));
        assert_eq!(d.param("host").unwrap().default, ParamValue::Text(DEFAULT_HOST.to_string()));
        assert_eq!(d.param("port").unwrap().default, ParamValue::Float(f64::from(DEFAULT_PORT)));
        assert!(effect_defs().iter().filter(|e| e.category.first() == Some(&"Video Effects")).all(|e| e.id != "touchdesigner"));
    }
}
