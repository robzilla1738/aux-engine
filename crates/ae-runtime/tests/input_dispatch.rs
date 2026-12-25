#![forbid(unsafe_code)]

//! Unit and integration tests for `ae_runtime::input` (INPUT-01).

use std::cell::RefCell;

use ae_base::NodeSlot;
use ae_dom::Document;
use ae_layout::ConstraintSpace;
use ae_render_tree::RenderTree;
use ae_runtime::dom::layout_tree::LayoutArena;
use ae_runtime::input::{
    InputDispatcher, InputEventSink, InputModifiers, NativeCompositionAction,
    NativeCompositionEvent, NativeKeyAction, NativeKeyEvent, NativePointerAction,
    NativePointerEvent, NativePointerType, NativeTouchEvent, NativeTouchPoint,
    NativeWheelDeltaMode, NativeWheelEvent, PointerCaptureTable, PointerSample, TextSelection,
    closest_link_slot, collect_focusables,
};

#[derive(Debug, Default)]
struct RecordingSink {
    events: Vec<(String, NodeSlot, bool, bool)>,
    cancel_next: Option<String>,
    last_coalesced: usize,
    last_predicted: usize,
    last_touches: usize,
    last_changed: usize,
    last_related: Option<NodeSlot>,
}

impl RecordingSink {
    fn allow_or_cancel(&mut self, type_name: &str) -> bool {
        if self.cancel_next.as_deref() == Some(type_name) {
            self.cancel_next = None;
            return false;
        }
        true
    }
}

impl InputEventSink for RecordingSink {
    fn pointer_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        event: &NativePointerEvent,
        related_target: Option<NodeSlot>,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<bool, String> {
        self.events
            .push((type_name.to_owned(), target, bubbles, cancelable));
        self.last_coalesced = event.coalesced.len();
        self.last_predicted = event.predicted.len();
        self.last_related = related_target;
        Ok(self.allow_or_cancel(type_name))
    }

    fn mouse_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        _x: f64,
        _y: f64,
        _button: i32,
        _buttons: u16,
        _detail: u32,
        _modifiers: InputModifiers,
        related_target: Option<NodeSlot>,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<bool, String> {
        self.events
            .push((type_name.to_owned(), target, bubbles, cancelable));
        self.last_related = related_target;
        Ok(self.allow_or_cancel(type_name))
    }

    fn wheel_event(&mut self, target: NodeSlot, _event: &NativeWheelEvent) -> Result<bool, String> {
        self.events.push(("wheel".to_owned(), target, true, true));
        Ok(self.allow_or_cancel("wheel"))
    }

    fn key_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        _event: &NativeKeyEvent,
    ) -> Result<bool, String> {
        self.events.push((type_name.to_owned(), target, true, true));
        Ok(self.allow_or_cancel(type_name))
    }

    fn composition_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        _data: &str,
    ) -> Result<bool, String> {
        self.events.push((
            type_name.to_owned(),
            target,
            true,
            type_name == "compositionstart",
        ));
        Ok(self.allow_or_cancel(type_name))
    }

    fn input_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        _data: Option<&str>,
        _input_type: &str,
        _is_composing: bool,
        cancelable: bool,
    ) -> Result<bool, String> {
        self.events
            .push((type_name.to_owned(), target, true, cancelable));
        Ok(self.allow_or_cancel(type_name))
    }

    fn text_selection(&mut self, _target: NodeSlot) -> Result<Option<TextSelection>, String> {
        Ok(None)
    }

    fn set_text_selection(
        &mut self,
        _target: NodeSlot,
        _selection: TextSelection,
    ) -> Result<(), String> {
        Ok(())
    }

    fn focus_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        bubbles: bool,
        related_target: Option<NodeSlot>,
    ) -> Result<(), String> {
        self.events
            .push((type_name.to_owned(), target, bubbles, false));
        self.last_related = related_target;
        Ok(())
    }

    fn touch_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        lists: ae_runtime::input::TouchLists<'_>,
        _modifiers: InputModifiers,
        cancelable: bool,
    ) -> Result<bool, String> {
        self.events
            .push((type_name.to_owned(), target, true, cancelable));
        self.last_touches = lists.touches.len();
        self.last_changed = lists.changed_touches.len();
        Ok(self.allow_or_cancel(type_name))
    }
}

