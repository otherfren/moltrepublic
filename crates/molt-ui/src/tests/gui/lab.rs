// SPDX-License-Identifier: GPL-3.0-or-later
//! A lone component on the testing backend: a small `.slint` source that
//! imports from the window crate's `ui/` is compiled by the interpreter,
//! so a generic component is tested before any screen uses it.

use i_slint_backend_testing::ElementHandle;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition};
use slint_interpreter::{ComponentInstance, Value};

/// Hides the lab window when dropped (see `Shown`).
#[must_use = "bind it (`let _shown = …`): dropping it hides the window"]
pub(super) struct LabShown(ComponentInstance);

impl Drop for LabShown {
    fn drop(&mut self) {
        let _ = self.0.hide();
    }
}

/// Compile `source` (its imports resolve in `molt-ui-window/ui/`), create
/// the component named `Lab`, size its window and show it headless.
pub(super) fn lab(source: &str, width: u32, height: u32) -> (ComponentInstance, LabShown) {
    let ui_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../molt-ui-window/ui");
    let compiler = slint_interpreter::Compiler::default();
    let mut build = std::pin::pin!(compiler.build_from_source(source.into(), ui_dir.join("lab.slint")));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let std::task::Poll::Ready(result) = std::future::Future::poll(build.as_mut(), &mut cx) else {
        panic!("the compiler returned Pending");
    };
    let errors: Vec<String> = result
        .diagnostics()
        .filter(|d| d.level() == slint_interpreter::DiagnosticLevel::Error)
        .map(|d| d.to_string())
        .collect();
    assert!(errors.is_empty(), "lab source: {errors:#?}");
    let inst = result.component("Lab").expect("a component named Lab").create().expect("create lab");
    inst.window().set_size(slint::PhysicalSize::new(width, height));
    inst.show().expect("show headless");
    let shown = LabShown(inst.clone_strong());
    (inst, shown)
}

pub(super) fn num(inst: &ComponentInstance, prop: &str) -> f64 {
    match inst.get_property(prop).expect(prop) {
        Value::Number(n) => n,
        other => panic!("{prop}: not a number: {other:?}"),
    }
}

pub(super) fn flag(inst: &ComponentInstance, prop: &str) -> bool {
    match inst.get_property(prop).expect(prop) {
        Value::Bool(b) => b,
        other => panic!("{prop}: not a bool: {other:?}"),
    }
}

pub(super) fn one(inst: &ComponentInstance, id: &str) -> ElementHandle {
    ElementHandle::find_by_element_id(inst, id).next().unwrap_or_else(|| panic!("no element {id}"))
}

pub(super) fn centre(h: &ElementHandle) -> LogicalPosition {
    let p = h.absolute_position();
    let s = h.size();
    LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0)
}

pub(super) fn press(inst: &ComponentInstance, at: LogicalPosition, button: PointerEventButton) {
    inst.window().dispatch_event(WindowEvent::PointerMoved { position: at });
    inst.window().dispatch_event(WindowEvent::PointerPressed { position: at, button });
}

pub(super) fn move_to(inst: &ComponentInstance, at: LogicalPosition) {
    inst.window().dispatch_event(WindowEvent::PointerMoved { position: at });
}

pub(super) fn release(inst: &ComponentInstance, at: LogicalPosition) {
    inst.window()
        .dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left });
}

/// Press at `from`, move in `steps` even steps to `to`, release there.
pub(super) fn drag(inst: &ComponentInstance, from: LogicalPosition, to: LogicalPosition, steps: u32) {
    press(inst, from, PointerEventButton::Left);
    for i in 1..=steps {
        let f = i as f32 / steps as f32;
        move_to(inst, LogicalPosition::new(from.x + (to.x - from.x) * f, from.y + (to.y - from.y) * f));
    }
    release(inst, to);
}
