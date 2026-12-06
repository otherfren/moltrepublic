// SPDX-License-Identifier: GPL-3.0-or-later
//! The graph canvas pieces (`ui/graph.slint`, docs_archive/robo_scrum/board_graph.md S0):
//! what the software renderer draws, model-driven geometry on a 2D
//! canvas, and the hand-built card drag.

use super::lab::*;
use i_slint_backend_testing::ElementHandle;
use slint::platform::PointerEventButton;
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, VecModel};
use slint_interpreter::{Struct, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// An edge (down, across, down) and a lone head on white, rendered by
/// the software renderer the `[ui] renderer` setting can select.
#[test]
fn software_renderer_draws_the_edge_and_its_path_head() {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            renderer_name: Some("software".into()),
            ..Default::default()
        },
    )))
    .expect("platform");
    let (inst, _shown) = lab(
        r#"import { GraphEdge, ArrowHead } from "graph.slint";
        export component Lab inherits Window {
            background: white;
            GraphEdge { x0: 20px; y0: 10px; mid-y: 40px; x1: 80px; y1: 90px; ink: black; thickness: 2px; head-size: 20px; }
            ArrowHead { tip-x: 150px; tip-y: 100px; size: 40px; ink: #ff0000; }
        }"#,
        200,
        120,
    );
    let shot = inst.window().take_snapshot().expect("snapshot");
    let px = |x: usize, y: usize| {
        let p = shot.as_slice()[y * shot.width() as usize + x];
        (p.r, p.g, p.b)
    };
    assert_eq!(shot.width(), 200);
    assert_eq!(px(20, 25), (0, 0, 0), "first segment, down");
    assert_eq!(px(50, 40), (0, 0, 0), "second segment, across");
    assert_eq!(px(80, 60), (0, 0, 0), "third segment, down");
    assert_eq!(px(80, 85), (0, 0, 0), "edge head, near its tip");
    assert_eq!(px(65, 80), (255, 255, 255), "beside the head");
    // the head is a Path: base 130..170 at y 68, tip at (150, 100)
    assert_eq!(px(150, 80), (255, 0, 0), "inside the triangle");
    assert_eq!(px(150, 96), (255, 0, 0), "near the tip");
    assert_eq!(px(133, 95), (255, 255, 255), "outside a slanted side");
    assert_eq!(px(150, 60), (255, 255, 255), "above the base");
}

const CANVAS: &str = r#"
import { GraphCanvas, DragCard, GraphDrag } from "graph.slint";
export struct Card { key: string, x: length, y: length, w: length, h: length }
export component Lab inherits Window {
    in property <[Card]> cards;
    in property <length> cw: 1000px;
    in property <length> ch: 800px;
    out property <length> sx: canvas.scroll-x;
    out property <length> sy: canvas.scroll-y;
    out property <bool> ghost-live: GraphDrag.live;
    callback card-clicked(string);
    callback right(string, length, length);
    callback moved(string, length, length);
    callback dropped(string, length, length);
    callback bg-clicked(length, length);
    public function scroll(x: length, y: length) { canvas.scroll-to(x, y); }
    canvas := GraphCanvas {
        x: 10px;
        y: 20px;
        width: 300px;
        height: 200px;
        content-width: root.cw;
        content-height: root.ch;
        background-clicked(x, y) => { root.bg-clicked(x, y); }
        for c in root.cards: card := DragCard {
            key: c.key;
            x: c.x;
            y: c.y;
            width: c.w;
            height: c.h;
            background: #ddd;
            clicked(k) => { root.card-clicked(k); }
            right-pressed(k, x, y) => { root.right(k, x, y); }
            drag-moved(k, x, y) => { root.moved(k, x, y); }
            dropped(k, x, y) => { root.dropped(k, x, y); }
            handle := TouchArea { x: parent.width - 12px; y: 0px; width: 12px; height: 12px; }
        }
    }
}
"#;

