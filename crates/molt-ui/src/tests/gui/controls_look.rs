// SPDX-License-Identifier: GPL-3.0-or-later
//! The disabled look of the shared controls and the live theme switch.

use super::lab::*;
use i_slint_backend_testing::ElementHandle;
use slint::{Brush, Color};
use slint_interpreter::{ComponentInstance, Value};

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

const SWATCHES: &str = r#"
import { Theme } from "theme.slint";
export { Theme }
export component Lab inherits Window {
    out property <brush> text: t.color;
    out property <brush> panel: p.background;
    out property <brush> accent: p.border-color;
    out property <brush> soft: s.background;
    out property <brush> bad: b.color;
    p := Rectangle { background: Theme.panel; border-color: Theme.accent; border-width: 1px; }
    s := Rectangle { background: Theme.accent-soft; }
    t := Text { text: "t"; color: Theme.text; }
    b := Text { text: "b"; color: Theme.bad; }
}
"#;

fn colour(inst: &ComponentInstance, prop: &str) -> Color {
    match inst.get_property(prop).expect(prop) {
        Value::Brush(Brush::SolidColor(c)) => c,
        other => panic!("{prop}: not a solid colour: {other:?}"),
    }
}

fn set_theme(inst: &ComponentInstance, i: i32) {
    inst.set_global_property("Theme", "theme-index", Value::Number(f64::from(i))).expect("theme-index");
}

fn hex(c: Color) -> u32 {
    u32::from_be_bytes([c.alpha(), c.red(), c.green(), c.blue()])
}

/// text, panel, accent, accent-soft, bad per theme (theme.slint `Palettes`).
const EXPECTED: [(i32, [u32; 5]); 3] = [
    (0, [0xff2b2b2b, 0xffffffff, 0xffe65515, 0x29e65515, 0xffcf4433]),
    (1, [0xffe8eaed, 0xff1e2126, 0xff53c6d0, 0x2953c6d0, 0xfff85149]),
    (2, [0xff1c1a17, 0xffebe8e0, 0xff0a4f5b, 0x290a4f5b, 0xffb0402f]),
];

fn sample(inst: &ComponentInstance) -> [u32; 5] {
    ["text", "panel", "accent", "soft", "bad"].map(|p| hex(colour(inst, p)))
}

#[test]
fn a_theme_switch_recolours_every_sampled_element() {
    i_slint_backend_testing::init_no_event_loop();
    let (inst, _shown) = lab(SWATCHES, 200, 200);
    for (i, want) in EXPECTED.into_iter().chain(EXPECTED) {
        set_theme(&inst, i);
        assert_eq!(sample(&inst), want, "theme {i}");
    }
}
