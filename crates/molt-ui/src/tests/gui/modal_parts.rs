// SPDX-License-Identifier: GPL-3.0-or-later
//! The modal pieces (docs_archive/robo_scrum/board_graph.md S6): `AppArea`'s opt-in
//! resize grip and a `ConfirmModal` that never outgrows the window.

use super::lab::*;
use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, LogicalPosition};
use slint_interpreter::{ComponentInstance, Value};

const AREAS: &str = r#"
import { AppArea } from "components.slint";
export component Lab inherits Window {
    out property <length> grown-h: grown.height;
    out property <length> fixed-h: fixed.height;
    out property <length> floor: grown.grip-min;
    grown := AppArea { x: 10px; y: 10px; width: 300px; resizable: true; base-height: 120px; grip-max: 300px; }
    fixed := AppArea { x: 400px; y: 10px; width: 200px; height: 100px; }
}
"#;

fn grip(inst: &ComponentInstance) -> ElementHandle {
    one(inst, "AppArea::grip")
}

fn pull(inst: &ComponentInstance, dy: f32) {
    let at = centre(&grip(inst));
    drag(inst, at, LogicalPosition::new(at.x, at.y + dy), 5);
}

#[test]
fn an_area_opts_in_to_its_grip() {
    i_slint_backend_testing::init_no_event_loop();
    let (inst, _shown) = lab(AREAS, 700, 500);
    assert_eq!(num(&inst, "grown-h"), 120.0);
    assert_eq!(num(&inst, "fixed-h"), 100.0);
    assert_eq!(ElementHandle::find_by_element_id(&inst, "AppArea::grip").count(), 1, "only the opted-in area");
    let g = grip(&inst);
    assert_eq!(g.absolute_position().y + g.size().height, 10.0 + 120.0, "on the lower edge");
}

#[test]
fn the_grip_drags_the_height_within_its_bounds() {
    i_slint_backend_testing::init_no_event_loop();
    let (inst, _shown) = lab(AREAS, 700, 500);
    pull(&inst, 50.0);
    assert_eq!(num(&inst, "grown-h"), 170.0);
    pull(&inst, 400.0);
    assert_eq!(num(&inst, "grown-h"), 300.0, "capped at grip-max");
    pull(&inst, -400.0);
    let floor = num(&inst, "floor");
    assert!(floor > 40.0 && floor < 120.0, "{floor}");
    assert_eq!(num(&inst, "grown-h"), floor, "held at grip-min");
    assert_eq!(num(&inst, "fixed-h"), 100.0);
}

/// The dialog as it was before the scrolling body, the reference every
/// short dialog must still match pixel for pixel.
const MODALS: &str = r#"
import { Theme, Strings } from "theme.slint";
import { AppButton, ConfirmModal } from "components.slint";

component RefModal inherits Rectangle {
    in property <string> title;
    in property <string> body;
    in property <string> confirm-label;
    in property <string> cancel-label: Strings.close-ws-cancel;
    in property <string> alt-label;
    in property <length> dialog-width: 400px;
    width: 100%;
    height: 100%;
    cm-card := Rectangle {
        width: min(max(root.dialog-width, dlg.preferred-width), root.width - 48px);
        height: dlg.preferred-height;
        x: (parent.width - self.width) / 2;
        y: (parent.height - self.height) / 2;
        dlg := VerticalLayout {
            padding: 22px;
            spacing: 12px;
            Text {
                text: root.title;
                font-size: Theme.fs-h2;
                font-weight: 700;
                wrap: word-wrap;
            }
            if root.body != "": Text {
                text: root.body;
                font-size: Theme.fs-body;
                wrap: word-wrap;
                preferred-width: 0;
            }
            @children
            Rectangle {
                height: 4px;
            }
            HorizontalLayout {
                spacing: 10px;
                Rectangle {
                    horizontal-stretch: 1;
                }
                if root.cancel-label != "": AppButton {
                    label: root.cancel-label;
                }
                if root.alt-label != "": AppButton {
                    label: root.alt-label;
                }
                AppButton {
                    label: root.confirm-label;
                    primary: true;
                }
            }
        }
    }
}

component Kid inherits Rectangle {
    height: 100px;
    background: #888;
}