fn card(key: &str, x: f64, y: f64) -> Value {
    Value::Struct(Struct::from_iter([
        ("key".to_string(), Value::String(key.into())),
        ("x".to_string(), Value::Number(x)),
        ("y".to_string(), Value::Number(y)),
        ("w".to_string(), Value::Number(120.0)),
        ("h".to_string(), Value::Number(60.0)),
    ]))
}

type Calls = Rc<RefCell<Vec<String>>>;

/// The canvas with two cards; every callback is logged as a line.
fn canvas() -> (slint_interpreter::ComponentInstance, LabShown, Rc<VecModel<Value>>, Calls) {
    i_slint_backend_testing::init_no_event_loop();
    let (inst, shown) = lab(CANVAS, 400, 300);
    let model = Rc::new(VecModel::from(vec![card("a", 20.0, 30.0), card("b", 200.0, 150.0)]));
    inst.set_property("cards", Value::Model(ModelRc::from(model.clone()))).expect("cards");
    let calls: Calls = Rc::default();
    for name in ["card-clicked", "right", "moved", "dropped", "bg-clicked"] {
        let log = calls.clone();
        inst.set_callback(name, move |args| {
            let parts: Vec<String> = args
                .iter()
                .map(|v| match v {
                    Value::String(s) => s.to_string(),
                    Value::Number(n) => format!("{n:.0}"),
                    other => format!("{other:?}"),
                })
                .collect();
            log.borrow_mut().push(format!("{name} {}", parts.join(" ")));
            Value::Void
        })
        .expect(name);
    }
    (inst, shown, model, calls)
}

fn cards(inst: &slint_interpreter::ComponentInstance) -> Vec<ElementHandle> {
    ElementHandle::find_by_element_id(inst, "Lab::card").collect()
}

fn pos(h: &ElementHandle) -> (f32, f32) {
    let p = h.absolute_position();
    (p.x, p.y)
}

#[test]
fn cards_sit_where_the_model_puts_them_and_survive_a_patch() {
    let (inst, _shown, model, _) = canvas();
    let c = cards(&inst);
    assert_eq!(c.len(), 2);
    // canvas at (10, 20), unscrolled
    assert_eq!(pos(&c[0]), (30.0, 50.0));
    assert_eq!(pos(&c[1]), (210.0, 170.0));
    assert_eq!(c[1].size().width, 120.0);

    model.set_row_data(0, card("a", 60.0, 90.0));
    let after = cards(&inst);
    assert_eq!(after.len(), 2);
    assert!(c[0].is_valid() && c[1].is_valid(), "patched in place: the elements live on");
    assert_eq!(pos(&c[0]), (70.0, 110.0));

    // the element search skips what the canvas clips, so inside the view
    model.push(card("c", 100.0, 120.0));
    assert_eq!(cards(&inst).len(), 3);
    assert!(c[0].is_valid(), "a push keeps the rows");
}

#[test]
fn the_canvas_scrolls_both_axes() {
    let (inst, _shown, _, _) = canvas();
    let c = cards(&inst);
    inst.invoke("scroll", &[Value::Number(-150.0), Value::Number(-100.0)]).expect("scroll");
    assert_eq!((num(&inst, "sx"), num(&inst, "sy")), (-150.0, -100.0));
    assert_eq!(pos(&c[1]), (60.0, 70.0));
    // clamped to the content: 1000 x 800 in 300 x 200
    inst.invoke("scroll", &[Value::Number(-5000.0), Value::Number(10.0)]).expect("scroll");
    assert_eq!((num(&inst, "sx"), num(&inst, "sy")), (-700.0, 0.0));
}

#[test]
fn the_wheel_scrolls_and_a_background_drag_pans() {
    let (inst, _shown, _, calls) = canvas();
    let empty = LogicalPosition::new(250.0, 60.0);
    inst.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: empty,
        delta_x: 0.0,
        delta_y: -60.0,
    });
    assert_eq!(num(&inst, "sy"), -60.0);
    drag(&inst, empty, LogicalPosition::new(150.0, 40.0), 5);
    assert_eq!((num(&inst, "sx"), num(&inst, "sy")), (-100.0, -80.0));
    assert!(calls.borrow().is_empty(), "a pan is neither a drag nor a click: {calls:?}");
}