fn pointer_ev(
    action: NativePointerAction,
    x: f64,
    y: f64,
    button: i32,
    click_count: u8,
) -> NativePointerEvent {
    NativePointerEvent {
        pointer_id: 7,
        pointer_type: NativePointerType::Pen,
        action,
        button,
        buttons: u16::from(action == NativePointerAction::Down),
        click_count,
        modifiers: InputModifiers::default(),
        is_primary: true,
        sample: PointerSample {
            x,
            y,
            pressure: 0.75,
            tilt_x: 10.0,
            tilt_y: -5.0,
            twist: 45.0,
            timestamp_us: 100,
        },
        coalesced: vec![PointerSample {
            x: x - 2.0,
            y: y - 1.0,
            pressure: 0.5,
            ..PointerSample::default()
        }],
        predicted: vec![PointerSample {
            x: x + 3.0,
            y: y + 1.0,
            pressure: 0.8,
            ..PointerSample::default()
        }],
    }
}

fn sample_doc() -> Result<(RefCell<Document>, NodeSlot, NodeSlot, NodeSlot), String> {
    let mut doc = Document::new().map_err(|e| e.to_string())?;
    let root = doc.root();
    let html = doc.create_element("html").map_err(|e| e.to_string())?;
    let body = doc.create_element("body").map_err(|e| e.to_string())?;
    let link = doc.create_element("a").map_err(|e| e.to_string())?;
    doc.set_attribute(link, "href", "/next")
        .map_err(|e| e.to_string())?;
    doc.set_attribute(link, "id", "lnk")
        .map_err(|e| e.to_string())?;
    let input = doc.create_element("input").map_err(|e| e.to_string())?;
    doc.set_attribute(input, "type", "text")
        .map_err(|e| e.to_string())?;
    let btn = doc.create_element("button").map_err(|e| e.to_string())?;
    doc.append_child(root, html).map_err(|e| e.to_string())?;
    doc.append_child(html, body).map_err(|e| e.to_string())?;
    doc.append_child(body, link).map_err(|e| e.to_string())?;
    doc.append_child(body, input).map_err(|e| e.to_string())?;
    doc.append_child(body, btn).map_err(|e| e.to_string())?;
    Ok((RefCell::new(doc), link, input, btn))
}

#[test]
fn pointer_capture_table_transitions_and_implicit_release() {
    let a = NodeSlot::new(1, 0);
    let b = NodeSlot::new(2, 0);
    let mut table = PointerCaptureTable::new();
    table.set_pending(3, a);
    assert!(table.has_capture(3, a));
    assert_eq!(table.active_target(3), None);
    let t1 = table.process_pending(3);
    assert_eq!(t1.lost, None);
    assert_eq!(t1.got, Some(a));
    assert_eq!(table.active_target(3), Some(a));
    table.set_pending(3, b);
    let t2 = table.process_pending(3);
    assert_eq!(t2.lost, Some(a));
    assert_eq!(t2.got, Some(b));
    assert_eq!(table.release_implicit(3), Some(b));
    assert_eq!(table.active_target(3), None);
    table.set_pending(4, a);
    let _ = table.process_pending(4);
    assert_eq!(table.revoke_node(a), vec![(4, a)]);
}

#[test]
fn pointer_dispatch_orders_capture_hover_mouse_click_and_samples() -> Result<(), String> {
    let (doc, link, _input, btn) = sample_doc()?;
    let mut disp = InputDispatcher::new();
    let mut sink = RecordingSink::default();

    let down = pointer_ev(NativePointerAction::Down, 10.0, 20.0, 0, 1);
    let out = disp.dispatch_pointer(&mut sink, &doc, Some(link), &down)?;
    assert!(out.allowed);
    assert!(out.changes.hover);
    assert_eq!(sink.last_coalesced, 1);
    assert_eq!(sink.last_predicted, 1);
    let names: Vec<&str> = sink.events.iter().map(|e| e.0.as_str()).collect();
    assert!(names.starts_with(&["pointerover", "pointerenter", "pointerdown", "mousedown"]));

    // Pending capture redirects move onto `btn` and emits `gotpointercapture`.
    sink.events.clear();
    disp.capture.set_pending(7, btn);
    let mv = pointer_ev(NativePointerAction::Move, 50.0, 60.0, -1, 0);
    let out_mv = disp.dispatch_pointer(&mut sink, &doc, Some(link), &mv)?;
    assert_eq!(out_mv.capture_transitions, 1);
    assert_eq!(sink.events[0].0, "gotpointercapture");
    assert_eq!(sink.events[0].1, btn);

    // `pointerup` fires `click`, reports activation target, and releases capture
    // implicitly. A captured pointer clicks its capture target (Pointer Events 3
    // §11; WPT `pointerevent_click_during_capture`), not where it was pressed.
    sink.events.clear();
    let up = pointer_ev(NativePointerAction::Up, 50.0, 60.0, 0, 1);
    let out_up = disp.dispatch_pointer(&mut sink, &doc, Some(link), &up)?;
    assert!(out_up.allowed);
    assert_eq!(out_up.activation_target, Some(btn));
    assert!(
        sink.events.iter().any(|e| e.0 == "click" && e.1 == btn),
        "{:?}",
        sink.events
    );
    assert_eq!(out_up.capture_transitions, 1);
    assert_eq!(disp.capture.active_target(7), None);
    let up_names: Vec<&str> = sink.events.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(
        up_names,
        vec!["pointerup", "mouseup", "click", "lostpointercapture"]
    );
    Ok(())
}

