// SPDX-License-Identifier: GPL-3.0-or-later
//! The disabled look of the shared controls.

use super::lab::*;
use i_slint_backend_testing::ElementHandle;
use slint_interpreter::ComponentInstance;

const CONTROLS: &str = r#"
import { AppButton, AppCheck } from "components.slint";
export component Lab inherits Window {
    on := AppButton { x: 10px; y: 10px; label: "On"; icon: @image-url("assets/gear.svg"); icon-set: true; emoji: "🔑"; }
    off := AppButton { x: 10px; y: 100px; label: "Off"; icon: @image-url("assets/gear.svg"); icon-set: true; emoji: "🔑"; enabled: false; }
    AppCheck { x: 10px; y: 200px; label: "On"; }
    AppCheck { x: 10px; y: 300px; label: "Off"; enabled: false; }
}
"#;

/// Every `id` match as (y, rendered opacity), top to bottom.
fn opacities(inst: &ComponentInstance, id: &str) -> Vec<(f32, f32)> {
    let mut v: Vec<(f32, f32)> = ElementHandle::find_by_element_id(inst, id)
        .map(|h| (h.absolute_position().y, h.computed_opacity()))
        .collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v
}

fn enabled_then_disabled(inst: &ComponentInstance, id: &str) -> (f32, f32) {
    let v = opacities(inst, id);
    assert_eq!(v.len(), 2, "{id}: {v:?}");
    (v[0].1, v[1].1)
}

#[test]
fn a_disabled_button_dims_its_label_icon_and_emoji() {
    i_slint_backend_testing::init_no_event_loop();
    let (inst, _shown) = lab(CONTROLS, 400, 400);
    for id in ["AppButton::abtn-label", "AppButton::abtn-icon", "AppButton::abtn-emoji"] {
        let (on, off) = enabled_then_disabled(&inst, id);
        assert_eq!(on, 1.0, "{id}");
        assert!((off - 0.45).abs() < 1e-4, "{id}: {off}");
    }
}

#[test]
fn a_disabled_check_dims_its_label() {
    i_slint_backend_testing::init_no_event_loop();
    let (inst, _shown) = lab(CONTROLS, 400, 400);
    let (on, off) = enabled_then_disabled(&inst, "AppCheck::chk-label");
    assert_eq!(on, 1.0);
    assert!((off - 0.45).abs() < 1e-4, "{off}");
}