#[test]
fn a_click_is_a_click() {
    let (inst, _shown, _, calls) = canvas();
    let at = centre(&cards(&inst)[0]);
    drag(&inst, at, LogicalPosition::new(at.x + 4.0, at.y + 3.0), 2);
    assert_eq!(*calls.borrow(), vec!["card-clicked a".to_string()]);
}

#[test]
fn a_drag_shows_a_ghost_and_reports_the_drop() {
    let (inst, _shown, _, calls) = canvas();
    let c = cards(&inst);
    // card a at canvas (20, 30), 120 x 60: its centre is (80, 60) in the viewport
    let at = centre(&c[0]);
    press(&inst, at, PointerEventButton::Left);
    move_to(&inst, LogicalPosition::new(at.x + 40.0, at.y + 10.0));
    move_to(&inst, LogicalPosition::new(at.x + 90.0, at.y + 100.0));
    let ghost = one(&inst, "GraphCanvas::ghost");
    let g = ghost.absolute_position();
    assert_eq!((g.x, g.y), (30.0 + 90.0, 50.0 + 100.0), "the ghost follows the pointer");
    assert_eq!(ghost.size().width, 120.0);
    assert!(flag(&inst, "ghost-live"));
    release(&inst, LogicalPosition::new(at.x + 90.0, at.y + 100.0));
    assert!(!flag(&inst, "ghost-live"), "the ghost goes with the drop");
    let log = calls.borrow().clone();
    assert_eq!(log.last().map(String::as_str), Some("dropped a 170 160"), "{log:?}");
    assert!(log.iter().any(|l| l == "moved a 120 70"), "{log:?}");
    assert!(!log.iter().any(|l| l.starts_with("card-clicked")), "the drop is no click: {log:?}");
    assert_eq!((num(&inst, "sx"), num(&inst, "sy")), (0.0, 0.0), "the canvas did not flick");

    // the next plain click counts again
    calls.borrow_mut().clear();
    let b = centre(&c[1]);
    drag(&inst, b, b, 1);
    assert_eq!(*calls.borrow(), vec!["card-clicked b".to_string()]);
}

#[test]
fn a_drop_outside_the_card_does_not_eat_the_next_click() {
    let (inst, _shown, _, calls) = canvas();
    let at = centre(&cards(&inst)[0]);
    drag(&inst, at, LogicalPosition::new(at.x + 150.0, at.y + 120.0), 4);
    assert!(calls.borrow().last().is_some_and(|l| l.starts_with("dropped a")));
    calls.borrow_mut().clear();
    drag(&inst, at, at, 1);
    assert_eq!(*calls.borrow(), vec!["card-clicked a".to_string()]);
}

#[test]
fn a_right_press_reports_the_card_and_point() {
    let (inst, _shown, _, calls) = canvas();
    let at = centre(&cards(&inst)[1]);
    press(&inst, at, PointerEventButton::Right);
    assert_eq!(*calls.borrow(), vec!["right b 260 180".to_string()]);
}

#[test]
fn a_child_handle_keeps_its_own_press() {
    let (inst, _shown, _, calls) = canvas();
    let handle = ElementHandle::find_by_element_id(&inst, "Lab::handle").next().expect("handle");
    let at = centre(&handle);
    drag(&inst, at, LogicalPosition::new(at.x + 40.0, at.y + 40.0), 4);
    assert!(calls.borrow().is_empty(), "{calls:?}");
}

#[test]
fn a_click_on_the_background_reports_viewport_coordinates() {
    let (inst, _shown, _, calls) = canvas();
    inst.invoke("scroll", &[Value::Number(-100.0), Value::Number(-50.0)]).expect("scroll");
    let at = LogicalPosition::new(300.0, 30.0);
    drag(&inst, at, at, 1);
    assert_eq!(*calls.borrow(), vec!["bg-clicked 390 60".to_string()]);
}