#[test]
fn wheel_and_touch_dispatch_without_eval() -> Result<(), String> {
    let (doc, link, _input, _btn) = sample_doc()?;
    let mut disp = InputDispatcher::new();
    let mut sink = RecordingSink::default();

    // Wheel line mode scales by 16 px; cancel suppresses scroll.
    let wheel = NativeWheelEvent {
        x: 5.0,
        y: 5.0,
        dx: 0.0,
        dy: 3.0,
        dz: 0.0,
        delta_mode: NativeWheelDeltaMode::Line,
        modifiers: InputModifiers::default(),
        timestamp_us: 1,
    };
    let w_ok = disp.dispatch_wheel(&mut sink, link, &wheel, 600.0)?;
    assert_eq!(w_ok.scroll_delta, Some((0.0, 48.0)));
    sink.cancel_next = Some("wheel".to_owned());
    let w_cancel = disp.dispatch_wheel(&mut sink, link, &wheel, 600.0)?;
    assert_eq!(w_cancel.scroll_delta, None);

    // Multi-touch tracks active contacts across start/move/end.
    let t1 = NativeTouchPoint {
        id: 1,
        x: 10.0,
        y: 10.0,
        radius_x: 4.0,
        radius_y: 4.0,
        rotation_angle: 0.0,
        force: 0.5,
    };
    let _ = disp.dispatch_touch(
        &mut sink,
        &doc,
        link,
        &NativeTouchEvent {
            action: NativePointerAction::Down,
            changed: vec![t1],
            modifiers: InputModifiers::default(),
            timestamp_us: 2,
        },
    )?;
    assert_eq!(sink.last_touches, 1);
    let _ = disp.dispatch_touch(
        &mut sink,
        &doc,
        link,
        &NativeTouchEvent {
            action: NativePointerAction::Up,
            changed: vec![t1],
            modifiers: InputModifiers::default(),
            timestamp_us: 3,
        },
    )?;
    assert_eq!(sink.last_touches, 0);
    assert_eq!(sink.last_changed, 1);
    Ok(())
}

#[test]
fn key_and_ime_dispatch_edit_controls_without_eval() -> Result<(), String> {
    let (doc, _link, input, _btn) = sample_doc()?;
    let mut disp = InputDispatcher::new();
    let mut sink = RecordingSink::default();

    // Key inserts text natively and fires keydown -> beforeinput -> input.
    sink.events.clear();
    let k = NativeKeyEvent {
        action: NativeKeyAction::Down,
        key: "a".to_owned(),
        code: "KeyA".to_owned(),
        text: "a".to_owned(),
        modifiers: InputModifiers::default(),
        repeat: false,
        is_composing: false,
        timestamp_us: 4,
    };
    let k_out = disp.dispatch_key(&mut sink, &doc, input, &k)?;
    assert!(k_out.changes.edited);
    assert_eq!(
        doc.borrow_mut()
            .control_value(input)
            .map_err(|e| e.to_string())?,
        "a"
    );
    let knames: Vec<&str> = sink.events.iter().map(|e| e.0.as_str()).collect();
    // UI Events §5.6: a key that types fires `keypress` after `keydown`.
    assert_eq!(knames, vec!["keydown", "keypress", "beforeinput", "input"]);

    // Backspace deletes last char.
    let bs = NativeKeyEvent {
        action: NativeKeyAction::Down,
        key: "Backspace".to_owned(),
        code: "Backspace".to_owned(),
        text: String::new(),
        modifiers: InputModifiers::default(),
        repeat: false,
        is_composing: false,
        timestamp_us: 5,
    };
    let bs_out = disp.dispatch_key(&mut sink, &doc, input, &bs)?;
    assert!(bs_out.changes.edited);
    assert_eq!(
        doc.borrow_mut()
            .control_value(input)
            .map_err(|e| e.to_string())?,
        ""
    );

    // IME preedit -> commit inserts text without attribute hacks.
    sink.events.clear();
    let _ = disp.dispatch_composition(
        &mut sink,
        &doc,
        input,
        &NativeCompositionEvent {
            action: NativeCompositionAction::Preedit,
            text: "にほん".to_owned(),
            timestamp_us: 6,
        },
    )?;
    assert!(disp.is_composing());
    let c_out = disp.dispatch_composition(
        &mut sink,
        &doc,
        input,
        &NativeCompositionEvent {
            action: NativeCompositionAction::Commit,
            text: "日本".to_owned(),
            timestamp_us: 7,
        },
    )?;
    assert!(c_out.changes.edited);
    assert!(!disp.is_composing());
    assert_eq!(
        doc.borrow_mut()
            .control_value(input)
            .map_err(|e| e.to_string())?,
        "日本"
    );
    Ok(())
}