export component Lab inherits Window {
    in property <string> head: "Title";
    in property <string> body;
    in property <string> alt;
    in property <int> kids;
    in property <length> kid-w: 10px;
    in property <bool> reference;
    if !root.reference: ConfirmModal {
        title: root.head;
        body: root.body;
        alt-label: root.alt;
        confirm-label: "OK";
        cancel-label: "Cancel";
        for i in root.kids: Kid { preferred-width: root.kid-w; }
    }
    if root.reference: RefModal {
        title: root.head;
        body: root.body;
        alt-label: root.alt;
        confirm-label: "OK";
        cancel-label: "Cancel";
        for i in root.kids: Kid { preferred-width: root.kid-w; }
    }
}
"#;

type Rect = (f32, f32, f32, f32);

fn rect(h: &ElementHandle) -> Rect {
    let p = h.absolute_position();
    let s = h.size();
    (p.x, p.y, s.width, s.height)
}

/// The card, its buttons and its children, measured.
fn measure(inst: &ComponentInstance, card_id: &str) -> Vec<Rect> {
    let card = one(inst, card_id);
    let mut out = vec![rect(&card)];
    out.extend(card.query_descendants().match_type_name("AppButton").find_all().iter().map(rect));
    out.extend(ElementHandle::find_by_element_type_name(inst, "Kid").map(|k| rect(&k)));
    out
}

fn configure(inst: &ComponentInstance, body: &str, alt: &str, kids: i32, kid_w: f64) {
    inst.set_property("body", Value::String(body.into())).expect("body");
    inst.set_property("alt", Value::String(alt.into())).expect("alt");
    inst.set_property("kids", Value::Number(f64::from(kids))).expect("kids");
    inst.set_property("kid-w", Value::Number(kid_w)).expect("kid-w");
}

#[test]
fn a_dialog_that_fits_looks_as_before() {
    i_slint_backend_testing::init_no_event_loop();
    let long = "word ".repeat(80);
    let cases: [(&str, &str, i32, f64); 6] = [
        ("", "", 0, 10.0),
        ("A short body.", "", 0, 10.0),
        ("A short body.", "", 2, 10.0),
        ("", "", 1, 10.0),
        (long.as_str(), "Alt", 1, 10.0),
        ("Body.", "", 1, 600.0),
    ];
    for (body, alt, kids, kid_w) in cases {
        let (inst, _shown) = lab(MODALS, 900, 800);
        configure(&inst, body, alt, kids, kid_w);
        let now = measure(&inst, "ConfirmModal::cm-card");
        inst.set_property("reference", Value::Bool(true)).expect("reference");
        let before = measure(&inst, "RefModal::cm-card");
        assert_eq!(now, before, "body={body:.12} alt={alt} kids={kids} kid_w={kid_w}");
        assert_eq!(now.len(), if alt.is_empty() { 3 } else { 4 } + kids as usize, "every piece measured");
    }
}

#[test]
fn a_tall_dialog_keeps_title_and_buttons_and_scrolls_its_body() {
    i_slint_backend_testing::init_no_event_loop();
    let (inst, _shown) = lab(MODALS, 800, 600);
    configure(&inst, "Body.", "", 10, 10.0);
    let card = rect(&one(&inst, "ConfirmModal::cm-card"));
    assert_eq!(card.3, 600.0 - 48.0, "the card stops 48px short of the window");
    assert_eq!(card.1, 24.0);
    let title = rect(&one(&inst, "ConfirmModal::cm-title"));
    assert!(title.1 >= card.1 && title.1 + title.3 <= card.1 + card.3, "title inside: {title:?}");
    let buttons = one(&inst, "ConfirmModal::cm-card").query_descendants().match_type_name("AppButton").find_all();
    assert_eq!(buttons.len(), 2);
    for b in &buttons {
        let r = rect(b);
        assert!(r.1 + r.3 <= card.1 + card.3, "button inside the card: {r:?} {card:?}");
    }
    let body = one(&inst, "ConfirmModal::cm-body");
    let title_before = rect(&one(&inst, "ConfirmModal::cm-title"));
    let first_kid = || rect(&ElementHandle::find_by_element_type_name(&inst, "Kid").next().expect("a kid in view"));
    let kid_before = first_kid();
    inst.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: centre(&body),
        delta_x: 0.0,
        delta_y: -200.0,
    });
    assert_eq!(rect(&one(&inst, "ConfirmModal::cm-title")), title_before, "the title stays");
    assert!(first_kid().1 < kid_before.1, "the body scrolled: {kid_before:?} -> {:?}", first_kid());
}