#[test]
fn links_and_focusables_come_from_the_live_tree() -> Result<(), String> {
    let (doc_ref, link, input, btn) = sample_doc()?;
    {
        let mut doc = doc_ref.borrow_mut();
        for slot in [link, input, btn] {
            doc.set_attribute(slot, "style", "display:block;width:80px;height:20px")
                .map_err(|e| e.to_string())?;
        }
        doc.set_attribute(btn, "tabindex", "1")
            .map_err(|e| e.to_string())?;
    }
    let doc = doc_ref.borrow();
    let styles = RenderTree::build(&doc);
    let fonts = std::sync::Arc::new(ae_text::FontSet::new(Vec::new()));
    let arena = LayoutArena::build(&doc, &styles, fonts).map_err(|e| e.to_string())?;
    let laid = arena
        .layout(&ConstraintSpace::horizontal(300.0))
        .map_err(|e| e.to_string())?;
    let root = &laid.fragment_tree.root;

    assert_eq!(
        closest_link_slot(&doc, link).map(|(_, h)| h),
        Some("/next".to_owned())
    );

    // Focusables place positive `tabindex=1` (`btn`) before `0` (`link`, `input`).
    let stops = collect_focusables(root, &doc, 16);
    assert_eq!(stops.len(), 3);
    assert_eq!(stops[0].slot, btn);
    assert_eq!(stops[1].slot, link);
    assert_eq!(stops[2].slot, input);
    Ok(())
}

#[test]
fn pointer_up_activation_follows_click_not_pointerup_or_mouseup() -> Result<(), String> {
    for canceled in ["pointerup", "mouseup"] {
        let (doc, link, _input, _btn) = sample_doc()?;
        let mut disp = InputDispatcher::new();
        let mut sink = RecordingSink::default();
        let down = pointer_ev(NativePointerAction::Down, 10.0, 20.0, 0, 1);
        let out = disp.dispatch_pointer(&mut sink, &doc, Some(link), &down)?;
        assert!(out.allowed, "{canceled}: down");
        sink.cancel_next = Some(canceled.to_owned());
        sink.events.clear();
        let up = pointer_ev(NativePointerAction::Up, 10.0, 20.0, 0, 1);
        let out = disp.dispatch_pointer(&mut sink, &doc, Some(link), &up)?;
        assert!(
            out.allowed,
            "{canceled}: up cancellation must not cancel activation"
        );
        assert_eq!(out.activation_target, Some(link), "{canceled}");
        assert!(
            sink.events.iter().any(|event| event.0 == "click"),
            "{canceled}: click still fires: {:?}",
            sink.events
        );
    }

    let (doc, link, _input, _btn) = sample_doc()?;
    let mut disp = InputDispatcher::new();
    let mut sink = RecordingSink::default();
    let down = pointer_ev(NativePointerAction::Down, 10.0, 20.0, 0, 1);
    let _ = disp.dispatch_pointer(&mut sink, &doc, Some(link), &down)?;
    sink.cancel_next = Some("click".to_owned());
    let up = pointer_ev(NativePointerAction::Up, 10.0, 20.0, 0, 1);
    let out = disp.dispatch_pointer(&mut sink, &doc, Some(link), &up)?;
    assert!(!out.allowed, "a canceled click suppresses activation");
    assert_eq!(out.activation_target, None);
    Ok(())
}
