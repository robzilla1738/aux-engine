use ae_base::NodeSlot;
use ae_html::{Namespace, ShadowRootMode, SlotAssignmentMode};

use crate::{
    ActiveCssAnimation, ActiveOpacityTransition, ActivePropertyTransition, ClosedBy,
    CustomElementDefinition, CustomElementState, DialogPointer, Document, DomError, EventInit,
    EventPhase, ListenerEffect, ListenerOptions, MutationKind, ObserveOptions, PopoverKind,
    PopoverToggle, Reaction, ShadowOptions, StorageEvent, StorageEventInit, dialog_command_valid,
};

fn document() -> Result<Document, DomError> {
    Document::new()
}

fn record(capture: bool) -> ListenerOptions {
    ListenerOptions {
        capture,
        once: false,
        passive: false,
        effect: ListenerEffect::Record,
    }
}

fn open_shadow() -> ShadowOptions {
    ShadowOptions {
        mode: ShadowRootMode::Open,
        delegates_focus: false,
        slot_assignment: SlotAssignmentMode::Named,
        clonable: false,
        serializable: false,
    }
}

fn character_data_options() -> ObserveOptions {
    ObserveOptions {
        subtree: false,
        child_list: false,
        attributes: false,
        attribute_old_value: false,
        attribute_filter: None,
        character_data: true,
        character_data_old_value: false,
    }
}

fn child_list() -> ObserveOptions {
    ObserveOptions {
        subtree: false,
        child_list: true,
        attributes: false,
        attribute_old_value: false,
        attribute_filter: None,
        character_data: false,
        character_data_old_value: false,
    }
}

/// Spec: CSS Transitions 2 §2. A transition record stranded on a detached
/// element must not count as active work: the element is never restyled, so
/// counting it would spin a host event loop's pump forever.
#[test]
fn active_transition_counts_only_while_connected() -> Result<(), DomError> {
    let mut doc = document()?;
    let root = doc.root();
    let host = doc.create_element("div")?;
    doc.append_child(root, host)?;
    doc.with_transitions_mut(host, |state| {
        state.active_opacity = Some(ActiveOpacityTransition {
            from: 1.0,
            to: 0.0,
            start_ms: 0.0,
            duration_ms: 100.0,
            delay_ms: 0.0,
            easing: "linear".to_owned(),
        });
    })?;
    assert!(doc.has_active_transitions());
    assert!(!doc.has_geometry_affecting_transitions());
    doc.remove_child(root, host)?;
    assert!(!doc.has_active_transitions());
    Ok(())
}

/// Spec: CSS Animations 1 §4.2 / Web Animations 1 §3.5.3. A finite CSS
/// `@keyframes` animation stops reporting active once the document timeline
/// reaches `start_ms + delay_ms + duration_ms * iterations`, even on scriptless
/// pages that never drain JS animation events.
#[test]
fn finite_css_animation_settles_without_event_drain() -> Result<(), DomError> {
    let mut doc = document()?;
    let root = doc.root();
    let host = doc.create_element("div")?;
    doc.append_child(root, host)?;
    doc.set_transition_time_ms(0.0);
    doc.with_transitions_mut(host, |state| {
        state.active_animations.insert(
            "fade".to_owned(),
            ActiveCssAnimation {
                start_ms: 0.0,
                paused_at_ms: None,
                duration_ms: 200.0,
                delay_ms: 50.0,
                iterations: 1.0,
                started: false,
                last_iteration: 0,
                finished: false,
            },
        );
    })?;
    // Active during delay and active phase.
    assert!(doc.has_active_css_animations());
    doc.set_transition_time_ms(249.0);
    assert!(doc.has_active_css_animations());
    // Settles immediately at active end without needing `drain_pending_animation_events`.
    doc.set_transition_time_ms(250.0);
    assert!(!doc.has_active_css_animations());

    // Infinite animations stay active while unpaused and stop when paused.
    doc.with_transitions_mut(host, |state| {
        state.active_animations.insert(
            "spin".to_owned(),
            ActiveCssAnimation {
                start_ms: 0.0,
                paused_at_ms: None,
                duration_ms: 100.0,
                delay_ms: 0.0,
                iterations: f64::INFINITY,
                started: true,
                last_iteration: 0,
                finished: false,
            },
        );
    })?;
    assert!(doc.has_active_css_animations());
    doc.with_transitions_mut(host, |state| {
        if let Some(anim) = state.active_animations.get_mut("spin") {
            anim.paused_at_ms = Some(250.0);
        }
    })?;
    assert!(!doc.has_active_css_animations());
    Ok(())
}

/// Spec: CSS Transitions 1 §3 / CSSOM View §5. Strictly paint-only transitions
/// (`opacity`, `background-color`) do not affect layout or observer bounding
/// geometry, whereas `display`, `width`, and `transform` do.
#[test]
fn geometry_affecting_transitions_distinguishes_paint_only_from_layout() -> Result<(), DomError> {
    let mut doc = document()?;
    let root = doc.root();
    let host = doc.create_element("div")?;
    doc.append_child(root, host)?;
    doc.with_transitions_mut(host, |state| {
        state.active_properties.insert(
            "background-color".to_owned(),
            ActivePropertyTransition {
                from: "rgb(0, 0, 0)".to_owned(),
                to: "rgb(255, 255, 255)".to_owned(),
                start_ms: 0.0,
                duration_ms: 100.0,
                delay_ms: 0.0,
            },
        );
    })?;
    assert!(doc.has_active_transitions());
    assert!(!doc.has_geometry_affecting_transitions());

    doc.with_transitions_mut(host, |state| {
        state.active_properties.insert(
            "transform".to_owned(),
            ActivePropertyTransition {
                from: "translateX(0px)".to_owned(),
                to: "translateX(50px)".to_owned(),
                start_ms: 0.0,
                duration_ms: 100.0,
                delay_ms: 0.0,
            },
        );
    })?;
    assert!(doc.has_geometry_affecting_transitions());
    doc.set_transition_time_ms(99.0);
    assert!(doc.has_active_transitions());
    assert!(doc.has_geometry_affecting_transitions());
    // Transitions expire once the document clock reaches `start_ms + delay_ms + duration_ms`.
    doc.set_transition_time_ms(100.0);
    assert!(!doc.has_active_transitions());
    assert!(!doc.has_geometry_affecting_transitions());
    Ok(())
}

/// Spec: CSS Animations 1 §4.2. `next_animation_event_deadline_ms` schedules
/// exact `animationstart`, `animationiteration`, and `animationend` boundaries
/// and returns `None` once finished.
#[test]
fn next_animation_event_deadline_tracks_start_iteration_and_end() -> Result<(), DomError> {
    let mut doc = document()?;
    let root = doc.root();
    let host = doc.create_element("div")?;
    doc.append_child(root, host)?;
    doc.set_transition_time_ms(0.0);
    doc.with_transitions_mut(host, |state| {
        state.active_animations.insert(
            "slide".to_owned(),
            ActiveCssAnimation {
                start_ms: 0.0,
                paused_at_ms: None,
                duration_ms: 300.0,
                delay_ms: 50.0,
                iterations: 2.0,
                started: false,
                last_iteration: 0,
                finished: false,
            },
        );
    })?;
    assert_eq!(doc.next_animation_event_deadline_ms(), Some(50));
    doc.set_transition_time_ms(50.0);
    assert_eq!(doc.drain_pending_animation_events().len(), 1);
    assert_eq!(doc.next_animation_event_deadline_ms(), Some(350));
    doc.set_transition_time_ms(350.0);
    assert_eq!(doc.drain_pending_animation_events().len(), 1);
    assert_eq!(doc.next_animation_event_deadline_ms(), Some(650));
    doc.set_transition_time_ms(650.0);
    assert_eq!(doc.drain_pending_animation_events().len(), 1);
    assert_eq!(doc.next_animation_event_deadline_ms(), None);
    Ok(())
}

#[test]
fn replace_child_and_contains_follow_tree_order() -> Result<(), DomError> {
    let mut doc = document()?;
    let root = doc.root();
    let parent = doc.create_element("div")?;
    doc.append_child(root, parent)?;
    let alpha = doc.create_element("first")?;
    let beta = doc.create_element("second")?;
    let gamma = doc.create_element("third")?;
    doc.append_child(parent, alpha)?;
    doc.append_child(parent, beta)?;

    // A detached node may replace an existing child (WHATWG DOM §4.2.3 replace).
    assert_eq!(doc.replace_child(parent, gamma, alpha)?, alpha);
    assert_eq!(doc.parent(alpha)?, None);
    assert_eq!(doc.first_child(parent)?, Some(gamma));
    assert_eq!(doc.next_sibling(gamma)?, Some(beta));

    // Replacing a child with its next sibling moves that sibling into place.
    assert_eq!(doc.replace_child(parent, beta, gamma)?, gamma);
    assert_eq!(doc.first_child(parent)?, Some(beta));
    assert_eq!(doc.last_child(parent)?, Some(beta));

    // Replacing a node with itself keeps it where it is.
    assert_eq!(doc.replace_child(parent, beta, beta)?, beta);
    assert_eq!(doc.first_child(parent)?, Some(beta));

    // The old child must belong to the parent.
    assert!(matches!(
        doc.replace_child(parent, alpha, alpha),
        Err(DomError::NotFound)
    ));

    // A document fragment contributes all of its children.
    let fragment = doc.create_document_fragment()?;
    let xi = doc.create_element("fourth")?;
    let eta = doc.create_element("fifth")?;
    doc.append_child(fragment, xi)?;
    doc.append_child(fragment, eta)?;
    assert_eq!(doc.replace_child(parent, fragment, beta)?, beta);
    assert_eq!(doc.first_child(parent)?, Some(xi));
    assert_eq!(doc.next_sibling(xi)?, Some(eta));
    assert_eq!(doc.last_child(parent)?, Some(eta));
    assert_eq!(doc.first_child(fragment)?, None);

    // `contains` is the inclusive-descendant relation, not shadow-including.
    assert!(doc.contains(parent, parent)?);
    assert!(doc.contains(parent, xi)?);
    assert!(doc.contains(root, eta)?);
    assert!(!doc.contains(xi, parent)?);
    assert!(!doc.contains(xi, eta)?);
    assert!(doc.contains(alpha, alpha)?);
    assert!(!doc.contains(root, alpha)?);
    Ok(())
}

#[test]
fn tree_mutation_moves_fragments_and_records_child_lists() -> Result<(), DomError> {
    let mut doc = document()?;
    let root = doc.root();
    let parent = doc.create_element("DIV")?;
    doc.append_child(root, parent)?;
    assert_eq!(doc.first_child(root)?, Some(parent));
    let text = doc.create_text("nope")?;
    assert!(matches!(
        doc.append_child(root, text),
        Err(DomError::HierarchyRequest)
    ));
    let again = doc.create_element("div")?;
    assert!(matches!(
        doc.append_child(root, again),
        Err(DomError::HierarchyRequest)
    ));

    let observer = doc.create_observer()?;
    doc.observe(observer, parent, child_list())?;
    let fragment = doc.create_document_fragment()?;
    let first = doc.create_element("span")?;
    let second = doc.create_element("em")?;
    doc.append_child(fragment, first)?;
    doc.append_child(fragment, second)?;
    doc.append_child(parent, fragment)?;
    assert_eq!(doc.first_child(fragment)?, None);
    assert_eq!(doc.first_child(parent)?, Some(first));
    assert_eq!(doc.next_sibling(first)?, Some(second));
    assert_eq!(doc.last_child(parent)?, Some(second));

    let third = doc.create_element("i")?;
    doc.insert_before(parent, third, second)?;
    assert_eq!(doc.next_sibling(first)?, Some(third));
    assert_eq!(doc.next_sibling(third)?, Some(second));
    doc.remove_child(parent, third)?;
    assert_eq!(doc.next_sibling(first)?, Some(second));
    assert!(matches!(
        doc.append_child(first, parent),
        Err(DomError::HierarchyRequest)
    ));

    let records = doc.take_records(observer)?;
    let appended = records
        .iter()
        .find(|record| record.added.len() == 2)
        .ok_or(DomError::NotFound)?;
    assert_eq!(appended.kind, MutationKind::ChildList);
    assert_eq!(appended.target, parent);
    assert_eq!(appended.added, vec![first, second]);
    assert_eq!(appended.removed, []);
    let removed = records
        .iter()
        .find(|record| record.removed == vec![third])
        .ok_or(DomError::NotFound)?;
    assert_eq!(removed.previous_sibling, Some(first));
    assert_eq!(removed.next_sibling, Some(second));
    Ok(())
}

#[test]
fn attribute_records_keep_old_values_and_honor_filters() -> Result<(), DomError> {
    let mut doc = document()?;
    let element = doc.create_element("div")?;
    doc.append_child(doc.root(), element)?;
    let observer = doc.create_observer()?;
    doc.observe(
        observer,
        element,
        ObserveOptions {
            subtree: false,
            child_list: false,
            attributes: true,
            attribute_old_value: true,
            attribute_filter: Some(vec!["id".to_owned()]),
            character_data: false,
            character_data_old_value: false,
        },
    )?;
    doc.set_attribute(element, "ID", "a")?;
    assert_eq!(doc.attribute(element, "id")?, Some("a"));
    doc.set_attribute(element, "class", "hidden")?;
    doc.set_attribute(element, "id", "b")?;
    doc.remove_attribute(element, "id")?;
    let records = doc.take_records(observer)?;
    assert_eq!(records.len(), 3);
    assert_eq!(records[0].attribute_name.as_deref(), Some("id"));
    assert_eq!(records[0].old_value, None);
    assert_eq!(records[1].old_value.as_deref(), Some("a"));
    assert_eq!(records[2].old_value.as_deref(), Some("b"));
    assert_eq!(doc.attribute(element, "id")?, None);
    assert_eq!(doc.attribute(element, "class")?, Some("hidden"));
    assert_eq!(doc.attribute_names(element)?, ["class"]);
    Ok(())
}

#[test]
fn capture_and_bubble_visit_ancestors_in_order() -> Result<(), DomError> {
    let mut doc = document()?;
    let parent = doc.create_element("div")?;
    let child = doc.create_element("span")?;
    doc.append_child(doc.root(), parent)?;
    doc.append_child(parent, child)?;
    doc.add_listener(doc.root(), "go", record(true))?;
    doc.add_listener(parent, "go", record(true))?;
    doc.add_listener(child, "go", record(true))?;
    doc.add_listener(child, "go", record(false))?;
    doc.add_listener(parent, "go", record(false))?;
    doc.add_listener(doc.root(), "go", record(false))?;
    let outcome = doc.dispatch(
        child,
        "go",
        EventInit {
            bubbles: true,
            cancelable: true,
            composed: false,
        },
    )?;
    let order: Vec<_> = outcome
        .trace
        .iter()
        .map(|step| (step.current_target, step.target, step.phase))
        .collect();
    assert_eq!(
        order,
        vec![
            (doc.root(), child, EventPhase::Capture),
            (parent, child, EventPhase::Capture),
            (child, child, EventPhase::AtTarget),
            (child, child, EventPhase::AtTarget),
            (parent, child, EventPhase::Bubble),
            (doc.root(), child, EventPhase::Bubble),
        ]
    );
    doc.add_listener(
        parent,
        "stop",
        ListenerOptions {
            capture: true,
            once: false,
            passive: false,
            effect: ListenerEffect::StopPropagation,
        },
    )?;
    doc.add_listener(child, "stop", record(false))?;
    let stopped = doc.dispatch(
        child,
        "stop",
        EventInit {
            bubbles: true,
            cancelable: false,
            composed: false,
        },
    )?;
    assert_eq!(stopped.trace, []);
    Ok(())
}

#[test]
fn shadow_retargets_composed_events_and_hides_closed_roots() -> Result<(), DomError> {
    let mut doc = document()?;
    let host = doc.create_element("div")?;
    doc.append_child(doc.root(), host)?;
    let shadow = doc.attach_shadow(host, open_shadow())?;
    assert_eq!(doc.shadow_root(host)?, Some(shadow));
    assert_eq!(doc.shadow_options(shadow)?.mode, ShadowRootMode::Open);
    let inner = doc.create_element("span")?;
    doc.append_child(shadow, inner)?;
    assert_eq!(doc.retarget(inner, doc.root())?, host);
    doc.add_listener(inner, "go", record(false))?;
    doc.add_listener(shadow, "go", record(false))?;
    doc.add_listener(host, "go", record(false))?;
    doc.add_listener(doc.root(), "go", record(false))?;
    let composed = doc.dispatch(
        inner,
        "go",
        EventInit {
            bubbles: true,
            cancelable: false,
            composed: true,
        },
    )?;
    assert_eq!(
        composed
            .trace
            .iter()
            .map(|step| (step.current_target, step.target, step.phase))
            .collect::<Vec<_>>(),
        vec![
            (inner, inner, EventPhase::AtTarget),
            (shadow, inner, EventPhase::Bubble),
            (host, host, EventPhase::AtTarget),
            (doc.root(), host, EventPhase::Bubble),
        ]
    );

    let contained = doc.dispatch(
        inner,
        "go",
        EventInit {
            bubbles: true,
            cancelable: false,
            composed: false,
        },
    )?;
    assert!(
        contained
            .trace
            .iter()
            .all(|step| step.current_target != host && step.current_target != doc.root())
    );
    assert_eq!(contained.trace.len(), 2);

    let closed_host = doc.create_element("section")?;
    doc.append_child(host, closed_host)?;
    let closed = doc.attach_shadow(
        closed_host,
        ShadowOptions {
            mode: ShadowRootMode::Closed,
            delegates_focus: true,
            slot_assignment: SlotAssignmentMode::Manual,
            clonable: true,
            serializable: false,
        },
    )?;
    assert_eq!(doc.shadow_root(closed_host)?, None);
    let stored = doc.shadow_options(closed)?;
    assert_eq!(stored.mode, ShadowRootMode::Closed);
    assert!(stored.delegates_focus);
    assert_eq!(stored.slot_assignment, SlotAssignmentMode::Manual);
    assert!(stored.clonable);
    assert!(!stored.serializable);
    let inside = doc.create_element("span")?;
    doc.append_child(closed, inside)?;
    doc.add_listener(closed_host, "go", record(false))?;
    let retargeted = doc.dispatch(
        inside,
        "go",
        EventInit {
            bubbles: true,
            cancelable: false,
            composed: true,
        },
    )?;
    assert!(
        retargeted
            .trace
            .iter()
            .any(|step| step.current_target == closed_host && step.target == closed_host)
    );
    Ok(())
}

#[test]
fn custom_element_upgrade_runs_callbacks_for_defined_names() -> Result<(), DomError> {
    let mut doc = document()?;
    let defined = CustomElementDefinition {
        name: "x-item".to_owned(),
        observed_attributes: vec!["id".to_owned()],
        disable_shadow: false,
        constructor_throws: false,
    };
    doc.define(defined)?;
    let detached = doc.create_element("x-item")?;
    assert_eq!(
        doc.custom_element_state(detached)?,
        CustomElementState::Undefined
    );
    doc.process_custom_element_reactions()?;
    assert_eq!(
        doc.custom_element_state(detached)?,
        CustomElementState::Custom
    );
    assert_eq!(
        doc.custom_element_reactions(),
        &[Reaction::Upgraded { element: detached }]
    );

    let body = doc.create_element("div")?;
    doc.append_child(doc.root(), body)?;
    doc.set_attribute(detached, "id", "one")?;
    doc.append_child(body, detached)?;
    doc.process_custom_element_reactions()?;
    assert_eq!(
        doc.custom_element_reactions(),
        &[
            Reaction::Upgraded { element: detached },
            Reaction::AttributeChanged {
                element: detached,
                name: "id".to_owned(),
                old_value: None,
                new_value: Some("one".to_owned()),
            },
            Reaction::Connected { element: detached },
        ]
    );

    let waiting = doc.create_element("x-ready")?;
    doc.append_child(body, waiting)?;
    doc.define(CustomElementDefinition {
        name: "x-ready".to_owned(),
        observed_attributes: Vec::new(),
        disable_shadow: true,
        constructor_throws: false,
    })?;
    doc.process_custom_element_reactions()?;
    assert_eq!(
        doc.custom_element_state(waiting)?,
        CustomElementState::Custom
    );
    assert!(doc.custom_element_reactions().iter().any(
        |reaction| matches!(reaction, Reaction::Connected { element } if *element == waiting)
    ));
    assert!(matches!(
        doc.attach_shadow(waiting, open_shadow()),
        Err(DomError::NotSupported)
    ));

    doc.define(CustomElementDefinition {
        name: "x-bad".to_owned(),
        observed_attributes: Vec::new(),
        disable_shadow: false,
        constructor_throws: true,
    })?;
    let failed = doc.create_element("x-bad")?;
    doc.append_child(body, failed)?;
    doc.process_custom_element_reactions()?;
    assert_eq!(
        doc.custom_element_state(failed)?,
        CustomElementState::Failed
    );
    assert!(
        !doc.custom_element_reactions().iter().any(
            |reaction| matches!(reaction, Reaction::Connected { element } if *element == failed)
        )
    );
    doc.remove_child(body, detached)?;
    doc.process_custom_element_reactions()?;
    assert!(doc.custom_element_reactions().iter().any(
        |reaction| matches!(reaction, Reaction::Disconnected { element } if *element == detached)
    ));
    Ok(())
}

#[test]
fn one_node_keeps_one_js_wrapper_across_minor_gc() -> Result<(), DomError> {
    let mut doc = document()?;
    let first = doc.create_element("div")?;
    let second = doc.create_element("span")?;
    let before = doc.js_object_count();
    let left = doc.js_object(first)?;
    let right = doc.js_object(first)?;
    assert_eq!(left.compressed(), right.compressed());
    assert!(left.compressed().is_some());
    assert_eq!(doc.js_object_count(), before);
    assert_ne!(
        doc.js_object(first)?.compressed(),
        doc.js_object(second)?.compressed()
    );
    doc.collect_minor()?;
    assert_eq!(doc.js_object_count(), before);
    let after_left = doc.js_object(first)?;
    let after_right = doc.js_object(first)?;
    assert_eq!(after_left.compressed(), after_right.compressed());
    assert!(after_left.compressed().is_some());
    assert!(matches!(
        doc.parent(NodeSlot::new(0, 0)),
        Err(DomError::InvalidNode)
    ));
    let offset = crate::core_member_offset("Node", "parentNode")?;
    assert_eq!(offset, Some(0));
    Ok(())
}

#[test]
fn storage_event_keeps_exact_utf16_and_legacy_reinitialization() {
    let lone_key = vec![0xD800_u16];
    let old_value = vec![0xDC00_u16];
    let init = StorageEventInit {
        key: Some(lone_key.clone()),
        old_value: Some(old_value.clone()),
        new_value: Some(Vec::new()),
        url: "https://example.com/source".to_owned(),
        storage_area: Some(7_u32),
        ..StorageEventInit::default()
    };
    let mut event = StorageEvent::new("storage", init);
    assert_eq!(event.type_name, "storage");
    assert_eq!(event.key, Some(lone_key));
    assert_eq!(event.old_value, Some(old_value));
    assert_eq!(event.storage_area, Some(7));
    assert!(!event.event.bubbles);
    assert!(!event.event.cancelable);

    event.init_storage_event(
        "storage",
        StorageEventInit {
            key: None,
            old_value: None,
            new_value: None,
            url: "https://example.com/clear".to_owned(),
            storage_area: None,
            ..StorageEventInit::default()
        },
    );
    assert_eq!(event.key, None);
    assert_eq!(event.url, "https://example.com/clear");
    assert_eq!(event.storage_area, None);
}

fn prevent_default() -> ListenerOptions {
    ListenerOptions {
        capture: false,
        once: false,
        passive: false,
        effect: ListenerEffect::PreventDefault,
    }
}

fn toggle_names(doc: &Document) -> Vec<&'static str> {
    doc.popover_toggles()
        .iter()
        .map(|event| event.name)
        .collect()
}

#[test]
fn popover_show_hide_stack_and_toggle_events() -> Result<(), DomError> {
    let mut doc = document()?;
    let html = doc.create_element("html")?;
    doc.append_child(doc.root(), html)?;
    let bare = doc.create_element("div")?;
    doc.append_child(html, bare)?;
    assert!(matches!(
        doc.show_popover(bare),
        Err(DomError::NotSupported)
    ));
    assert!(matches!(
        doc.toggle_popover(bare, None),
        Err(DomError::NotSupported)
    ));

    let disconnected = doc.create_element("div")?;
    doc.set_attribute(disconnected, "popover", "auto")?;
    assert_eq!(doc.popover_kind(disconnected)?, Some(PopoverKind::Auto));
    assert!(matches!(
        doc.show_popover(disconnected),
        Err(DomError::InvalidState)
    ));

    let pop = doc.create_element("div")?;
    doc.append_child(html, pop)?;
    doc.set_popover(pop, Some(""))?;
    assert_eq!(doc.popover_kind(pop)?, Some(PopoverKind::Auto));
    doc.set_popover(pop, Some("nope"))?;
    assert_eq!(doc.popover_kind(pop)?, Some(PopoverKind::Manual));
    doc.set_popover(pop, Some("hint"))?;
    assert_eq!(doc.popover_kind(pop)?, Some(PopoverKind::Hint));
    doc.set_popover(pop, None)?;
    assert_eq!(doc.popover_kind(pop)?, None);
    doc.set_attribute(pop, "popover", "auto")?;

    doc.add_listener(pop, "beforetoggle", prevent_default())?;
    assert!(!doc.toggle_popover(pop, Some(true))?);
    assert!(!doc.popover_open(pop)?);
    assert!(doc.popover_toggles().iter().any(|event| {
        event
            == &PopoverToggle {
                element: pop,
                name: "beforetoggle",
                old_state: "closed",
                new_state: "open",
                cancelable: true,
                bubbles: false,
            }
    }));
    doc.flush_popover_toggles()?;
    assert_eq!(toggle_names(&doc), vec!["beforetoggle"]);

    // The canceling listener was not `once`, so replace the element.
    let pop = doc.create_element("div")?;
    doc.append_child(html, pop)?;
    doc.set_attribute(pop, "popover", "auto")?;
    assert!(doc.toggle_popover(pop, None)?);
    assert!(doc.popover_open(pop)?);
    let opening = doc.popover_toggles()[doc.popover_toggles().len() - 1];
    assert_eq!(opening.name, "beforetoggle");
    assert_eq!(opening.new_state, "open");
    assert!(opening.cancelable);
    doc.flush_popover_toggles()?;
    let opened = doc.popover_toggles()[doc.popover_toggles().len() - 1];
    assert_eq!(
        opened,
        PopoverToggle {
            element: pop,
            name: "toggle",
            old_state: "closed",
            new_state: "open",
            cancelable: false,
            bubbles: false,
        }
    );
    assert!(matches!(doc.show_popover(pop), Err(DomError::InvalidState)));
    assert!(doc.toggle_popover(pop, Some(true))?);
    assert!(!doc.toggle_popover(pop, Some(false))?);
    assert!(!doc.popover_open(pop)?);
    assert!(matches!(doc.hide_popover(pop), Err(DomError::InvalidState)));
    Ok(())
}

#[test]
fn popover_stacks_keep_ancestors_and_manual_popovers() -> Result<(), DomError> {
    let mut doc = document()?;
    let html = doc.create_element("html")?;
    doc.append_child(doc.root(), html)?;
    let parent = doc.create_element("div")?;
    let child = doc.create_element("div")?;
    doc.set_attribute(parent, "popover", "auto")?;
    doc.set_attribute(child, "popover", "auto")?;
    doc.append_child(html, parent)?;
    doc.append_child(parent, child)?;
    doc.show_popover(parent)?;
    doc.show_popover(child)?;
    assert!(doc.popover_open(parent)?);
    assert!(doc.popover_open(child)?);
    doc.hide_popover(parent)?;
    assert!(!doc.popover_open(parent)?);
    assert!(!doc.popover_open(child)?);

    let first = doc.create_element("div")?;
    let second = doc.create_element("div")?;
    let manual = doc.create_element("div")?;
    doc.append_child(html, first)?;
    doc.append_child(html, second)?;
    doc.append_child(html, manual)?;
    doc.set_attribute(first, "popover", "auto")?;
    doc.set_attribute(second, "popover", "auto")?;
    doc.set_attribute(manual, "popover", "manual")?;
    doc.show_popover(manual)?;
    doc.show_popover(first)?;
    doc.show_popover(second)?;
    assert!(doc.popover_open(manual)?);
    assert!(!doc.popover_open(first)?);
    assert!(doc.popover_open(second)?);

    let host = doc.create_element("div")?;
    let button = doc.create_element("button")?;
    let invoked = doc.create_element("div")?;
    doc.set_attribute(host, "popover", "auto")?;
    doc.set_attribute(invoked, "popover", "auto")?;
    doc.set_attribute(invoked, "id", "target")?;
    doc.set_attribute(button, "popovertarget", "target")?;
    doc.append_child(html, host)?;
    doc.append_child(host, button)?;
    doc.append_child(html, invoked)?;
    doc.show_popover(host)?;
    doc.show_popover(invoked)?;
    assert!(doc.popover_open(host)?);
    assert!(doc.popover_open(invoked)?);
    Ok(())
}

#[test]
fn popover_toggle_coalesces_and_removal_hides() -> Result<(), DomError> {
    let mut doc = document()?;
    let html = doc.create_element("html")?;
    doc.append_child(doc.root(), html)?;
    let coalesced = doc.create_element("div")?;
    doc.append_child(html, coalesced)?;
    doc.set_attribute(coalesced, "popover", "manual")?;
    doc.flush_popover_toggles()?;
    let before = doc.popover_toggles().len();
    doc.show_popover(coalesced)?;
    doc.hide_popover(coalesced)?;
    doc.flush_popover_toggles()?;
    let added: Vec<_> = doc.popover_toggles()[before..]
        .iter()
        .map(|event| event.name)
        .collect();
    assert_eq!(added, vec!["beforetoggle", "beforetoggle"]);

    doc.show_popover(coalesced)?;
    doc.remove_child(html, coalesced)?;
    assert!(!doc.popover_open(coalesced)?);
    Ok(())
}

fn connected_dialog(doc: &mut Document) -> Result<(NodeSlot, NodeSlot), DomError> {
    let html = doc.create_element("html")?;
    doc.append_child(doc.root(), html)?;
    let dialog = doc.create_element("dialog")?;
    doc.append_child(html, dialog)?;
    Ok((html, dialog))
}

fn dialog_names(doc: &Document) -> Vec<&'static str> {
    doc.dialog_events().iter().map(|event| event.name).collect()
}

#[test]
fn dialog_show_close_focus_and_return_value() -> Result<(), DomError> {
    let mut doc = document()?;
    let (html, dialog) = connected_dialog(&mut doc)?;
    let outside = doc.create_element("button")?;
    doc.append_child(html, outside)?;
    doc.focus_element(outside)?;
    assert!(dialog_command_valid("Show-Modal"));
    assert!(!dialog_command_valid("hide"));

    doc.show_dialog(dialog)?;
    assert!(doc.dialog_open(dialog)?);
    assert!(!doc.dialog_is_modal(dialog)?);
    assert_eq!(doc.dialog_closed_by(dialog)?, ClosedBy::None);
    assert_eq!(doc.focused_element(), Some(dialog));
    assert_eq!(doc.open_dialogs(), &[dialog]);
    doc.show_dialog(dialog)?;
    doc.flush_dialog_tasks()?;
    assert_eq!(dialog_names(&doc), vec!["beforetoggle", "toggle"]);
    assert_eq!(doc.dialog_events()[1].old_state, Some("closed"));
    assert_eq!(doc.dialog_events()[1].new_state, Some("open"));

    doc.set_dialog_return_value(dialog, "kept")?;
    doc.close_dialog(dialog, None)?;
    assert!(!doc.dialog_open(dialog)?);
    assert_eq!(doc.dialog_return_value(dialog)?, "kept");
    assert_eq!(doc.focused_element(), Some(outside));
    doc.flush_dialog_tasks()?;
    assert!(
        doc.dialog_events()
            .iter()
            .any(|event| event.name == "close")
    );
    assert_eq!(doc.open_dialogs(), []);
    doc.close_dialog(dialog, Some("ignored"))?;
    assert_eq!(doc.dialog_return_value(dialog)?, "kept");
    Ok(())
}

#[test]
fn dialog_modal_blocks_restores_focus_and_hides_popovers() -> Result<(), DomError> {
    let mut doc = document()?;
    let (html, dialog) = connected_dialog(&mut doc)?;
    let pop = doc.create_element("div")?;
    doc.append_child(html, pop)?;
    doc.set_attribute(pop, "popover", "auto")?;
    doc.show_popover(pop)?;
    let field = doc.create_element("input")?;
    doc.append_child(dialog, field)?;
    doc.set_attribute(field, "autofocus", "")?;
    let anchor = doc.create_element("button")?;
    doc.append_child(html, anchor)?;
    doc.focus_element(anchor)?;

    doc.show_modal_dialog(dialog)?;
    assert!(doc.dialog_is_modal(dialog)?);
    assert_eq!(doc.dialog_closed_by(dialog)?, ClosedBy::CloseRequest);
    assert_eq!(doc.blocked_by_modal(), Some(dialog));
    assert_eq!(doc.top_layer(), &[dialog]);
    assert_eq!(doc.focused_element(), Some(field));
    assert!(!doc.popover_open(pop)?);
    doc.show_modal_dialog(dialog)?;
    assert_eq!(
        doc.dialog_events()
            .iter()
            .filter(|event| event.name == "beforetoggle")
            .count(),
        1
    );

    let loose = doc.create_element("dialog")?;
    assert_eq!(doc.show_modal_dialog(loose), Err(DomError::InvalidState));
    doc.append_child(html, loose)?;
    doc.set_attribute(loose, "popover", "manual")?;
    doc.show_popover(loose)?;
    assert_eq!(doc.show_modal_dialog(loose), Err(DomError::InvalidState));
    doc.hide_popover(loose)?;
    assert_eq!(doc.show_dialog(dialog), Err(DomError::InvalidState));

    doc.close_dialog(dialog, Some("ok"))?;
    assert_eq!(doc.dialog_return_value(dialog)?, "ok");
    assert!(!doc.dialog_is_modal(dialog)?);
    assert_eq!(doc.blocked_by_modal(), None);
    assert_eq!(doc.top_layer(), &[dialog]);
    let update = doc.update_rendering()?;
    assert_eq!(update.top_layer_removed, vec![dialog]);
    assert_eq!(doc.top_layer(), []);
    assert_eq!(doc.focused_element(), Some(anchor));
    Ok(())
}

#[test]
fn dialog_request_close_honors_cancel_and_closed_by() -> Result<(), DomError> {
    let mut doc = document()?;
    let (html, first) = connected_dialog(&mut doc)?;
    doc.show_modal_dialog(first)?;
    doc.add_listener(first, "cancel", prevent_default())?;
    doc.request_close_dialog(first, Some("no"))?;
    assert!(doc.dialog_open(first)?);
    assert_eq!(doc.dialog_return_value(first)?, "");
    let cancel = doc
        .dialog_events()
        .iter()
        .find(|event| event.name == "cancel")
        .map(|event| (event.cancelable, event.default_prevented));
    assert_eq!(cancel, Some((true, true)));

    let second = doc.create_element("dialog")?;
    doc.append_child(html, second)?;
    doc.show_modal_dialog(second)?;
    doc.add_listener(second, "cancel", prevent_default())?;
    doc.request_close_dialog(second, Some("forced"))?;
    assert!(!doc.dialog_open(second)?);
    assert_eq!(doc.dialog_return_value(second)?, "forced");
    let forced = doc
        .dialog_events()
        .iter()
        .rev()
        .find(|event| event.element == second && event.name == "cancel")
        .map(|event| (event.cancelable, event.default_prevented));
    assert_eq!(forced, Some((false, false)));
    assert_eq!(doc.blocked_by_modal(), Some(first));
    assert_eq!(doc.top_layer(), &[first, second]);
    let update = doc.update_rendering()?;
    assert_eq!(update.top_layer_removed, vec![second]);
    assert_eq!(doc.top_layer(), &[first]);

    doc.set_close_watcher_activation(true);
    let third = doc.create_element("dialog")?;
    doc.append_child(html, third)?;
    doc.show_modal_dialog(third)?;
    doc.add_listener(third, "cancel", prevent_default())?;
    doc.send_close_request()?;
    assert!(doc.dialog_open(third)?);

    doc.set_attribute(third, "closedby", "none")?;
    doc.send_close_request()?;
    assert!(doc.dialog_open(third)?);
    doc.request_close_dialog(third, None)?;
    assert!(doc.dialog_open(third)?);

    let fourth = doc.create_element("dialog")?;
    doc.append_child(html, fourth)?;
    doc.set_attribute(fourth, "closedby", "none")?;
    doc.show_modal_dialog(fourth)?;
    doc.request_close_dialog(fourth, Some("script"))?;
    assert!(!doc.dialog_open(fourth)?);
    assert_eq!(doc.dialog_return_value(fourth)?, "script");
    Ok(())
}

#[test]
fn dialog_attribute_open_insertion_and_light_dismiss() -> Result<(), DomError> {
    let mut doc = document()?;
    let html = doc.create_element("html")?;
    doc.append_child(doc.root(), html)?;
    let marked = doc.create_element("dialog")?;
    doc.set_attribute(marked, "open", "")?;
    assert_eq!(doc.open_dialogs(), []);
    doc.append_child(html, marked)?;
    assert_eq!(doc.open_dialogs(), &[marked]);
    assert!(!doc.dialog_is_modal(marked)?);
    assert_eq!(doc.dialog_closed_by(marked)?, ClosedBy::None);
    doc.remove_attribute(marked, "open")?;
    assert_eq!(doc.open_dialogs(), []);
    assert!(
        doc.dialog_events()
            .iter()
            .all(|event| event.name != "close")
    );

    let modal = doc.create_element("dialog")?;
    doc.append_child(html, modal)?;
    doc.set_attribute(modal, "closedby", "any")?;
    doc.show_modal_dialog(modal)?;
    assert_eq!(doc.dialog_closed_by(modal)?, ClosedBy::Any);
    doc.remove_attribute(modal, "open")?;
    assert!(doc.dialog_is_modal(modal)?);
    assert_eq!(doc.blocked_by_modal(), Some(modal));
    assert_eq!(doc.top_layer(), &[modal]);
    doc.remove_child(html, modal)?;
    assert!(!doc.dialog_is_modal(modal)?);
    assert_eq!(doc.blocked_by_modal(), None);
    assert_eq!(doc.top_layer(), []);

    let live = doc.create_element("dialog")?;
    doc.append_child(html, live)?;
    doc.set_attribute(live, "closedby", "ANY")?;
    doc.show_dialog(live)?;
    let child = doc.create_element("span")?;
    doc.append_child(live, child)?;
    doc.light_dismiss_dialog(DialogPointer::Down, child, false)?;
    doc.light_dismiss_dialog(DialogPointer::Up, html, false)?;
    assert!(doc.dialog_open(live)?);
    doc.light_dismiss_dialog(DialogPointer::Down, html, false)?;
    doc.light_dismiss_dialog(DialogPointer::Up, html, false)?;
    assert!(!doc.dialog_open(live)?);

    doc.set_attribute(live, "closedby", "closerequest")?;
    doc.show_dialog(live)?;
    doc.light_dismiss_dialog(DialogPointer::Down, html, false)?;
    doc.light_dismiss_dialog(DialogPointer::Up, html, false)?;
    assert!(doc.dialog_open(live)?);
    doc.send_close_request()?;
    assert!(!doc.dialog_open(live)?);

    doc.set_attribute(live, "closedby", "nope")?;
    doc.show_dialog(live)?;
    assert_eq!(doc.dialog_closed_by(live)?, ClosedBy::None);
    let box_node = doc.create_element("div")?;
    assert_eq!(doc.show_dialog(box_node), Err(DomError::TypeMismatch));
    Ok(())
}

#[test]
fn dialog_commands_and_coalesced_toggle() -> Result<(), DomError> {
    let mut doc = document()?;
    let (html, dialog) = connected_dialog(&mut doc)?;
    let opener = doc.create_element("button")?;
    doc.set_attribute(opener, "value", "yes")?;
    doc.append_child(html, opener)?;
    doc.run_dialog_command(dialog, opener, "show-modal")?;
    assert!(doc.dialog_is_modal(dialog)?);
    assert_eq!(doc.dialog_events()[0].source, Some(opener));
    doc.run_dialog_command(dialog, opener, "request-close")?;
    assert!(!doc.dialog_open(dialog)?);
    assert_eq!(doc.dialog_return_value(dialog)?, "yes");
    doc.run_dialog_command(dialog, opener, "not-a-command")?;
    assert!(!doc.dialog_open(dialog)?);

    doc.show_dialog(dialog)?;
    doc.close_dialog(dialog, Some("round"))?;
    doc.flush_dialog_tasks()?;
    let toggles: Vec<_> = doc
        .dialog_events()
        .iter()
        .filter(|event| event.element == dialog && event.name == "toggle")
        .collect();
    assert_eq!(toggles.len(), 1);
    assert_eq!(toggles[0].old_state, Some("closed"));
    assert_eq!(toggles[0].new_state, Some("closed"));
    assert!(
        doc.dialog_events()
            .iter()
            .any(|event| event.name == "close" && event.element == dialog)
    );

    doc.add_listener(dialog, "beforetoggle", prevent_default())?;
    let before = doc.dialog_events().len();
    doc.show_dialog(dialog)?;
    assert!(!doc.dialog_open(dialog)?);
    doc.flush_dialog_tasks()?;
    assert_eq!(doc.dialog_events().len(), before + 1);
    assert!(doc.dialog_events()[before].default_prevented);
    Ok(())
}

#[test]
fn details_summary_toggles_and_name_group_is_exclusive() -> Result<(), DomError> {
    let mut doc = document()?;
    let html = doc.create_element("html")?;
    doc.append_child(doc.root(), html)?;
    let details = doc.create_element("details")?;
    doc.append_child(html, details)?;
    let summary = doc.create_element("summary")?;
    let extra = doc.create_element("summary")?;
    doc.append_child(details, summary)?;
    doc.append_child(details, extra)?;
    let nested = doc.create_element("div")?;
    doc.append_child(details, nested)?;
    let buried = doc.create_element("summary")?;
    doc.append_child(nested, buried)?;

    doc.activate_summary(summary)?;
    assert!(doc.details_open(details)?);
    doc.activate_summary(extra)?;
    doc.activate_summary(buried)?;
    assert!(doc.details_open(details)?);
    doc.activate_summary(summary)?;
    assert!(!doc.details_open(details)?);
    doc.flush_details_toggles()?;
    let states: Vec<_> = doc
        .details_toggles()
        .iter()
        .map(|event| (event.old_state, event.new_state))
        .collect();
    assert_eq!(states, vec![("closed", "closed")]);
    assert!(
        doc.details_toggles()
            .iter()
            .all(|event| !event.default_prevented)
    );

    let first = doc.create_element("details")?;
    let second = doc.create_element("details")?;
    doc.set_attribute(first, "name", "group")?;
    doc.set_attribute(second, "name", "group")?;
    doc.set_attribute(first, "open", "")?;
    doc.append_child(html, first)?;
    doc.append_child(html, second)?;
    doc.set_attribute(second, "open", "")?;
    assert!(doc.details_open(second)?);
    assert!(!doc.details_open(first)?);

    let outsider = doc.create_element("details")?;
    doc.set_attribute(outsider, "name", "group")?;
    doc.set_attribute(outsider, "open", "")?;
    doc.append_child(html, outsider)?;
    assert!(!doc.details_open(outsider)?);
    assert!(doc.details_open(second)?);

    let named = doc.create_element("details")?;
    doc.set_attribute(named, "name", "")?;
    doc.set_attribute(named, "open", "")?;
    doc.append_child(html, named)?;
    assert!(doc.details_open(named)?);
    assert!(doc.details_open(second)?);

    let other = doc.create_element("div")?;
    assert_eq!(doc.details_open(other), Err(DomError::TypeMismatch));
    assert_eq!(doc.activate_summary(other), Err(DomError::TypeMismatch));
    Ok(())
}

#[test]
fn html_steps_and_rendering_update_follow_the_event_loop() -> Result<(), DomError> {
    let mut doc = document()?;
    let html = doc.create_element("html")?;
    doc.append_child(doc.root(), html)?;

    let script = doc.create_element("script")?;
    doc.set_attribute(script, "nonce", "secret")?;
    doc.set_attribute(script, "accesskey", "save")?;
    assert_eq!(doc.cryptographic_nonce(script)?, "secret");
    assert_eq!(doc.assigned_access_key(script)?, Some('s'));
    doc.append_child(html, script)?;
    assert_eq!(doc.cryptographic_nonce(script)?, "secret");
    assert_eq!(doc.attribute(script, "nonce")?, Some(""));
    doc.set_attribute(script, "nonce", "next")?;
    assert_eq!(doc.cryptographic_nonce(script)?, "next");
    assert_eq!(doc.attribute(script, "nonce")?, Some("next"));
    doc.remove_attribute(script, "nonce")?;
    assert_eq!(doc.cryptographic_nonce(script)?, "");
    doc.set_attribute(script, "accesskey", " x")?;
    assert_eq!(doc.assigned_access_key(script)?, None);

    let style = doc.create_element("style")?;
    doc.set_attribute(style, "blocking", "Render extra")?;
    doc.append_child(html, style)?;
    assert!(doc.rendering_blocked());
    let held = doc.request_animation_frame();
    let blocked = doc.update_rendering()?;
    assert!(blocked.blocked);
    assert_eq!(blocked.animation_frames, Vec::<u32>::new());
    assert_eq!(blocked.top_layer_removed, Vec::<NodeSlot>::new());
    doc.remove_attribute(style, "blocking")?;
    assert!(!doc.rendering_blocked());

    let late = doc.create_element("style")?;
    doc.append_child(html, late)?;
    doc.set_attribute(late, "blocking", "render")?;
    assert!(!doc.rendering_blocked());

    let author = doc.create_element("link")?;
    doc.set_attribute(author, "rel", "author")?;
    doc.set_attribute(author, "blocking", "render")?;
    doc.append_child(html, author)?;
    assert!(!doc.rendering_blocked());
    let sheet = doc.create_element("link")?;
    doc.set_attribute(sheet, "rel", "stylesheet")?;
    doc.set_attribute(sheet, "blocking", "render")?;
    doc.append_child(html, sheet)?;
    assert!(doc.rendering_blocked());
    doc.remove_child(html, sheet)?;
    assert!(!doc.rendering_blocked());

    let skipped = doc.request_animation_frame();
    let kept = doc.request_animation_frame();
    doc.cancel_animation_frame(skipped);
    doc.cancel_animation_frame(0);
    doc.set_scroll_offset(1, 2);
    doc.set_scroll_offset(4, 5);
    let rendered = doc.update_rendering()?;
    assert!(!rendered.blocked);
    assert_eq!(rendered.animation_frames, vec![held, kept]);
    assert!(rendered.scroll_fired);
    assert_eq!(doc.scroll_offset(), (4, 5));
    let quiet = doc.update_rendering()?;
    assert!(!quiet.scroll_fired);
    assert_eq!(quiet.animation_frames, Vec::<u32>::new());

    doc.set_url_fragment(Some("chapter"))?;
    assert_eq!(doc.target_element(), None);
    let section = doc.create_element("section")?;
    doc.set_attribute(section, "id", "chapter")?;
    doc.append_child(html, section)?;
    assert_eq!(doc.target_element(), Some(section));
    let anchor = doc.create_element("a")?;
    doc.set_attribute(anchor, "name", "named")?;
    doc.append_child(html, anchor)?;
    doc.set_url_fragment(Some("named"))?;
    assert_eq!(doc.target_element(), Some(anchor));
    doc.set_attribute(section, "id", "named")?;
    assert_eq!(doc.target_element(), Some(section));
    doc.remove_child(html, section)?;
    assert_eq!(doc.target_element(), Some(anchor));

    let wrap = doc.create_element("div")?;
    let button = doc.create_element("button")?;
    doc.append_child(html, wrap)?;
    doc.append_child(wrap, button)?;
    doc.focus_element(button)?;
    doc.remove_child(html, wrap)?;
    assert_eq!(doc.focused_element(), None);
    let again = doc.create_element("button")?;
    doc.append_child(html, again)?;
    doc.focus_element(again)?;
    doc.set_attribute(again, "disabled", "")?;
    let fixup = doc.update_rendering()?;
    assert!(fixup.focus_fixed_up);
    assert_eq!(doc.focused_element(), None);

    let pop = doc.create_element("div")?;
    doc.append_child(html, pop)?;
    doc.set_attribute(pop, "popover", "auto")?;
    doc.show_popover(pop)?;
    doc.set_attribute(pop, "popover", "")?;
    assert!(doc.popover_open(pop)?);
    doc.set_attribute(pop, "popover", "manual")?;
    assert!(!doc.popover_open(pop)?);
    Ok(())
}

#[test]
fn node_type_name_text_content_and_id_lookup_follow_the_interface() -> Result<(), DomError> {
    let mut doc = document()?;
    let root = doc.root();
    assert_eq!(doc.node_type(root)?, 9);
    assert_eq!(doc.node_name(root)?, "#document");
    assert_eq!(doc.text_content(root)?, "");

    let html = doc.create_element("html")?;
    doc.append_child(root, html)?;
    let body = doc.create_element("body")?;
    doc.append_child(html, body)?;
    let div = doc.create_element("div")?;
    doc.set_attribute(div, "id", "app")?;
    doc.append_child(body, div)?;
    let span = doc.create_element("span")?;
    doc.append_child(div, span)?;
    let text = doc.create_text("hi")?;
    doc.append_child(span, text)?;

    assert_eq!(doc.node_type(span)?, 1);
    assert_eq!(doc.node_type(text)?, 3);
    assert_eq!(doc.node_name(span)?, "SPAN");
    assert_eq!(doc.node_name(text)?, "#text");
    assert_eq!(doc.text_content(div)?, "hi");
    assert_eq!(doc.text_content(text)?, "hi");
    assert_eq!(doc.get_element_by_id("app")?, Some(div));
    assert_eq!(doc.get_element_by_id("missing")?, None);

    doc.set_text_content(text, "bye")?;
    assert_eq!(doc.text_content(div)?, "bye");
    doc.set_text_content(div, "replaced")?;
    assert_eq!(doc.text_content(div)?, "replaced");
    let only = doc.first_child(div)?.ok_or(DomError::InvalidNode)?;
    assert_eq!(doc.node_type(only)?, 3);
    assert_eq!(doc.next_sibling(only)?, None);
    doc.set_text_content(div, "")?;
    assert_eq!(doc.first_child(div)?, None);
    assert_eq!(doc.text_content(div)?, "");
    Ok(())
}

#[test]
fn comment_creation_exposes_type_name_and_utf16_length() -> Result<(), DomError> {
    let mut doc = document()?;
    let comment = doc.create_comment("hello")?;
    assert_eq!(doc.node_type(comment)?, 8);
    assert_eq!(doc.node_name(comment)?, "#comment");
    assert_eq!(doc.character_data(comment)?, "hello");
    assert_eq!(doc.node_length(comment)?, 5);
    assert_eq!(doc.text_content(comment)?, "hello");
    assert_eq!(doc.text(comment), Err(DomError::TypeMismatch));
    assert_eq!(doc.first_child(comment)?, None);
    assert_eq!(doc.parent(comment)?, None);

    let emoji = doc.create_comment("a😀b")?;
    assert_eq!(doc.node_length(emoji)?, 4);
    assert_eq!(doc.text_content(emoji)?, "a😀b");
    assert_eq!(
        doc.create_range(emoji, 2, emoji, 3),
        Err(DomError::IndexSize)
    );
    Ok(())
}

#[test]
fn comment_text_content_replaces_data_and_doctype_text_content_is_inert() -> Result<(), DomError> {
    let mut doc = document()?;
    let comment = doc.create_comment("abcdef")?;
    doc.set_text_content(comment, "xy")?;
    assert_eq!(doc.character_data(comment)?, "xy");
    assert_eq!(doc.node_length(comment)?, 2);
    doc.set_text_content(comment, "")?;
    assert_eq!(doc.character_data(comment)?, "");
    assert_eq!(doc.node_length(comment)?, 0);

    let doctype = doc.create_document_type("html", "", "")?;
    assert_eq!(doc.text_content(doctype)?, "");
    doc.set_text_content(doctype, "ignored")?;
    assert_eq!(doc.text_content(doctype)?, "");
    assert_eq!(doc.node_name(doctype)?, "html");
    Ok(())
}

#[test]
fn document_type_creation_exposes_name_and_identifiers() -> Result<(), DomError> {
    let mut doc = document()?;
    let doctype = doc.create_document_type("html", "-//W3C//DTD HTML 4.01//EN", "strict.dtd")?;
    assert_eq!(doc.node_type(doctype)?, 10);
    assert_eq!(doc.node_name(doctype)?, "html");
    assert_eq!(doc.doctype_name(doctype)?, "html");
    assert_eq!(doc.doctype_public_id(doctype)?, "-//W3C//DTD HTML 4.01//EN");
    assert_eq!(doc.doctype_system_id(doctype)?, "strict.dtd");
    assert_eq!(doc.node_length(doctype)?, 0);
    assert_eq!(doc.text_content(doctype)?, "");
    assert_eq!(doc.first_child(doctype)?, None);
    assert_eq!(doc.text(doctype), Err(DomError::TypeMismatch));
    assert_eq!(doc.doctype_name(doctype), Ok("html"));
    assert_eq!(doc.character_data(doctype), Err(DomError::TypeMismatch));

    let empty = doc.create_document_type("svg", "", "")?;
    assert_eq!(doc.doctype_name(empty)?, "svg");
    assert_eq!(doc.doctype_public_id(empty)?, "");
    assert_eq!(doc.doctype_system_id(empty)?, "");
    assert_eq!(
        doc.doctype_public_id(doctype),
        Ok("-//W3C//DTD HTML 4.01//EN")
    );
    Ok(())
}

#[test]
fn doctype_accessor_reports_the_document_doctype_child() -> Result<(), DomError> {
    let mut doc = document()?;
    assert_eq!(doc.doctype()?, None);
    let doctype = doc.create_document_type("html", "", "")?;
    doc.append_child(doc.root(), doctype)?;
    assert_eq!(doc.doctype()?, Some(doctype));
    let html = doc.create_element("html")?;
    doc.append_child(doc.root(), html)?;
    assert_eq!(doc.doctype()?, Some(doctype));
    assert_eq!(doc.first_child(doc.root())?, Some(doctype));
    doc.remove_child(doc.root(), doctype)?;
    assert_eq!(doc.doctype()?, None);
    Ok(())
}

#[test]
fn doctype_insertion_needs_a_document_and_precedes_the_root() -> Result<(), DomError> {
    let mut doc = document()?;
    let doctype = doc.create_document_type("html", "", "")?;
    let html = doc.create_element("html")?;
    assert_eq!(doc.append_child(doc.root(), doctype)?, doctype);
    assert_eq!(doc.append_child(doc.root(), html)?, html);
    assert_eq!(doc.children(doc.root()), vec![doctype, html]);

    let second = doc.create_document_type("html", "", "")?;
    assert_eq!(
        doc.append_child(doc.root(), second),
        Err(DomError::HierarchyRequest)
    );
    assert_eq!(
        doc.insert_before(doc.root(), second, html),
        Err(DomError::HierarchyRequest)
    );
    assert_eq!(doc.parent(second)?, None);

    let mut after_root = document()?;
    let doctype = after_root.create_document_type("html", "", "")?;
    let html = after_root.create_element("html")?;
    after_root.append_child(after_root.root(), html)?;
    assert_eq!(
        after_root.append_child(after_root.root(), doctype),
        Err(DomError::HierarchyRequest)
    );
    assert_eq!(
        after_root.insert_before(after_root.root(), doctype, html)?,
        doctype
    );
    assert_eq!(after_root.children(after_root.root()), vec![doctype, html]);

    let mut before_doctype = document()?;
    let doctype = before_doctype.create_document_type("html", "", "")?;
    before_doctype.append_child(before_doctype.root(), doctype)?;
    let html = before_doctype.create_element("html")?;
    assert_eq!(
        before_doctype.insert_before(before_doctype.root(), html, doctype),
        Err(DomError::HierarchyRequest)
    );
    Ok(())
}

#[test]
fn doctype_is_rejected_inside_element_fragment_and_shadow_parents() -> Result<(), DomError> {
    let mut doc = document()?;
    let host = doc.create_element("div")?;
    doc.append_child(doc.root(), host)?;
    let doctype = doc.create_document_type("html", "", "")?;
    assert_eq!(
        doc.append_child(host, doctype),
        Err(DomError::HierarchyRequest)
    );

    let fragment = doc.create_document_fragment()?;
    assert_eq!(
        doc.append_child(fragment, doctype),
        Err(DomError::HierarchyRequest)
    );

    let shadow = doc.attach_shadow(host, open_shadow())?;
    assert_eq!(
        doc.append_child(shadow, doctype),
        Err(DomError::HierarchyRequest)
    );
    assert_eq!(doc.parent(doctype)?, None);
    Ok(())
}

#[test]
fn comments_are_allowed_anywhere_under_the_document() -> Result<(), DomError> {
    let mut doc = document()?;
    let root = doc.root();
    let doctype = doc.create_document_type("html", "", "")?;
    doc.append_child(root, doctype)?;
    let before = doc.create_comment("before")?;
    doc.insert_before(root, before, doctype)?;
    let html = doc.create_element("html")?;
    doc.append_child(root, html)?;
    let between = doc.create_comment("between")?;
    doc.insert_before(root, between, html)?;
    let after = doc.create_comment("after")?;
    doc.append_child(root, after)?;

    assert_eq!(
        doc.children(root),
        vec![before, doctype, between, html, after]
    );
    assert_eq!(doc.doctype()?, Some(doctype));
    assert_eq!(doc.text_content(root)?, "");
    assert_eq!(doc.first_child(root)?, Some(before));
    assert_eq!(doc.last_child(root)?, Some(after));

    let other = doc.create_comment("moved")?;
    doc.append_child(root, other)?;
    assert_eq!(doc.next_sibling(after)?, Some(other));
    Ok(())
}

#[test]
fn comment_and_doctype_clone_shallow_and_deep() -> Result<(), DomError> {
    let mut doc = document()?;
    let comment = doc.create_comment("note")?;
    let shallow = doc.clone_node(comment, false)?;
    let deep = doc.clone_node(comment, true)?;
    assert_ne!(shallow, comment);
    assert_ne!(deep, shallow);
    assert_eq!(doc.node_type(shallow)?, 8);
    assert_eq!(doc.character_data(shallow)?, "note");
    assert_eq!(doc.character_data(deep)?, "note");
    assert_eq!(doc.first_child(shallow)?, None);
    assert_eq!(doc.first_child(deep)?, None);

    doc.set_text_content(comment, "changed")?;
    assert_eq!(doc.character_data(shallow)?, "note");
    assert_eq!(doc.character_data(comment)?, "changed");

    let doctype = doc.create_document_type("html", "pub", "sys")?;
    let type_clone = doc.clone_node(doctype, true)?;
    assert_ne!(type_clone, doctype);
    assert_eq!(doc.node_type(type_clone)?, 10);
    assert_eq!(doc.doctype_name(type_clone)?, "html");
    assert_eq!(doc.doctype_public_id(type_clone)?, "pub");
    assert_eq!(doc.doctype_system_id(type_clone)?, "sys");
    assert_eq!(doc.parent(type_clone)?, None);
    Ok(())
}

#[test]
fn element_text_content_skips_comments_but_child_offsets_count_them() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = doc.create_element("div")?;
    doc.append_child(doc.root(), div)?;
    let first = doc.create_text("ab")?;
    let comment = doc.create_comment("hidden")?;
    let last = doc.create_text("cd")?;
    doc.append_child(div, first)?;
    doc.append_child(div, comment)?;
    doc.append_child(div, last)?;

    assert_eq!(doc.node_length(div)?, 3);
    assert_eq!(doc.text_content(div)?, "abcd");
    let id = doc.create_range(div, 1, div, 3)?;
    assert_eq!(doc.range_to_string(id)?, "cd");
    let whole = doc.create_range(div, 0, div, 3)?;
    assert_eq!(doc.range_to_string(whole)?, "abcd");
    Ok(())
}

fn must_node(node: Option<NodeSlot>) -> Result<NodeSlot, DomError> {
    node.ok_or(DomError::InvalidNode)
}

fn attached_div(doc: &mut Document) -> Result<NodeSlot, DomError> {
    let div = doc.create_element("div")?;
    doc.append_child(doc.root(), div)?;
    Ok(div)
}

#[test]
fn set_inner_html_parses_elements_text_entities_and_comments() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "<b>a</b> &amp; <i>c</i><!--x-->")?;

    let children = doc.children(div);
    assert_eq!(children.len(), 4);
    let bold = children[0];
    assert_eq!(doc.node_name(bold)?, "B");
    assert_eq!(doc.text(must_node(doc.first_child(bold)?)?)?, "a");
    assert_eq!(doc.text(children[1])?, " & ");
    assert_eq!(doc.node_name(children[2])?, "I");
    assert_eq!(doc.node_type(children[3])?, 8);
    assert_eq!(doc.character_data(children[3])?, "x");
    assert_eq!(doc.inner_html(div)?, "<b>a</b> &amp; <i>c</i><!--x-->");
    Ok(())
}

#[test]
fn set_document_html_replaces_children_with_a_real_document_parse() -> Result<(), DomError> {
    let mut doc = document()?;
    doc.set_document_html(
        "<!DOCTYPE html><html lang=en><head><title>t</title><!--h--></head>\
         <body class=page data-mode=x><div id=parentEl class=item>hi</div></body></html>",
    )?;

    let children = doc.children(doc.root());
    assert_eq!(children.len(), 2, "doctype plus the html element");
    assert_eq!(doc.node_type(children[0])?, 10);
    assert_eq!(doc.doctype_name(children[0])?, "html");
    let html = children[1];
    assert_eq!(doc.node_name(html)?, "HTML");
    assert_eq!(doc.attribute(html, "lang")?, Some("en"));

    let body = must_node(
        doc.children(html)
            .into_iter()
            .find(|node| doc.node_name(*node).is_ok_and(|name| name == "BODY")),
    )?;
    assert_eq!(doc.attribute(body, "class")?, Some("page"));
    assert_eq!(doc.attribute(body, "data-mode")?, Some("x"));
    let parent = must_node(doc.get_element_by_id("parentEl")?)?;
    assert_eq!(doc.node_name(parent)?, "DIV");
    Ok(())
}

#[test]
fn set_document_html_replaces_the_previous_tree() -> Result<(), DomError> {
    let mut doc = document()?;
    doc.set_document_html("<p id=first>one</p>")?;
    doc.set_document_html("<p id=second>two</p>")?;
    assert!(doc.get_element_by_id("first")?.is_none());
    let second = must_node(doc.get_element_by_id("second")?)?;
    assert_eq!(doc.text_content(second)?, "two");
    Ok(())
}

#[test]
fn set_inner_html_table_context_foster_parents() -> Result<(), DomError> {
    let mut doc = document()?;
    let table = doc.create_element("table")?;
    doc.append_child(doc.root(), table)?;
    doc.set_inner_html(table, "abc<tr><td>1</td></tr>")?;

    let children = doc.children(table);
    assert_eq!(children.len(), 2);
    assert_eq!(doc.text(children[0])?, "abc");
    assert_eq!(doc.node_name(children[1])?, "TBODY");
    assert_eq!(
        doc.inner_html(table)?,
        "abc<tbody><tr><td>1</td></tr></tbody>"
    );
    Ok(())
}

#[test]
fn set_inner_html_table_body_context_keeps_rows() -> Result<(), DomError> {
    let mut doc = document()?;
    let table = doc.create_element("table")?;
    doc.append_child(doc.root(), table)?;
    doc.set_inner_html(table, "<tbody id=body></tbody>")?;
    let body = must_node(doc.first_child(table)?)?;
    assert_eq!(doc.attribute(body, "id")?, Some("body"));

    doc.set_inner_html(body, "<tr><td>y</td></tr>")?;
    assert_eq!(doc.inner_html(body)?, "<tr><td>y</td></tr>");
    assert_eq!(
        doc.inner_html(table)?,
        "<tbody id=\"body\"><tr><td>y</td></tr></tbody>"
    );
    Ok(())
}

#[test]
fn set_inner_html_select_context_keeps_options() -> Result<(), DomError> {
    let mut doc = document()?;
    let select = doc.create_element("select")?;
    doc.append_child(doc.root(), select)?;
    doc.set_inner_html(
        select,
        "<option>a</option><optgroup><option>b</option></optgroup>",
    )?;

    assert_eq!(
        doc.inner_html(select)?,
        "<option>a</option><optgroup><option>b</option></optgroup>"
    );
    let option = must_node(doc.first_child(select)?)?;
    let text = must_node(doc.first_child(option)?)?;
    assert_eq!(doc.text(text)?, "a");
    Ok(())
}

#[test]
fn set_inner_html_imports_svg_foreign_content() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(
        div,
        "<svg viewBox=\"0 0 1 1\"><circle cx=\"1\"/><foreignObject><div>x</div></foreignObject><use xlink:href=\"#a\"/></svg>",
    )?;

    let svg = must_node(doc.first_child(div)?)?;
    assert_eq!(doc.node_type(svg)?, 1);
    assert_eq!(doc.node_name(svg)?, "svg");
    assert_eq!(doc.attribute(svg, "viewBox")?, Some("0 0 1 1"));

    let circle = must_node(doc.first_child(svg)?)?;
    assert_eq!(doc.node_name(circle)?, "circle");
    let foreign = must_node(doc.next_sibling(circle)?)?;
    assert_eq!(doc.node_name(foreign)?, "foreignObject");
    let html_div = must_node(doc.first_child(foreign)?)?;
    assert_eq!(doc.node_name(html_div)?, "DIV");
    let use_element = must_node(doc.next_sibling(foreign)?)?;
    assert_eq!(doc.attribute(use_element, "xlink:href")?, Some("#a"));

    assert_eq!(
        doc.inner_html(div)?,
        "<svg viewBox=\"0 0 1 1\"><circle cx=\"1\"></circle><foreignObject><div>x</div></foreignObject><use xlink:href=\"#a\"></use></svg>"
    );
    Ok(())
}

#[test]
fn set_inner_html_imports_mathml_foreign_content() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "<math><mi>x</mi></math>")?;

    let math = must_node(doc.first_child(div)?)?;
    assert_eq!(doc.node_name(math)?, "math");
    let mi = must_node(doc.first_child(math)?)?;
    assert_eq!(doc.node_name(mi)?, "mi");
    assert_eq!(doc.inner_html(div)?, "<math><mi>x</mi></math>");
    Ok(())
}

#[test]
fn set_inner_html_keeps_script_raw_text() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "<script>if (a < b) x&y;</script>")?;

    let script = must_node(doc.first_child(div)?)?;
    let text = must_node(doc.first_child(script)?)?;
    assert_eq!(doc.text(text)?, "if (a < b) x&y;");
    assert_eq!(doc.inner_html(script)?, "if (a < b) x&y;");
    assert_eq!(doc.inner_html(div)?, "<script>if (a < b) x&y;</script>");
    Ok(())
}

#[test]
fn set_inner_html_serializes_void_elements_without_end_tags() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "<br><img src=x><input disabled>")?;

    assert_eq!(
        doc.inner_html(div)?,
        "<br><img src=\"x\"><input disabled=\"\">"
    );
    let img = must_node(doc.next_sibling(must_node(doc.first_child(div)?)?)?)?;
    assert_eq!(doc.node_name(img)?, "IMG");
    assert_eq!(doc.first_child(img)?, None);
    Ok(())
}

#[test]
fn set_inner_html_runs_adoption_agency_for_nested_formatting() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "a<b>b<i>c</b>d</i>e")?;

    assert_eq!(doc.inner_html(div)?, "a<b>b<i>c</i></b><i>d</i>e");
    let children = doc.children(div);
    assert_eq!(children.len(), 4);
    assert_eq!(doc.node_name(children[1])?, "B");
    let inner_i = must_node(doc.last_child(children[1])?)?;
    assert_eq!(doc.node_name(inner_i)?, "I");
    assert_eq!(doc.node_name(children[2])?, "I");
    Ok(())
}

#[test]
fn set_inner_html_replaces_and_clears_children() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "<i>old</i>")?;
    let old = must_node(doc.first_child(div)?)?;

    doc.set_inner_html(div, "<b>new</b>")?;
    assert_eq!(doc.parent(old)?, None);
    assert_eq!(doc.inner_html(div)?, "<b>new</b>");
    assert_eq!(doc.children(div).len(), 1);

    doc.set_inner_html(div, "")?;
    assert_eq!(doc.children(div).len(), 0);
    assert_eq!(doc.inner_html(div)?, "");
    Ok(())
}

#[test]
fn set_inner_html_rejects_non_element_receivers() -> Result<(), DomError> {
    let mut doc = document()?;
    let text = doc.create_text("x")?;
    let comment = doc.create_comment("x")?;
    let fragment = doc.create_document_fragment()?;

    assert!(matches!(
        doc.set_inner_html(text, "a"),
        Err(DomError::TypeMismatch)
    ));
    assert!(matches!(
        doc.set_inner_html(comment, "a"),
        Err(DomError::TypeMismatch)
    ));
    assert!(matches!(
        doc.set_inner_html(fragment, "a"),
        Err(DomError::TypeMismatch)
    ));
    assert!(matches!(
        doc.set_inner_html(doc.root(), "a"),
        Err(DomError::TypeMismatch)
    ));
    assert!(matches!(doc.inner_html(text), Err(DomError::TypeMismatch)));
    assert!(matches!(
        doc.inner_html(doc.root()),
        Err(DomError::TypeMismatch)
    ));
    assert!(matches!(doc.outer_html(text), Err(DomError::TypeMismatch)));
    assert!(matches!(
        doc.outer_html(comment),
        Err(DomError::TypeMismatch)
    ));
    Ok(())
}

#[test]
fn set_inner_html_rejects_stale_receivers() -> Result<(), DomError> {
    let mut doc = document()?;
    let stale = NodeSlot::new(u32::MAX, 0);
    assert!(matches!(
        doc.set_inner_html(stale, "a"),
        Err(DomError::InvalidNode)
    ));
    assert!(matches!(doc.inner_html(stale), Err(DomError::InvalidNode)));
    assert!(matches!(doc.outer_html(stale), Err(DomError::InvalidNode)));
    Ok(())
}

#[test]
fn inner_html_escapes_text_attributes_and_non_ascii() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_text_content(div, "a&b<c>d\"e\u{a0}f é")?;
    assert_eq!(doc.inner_html(div)?, "a&amp;b&lt;c&gt;d\"e&nbsp;f é");

    doc.set_text_content(div, "")?;
    doc.set_attribute(div, "title", "a&b\"c\u{a0}d<e")?;
    doc.set_attribute(div, "z", "1")?;
    assert_eq!(
        doc.outer_html(div)?,
        "<div title=\"a&amp;b&quot;c&nbsp;d<e\" z=\"1\"></div>"
    );
    Ok(())
}

#[test]
fn outer_html_includes_element_and_fragment_children() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "<b>x</b>")?;
    assert_eq!(doc.outer_html(div)?, "<div><b>x</b></div>");

    let fragment = doc.create_document_fragment()?;
    let text = doc.create_text("x&")?;
    let element = doc.create_element("em")?;
    doc.append_child(fragment, text)?;
    doc.append_child(fragment, element)?;
    assert_eq!(doc.outer_html(fragment)?, "x&amp;<em></em>");
    Ok(())
}

#[test]
fn inner_html_round_trips_through_the_soa_dom() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    let source = "<p class=\"a\">one &amp; two</p><ul><li>x</li><li>y</li></ul><!--c-->";
    doc.set_inner_html(div, source)?;
    let first = doc.inner_html(div)?;
    assert_eq!(first, source);

    let other = doc.create_element("div")?;
    doc.set_inner_html(other, &first)?;
    assert_eq!(doc.inner_html(other)?, first);
    Ok(())
}

#[test]
fn template_inner_html_targets_template_contents() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "<template><b>x</b></template>")?;

    let template = must_node(doc.first_child(div)?)?;
    assert_eq!(doc.node_name(template)?, "TEMPLATE");
    assert_eq!(doc.children(template).len(), 0);
    let contents = must_node(doc.template_contents(template)?)?;
    assert_eq!(doc.children(contents).len(), 1);
    assert_eq!(doc.inner_html(template)?, "<b>x</b>");
    assert_eq!(doc.outer_html(template)?, "<template><b>x</b></template>");
    assert_eq!(doc.inner_html(div)?, "<template><b>x</b></template>");

    doc.set_inner_html(template, "<i>y</i>")?;
    assert_eq!(doc.children(template).len(), 0);
    assert_eq!(doc.inner_html(template)?, "<i>y</i>");
    assert_eq!(doc.text_content(template)?, "y");
    assert_eq!(doc.outer_html(template)?, "<template><i>y</i></template>");
    Ok(())
}

#[test]
fn nested_template_contents_survive_import_and_serialization() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(
        div,
        "<template><span>a</span><template><b>n</b></template></template>",
    )?;

    let template = must_node(doc.first_child(div)?)?;
    let contents = must_node(doc.template_contents(template)?)?;
    let inner_template = must_node(doc.last_child(contents)?)?;
    assert_eq!(doc.node_name(inner_template)?, "TEMPLATE");
    let inner_contents = must_node(doc.template_contents(inner_template)?)?;
    assert_eq!(doc.outer_html(inner_contents)?, "<b>n</b>");
    assert_eq!(
        doc.outer_html(template)?,
        "<template><span>a</span><template><b>n</b></template></template>"
    );
    Ok(())
}

#[test]
fn cloned_template_keeps_its_contents() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "<template><b>x</b></template>")?;
    let template = must_node(doc.first_child(div)?)?;
    let clone = doc.clone_node(template, true)?;

    assert_eq!(doc.inner_html(clone)?, "<b>x</b>");
    assert_eq!(doc.outer_html(clone)?, "<template><b>x</b></template>");
    Ok(())
}

#[test]
fn set_inner_html_updates_selection_through_remove_steps() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "<b>hello</b>")?;
    let bold = must_node(doc.first_child(div)?)?;
    let text = must_node(doc.first_child(bold)?)?;
    doc.set_selection(text, 1, text, 4)?;

    doc.set_inner_html(div, "<i>new</i>")?;
    let range = doc.selection().range().ok_or(DomError::NotFound)?;
    assert_eq!(range.start().node, div);
    assert_eq!(range.start().offset, 0);
    assert_eq!(range.end().node, div);
    assert_eq!(range.end().offset, 0);
    assert!(range.is_collapsed());
    Ok(())
}

#[test]
fn set_inner_html_rejects_processing_instruction_input() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "<b>keep</b>")?;
    assert!(matches!(
        doc.set_inner_html(div, "<?php x ?>"),
        Err(DomError::NotSupported)
    ));
    // Import failed before mutation, so the previous children survive.
    assert_eq!(doc.inner_html(div)?, "<b>keep</b>");
    Ok(())
}

#[test]
fn html_names_serialize_lowercase_and_foreign_names_keep_their_case() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(
        div,
        "<DIV CLASS=X><svg><linearGradient ID=g></linearGradient></svg></DIV>",
    )?;

    assert_eq!(
        doc.inner_html(div)?,
        "<div class=\"X\"><svg><linearGradient id=\"g\"></linearGradient></svg></div>"
    );
    let outer = must_node(doc.first_child(div)?)?;
    assert_eq!(doc.node_name(outer)?, "DIV");
    let svg = must_node(doc.first_child(outer)?)?;
    let gradient = must_node(doc.first_child(svg)?)?;
    assert_eq!(doc.node_name(gradient)?, "linearGradient");
    Ok(())
}

#[test]
fn set_inner_html_uses_the_receiver_namespace_as_context() -> Result<(), DomError> {
    let mut doc = document()?;
    let svg = doc.create_element_ns(Namespace::Svg, "g")?;
    doc.append_child(doc.root(), svg)?;
    doc.set_inner_html(svg, "<circle r=\"1\" /><text>hi</text>")?;

    let circle = must_node(doc.first_child(svg)?)?;
    assert_eq!(doc.node_name(circle)?, "circle");
    assert_eq!(doc.attribute(circle, "r")?, Some("1"));
    assert_eq!(
        doc.inner_html(svg)?,
        "<circle r=\"1\"></circle><text>hi</text>"
    );
    Ok(())
}

#[test]
fn outer_html_serializes_document_children_and_doctypes() -> Result<(), DomError> {
    let mut doc = document()?;
    let doctype = doc.create_document_type("html", "", "")?;
    doc.append_child(doc.root(), doctype)?;
    let html = doc.create_element("html")?;
    doc.append_child(doc.root(), html)?;
    let body = doc.create_element("body")?;
    doc.append_child(html, body)?;
    doc.set_text_content(body, "x")?;

    assert_eq!(
        doc.outer_html(doc.root())?,
        "<!DOCTYPE html><html><body>x</body></html>"
    );
    Ok(())
}

#[test]
fn set_inner_html_coalesces_adjacent_text_as_the_parser_does() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = attached_div(&mut doc)?;
    doc.set_inner_html(div, "a&amp;b&#x20;c")?;

    let children = doc.children(div);
    assert_eq!(children.len(), 1);
    assert_eq!(doc.node_type(children[0])?, 3);
    assert_eq!(doc.text(children[0])?, "a&b c");
    assert_eq!(doc.inner_html(div)?, "a&amp;b c");
    Ok(())
}

#[test]
fn element_local_name_and_namespace_report_stored_data() -> Result<(), DomError> {
    let mut doc = document()?;
    let html = doc.create_element("DIV")?;
    assert_eq!(doc.element_local_name(html)?, "div");
    assert_eq!(doc.element_namespace(html)?, Namespace::Html);

    let svg = doc.create_element_ns(Namespace::Svg, "linearGradient")?;
    assert_eq!(doc.element_local_name(svg)?, "linearGradient");
    assert_eq!(doc.element_namespace(svg)?, Namespace::Svg);

    let text = doc.create_text("x")?;
    assert_eq!(
        doc.element_local_name(text),
        Err(DomError::TypeMismatch),
        "text nodes are not elements"
    );
    assert_eq!(doc.element_namespace(text), Err(DomError::TypeMismatch));
    Ok(())
}

#[test]
fn create_element_ns_uri_splits_prefix_local_name_and_namespace() -> Result<(), DomError> {
    let mut doc = document()?;
    let element = doc.create_element_ns_uri(Some("urn:example"), "p:div")?;
    assert_eq!(doc.element_prefix(element)?, Some("p"));
    assert_eq!(doc.element_local_name(element)?, "div");
    assert_eq!(doc.element_qualified_name(element)?, "p:div");
    assert_eq!(doc.element_namespace_uri(element)?, Some("urn:example"));
    assert_eq!(doc.node_name(element)?, "p:div");
    assert_eq!(
        doc.element_namespace(element),
        Err(DomError::NotSupported),
        "an arbitrary URI has no Namespace enum value"
    );

    // Spec: WHATWG DOM §1.4 — only the first colon splits, so the local name
    // may itself contain colons.
    let deep = doc.create_element_ns_uri(Some("urn:example"), "f:o:o")?;
    assert_eq!(doc.element_prefix(deep)?, Some("f"));
    assert_eq!(doc.element_local_name(deep)?, "o:o");
    assert_eq!(doc.node_name(deep)?, "f:o:o");
    Ok(())
}

#[test]
fn create_element_ns_uri_has_html_svg_null_and_arbitrary_forms() -> Result<(), DomError> {
    let mut doc = document()?;

    // The HTML URI takes the Namespace fast path, keeps the local name's case,
    // and uppercases the whole qualified name for tagName/nodeName.
    let html = doc.create_element_ns_uri(Some("http://www.w3.org/1999/xhtml"), "html:SPAN")?;
    assert_eq!(doc.element_namespace(html)?, Namespace::Html);
    assert_eq!(
        doc.element_namespace_uri(html)?,
        Some("http://www.w3.org/1999/xhtml")
    );
    assert_eq!(doc.element_prefix(html)?, Some("html"));
    assert_eq!(doc.element_local_name(html)?, "SPAN");
    assert_eq!(doc.node_name(html)?, "HTML:SPAN");

    let svg = doc.create_element_ns_uri(Some("http://www.w3.org/2000/svg"), "s:svg")?;
    assert_eq!(doc.element_namespace(svg)?, Namespace::Svg);
    assert_eq!(doc.node_name(svg)?, "s:svg");

    // `None` and the empty string are the null namespace.
    let null = doc.create_element_ns_uri(None, "div")?;
    assert_eq!(doc.element_namespace_uri(null)?, None);
    assert_eq!(doc.element_prefix(null)?, None);
    assert_eq!(doc.node_name(null)?, "div");
    assert_eq!(
        doc.element_namespace(null),
        Err(DomError::NotSupported),
        "the null namespace has no Namespace enum value"
    );
    let empty = doc.create_element_ns_uri(Some(""), "span")?;
    assert_eq!(doc.element_namespace_uri(empty)?, None);
    Ok(())
}

#[test]
fn create_element_ns_uri_validates_qualified_names() -> Result<(), DomError> {
    let mut doc = document()?;

    for invalid in ["", "1foo", "-foo", ".foo", "foo>", "<foo", "fo o"] {
        assert_eq!(
            doc.create_element_ns_uri(None, invalid),
            Err(DomError::InvalidCharacter),
            "{invalid:?} is not a valid element local name"
        );
    }
    for invalid in [":foo", " foo:bar", "foo\u{0}:bar"] {
        assert_eq!(
            doc.create_element_ns_uri(Some("urn:x"), invalid),
            Err(DomError::InvalidCharacter),
            "{invalid:?} has an invalid namespace prefix"
        );
    }
    // A prefix requires a namespace, and the reserved prefixes are restricted.
    for (namespace, name) in [
        (None, "f:oo"),
        (Some("urn:x"), "xml:foo"),
        (None, "xmlns"),
        (None, "xmlfoo:bar"),
        (Some("urn:x"), "xmlns:foo"),
        (Some("http://www.w3.org/2000/xmlns/"), "foo"),
        (Some("http://www.w3.org/2000/xmlns/"), "foo:xmlns"),
    ] {
        assert_eq!(
            doc.create_element_ns_uri(namespace, name),
            Err(DomError::Namespace),
            "{namespace:?} {name:?} violates a namespace constraint"
        );
    }
    // The exceptions: `xml` in the XML namespace, `xmlns` in the XMLNS
    // namespace, and a non-reserved case-sensitive prefix.
    for (namespace, name) in [
        (Some("http://www.w3.org/XML/1998/namespace"), "xml:foo"),
        (Some("http://www.w3.org/2000/xmlns/"), "xmlns"),
        (Some("http://www.w3.org/2000/xmlns/"), "xmlns:foo"),
        (Some("urn:x"), "XML:foo"),
        (Some("urn:x"), "XMLNS"),
        (Some("urn:x"), "prefix::local"),
    ] {
        assert!(
            doc.create_element_ns_uri(namespace, name).is_ok(),
            "{namespace:?} {name:?} should be accepted"
        );
    }
    Ok(())
}

#[test]
fn namespace_attributes_use_namespace_and_local_name_identity() -> Result<(), DomError> {
    let mut doc = document()?;
    let element = doc.create_element_ns_uri(Some("urn:x"), "p:box")?;

    doc.set_attribute_ns(element, Some("urn:one"), "a:name", "1")?;
    doc.set_attribute_ns(element, Some("urn:two"), "b:name", "2")?;
    doc.set_attribute_ns(element, Some("urn:one"), "a:name", "updated")?;

    assert_eq!(
        doc.get_attribute_ns(element, Some("urn:one"), "name")?,
        Some("updated")
    );
    assert_eq!(
        doc.get_attribute_ns(element, Some("urn:two"), "name")?,
        Some("2")
    );
    assert!(
        doc.has_attribute_ns(element, Some("urn:one"), "name")?,
        "the same local name exists in urn:one"
    );
    assert!(
        !doc.has_attribute_ns(element, Some("urn:three"), "name")?,
        "an unknown namespace does not match"
    );
    assert_eq!(doc.attribute_names(element)?, ["a:name", "b:name"]);

    // `setAttribute` compares qualified names, so it updates the first
    // `a:name` attribute even though its namespace is `urn:one`.
    doc.set_attribute(element, "a:name", "qualified")?;
    assert_eq!(
        doc.get_attribute_ns(element, Some("urn:one"), "name")?,
        Some("qualified")
    );
    assert_eq!(doc.attribute(element, "a:name")?, Some("qualified"));

    // A null-namespace attribute whose local name contains a colon is a
    // different attribute from the namespaced one.
    doc.set_attribute(element, "urn:one:name", "colon")?;
    assert_eq!(
        doc.get_attribute_ns(element, None, "urn:one:name")?,
        Some("colon")
    );
    assert_eq!(
        doc.attribute_names(element)?,
        ["a:name", "b:name", "urn:one:name"]
    );

    doc.remove_attribute_ns(element, Some("urn:one"), "name")?;
    assert!(!doc.has_attribute_ns(element, Some("urn:one"), "name")?);
    assert_eq!(
        doc.get_attribute_ns(element, Some("urn:two"), "name")?,
        Some("2"),
        "removing one namespace leaves the other"
    );
    assert_eq!(doc.attribute_names(element)?, ["b:name", "urn:one:name"]);

    // `removeAttributeNS` takes a local name verbatim: `a:name` does not remove
    // the attribute whose local name is `name`.
    doc.set_attribute_ns(element, Some("urn:one"), "a:name", "1")?;
    doc.remove_attribute_ns(element, Some("urn:one"), "a:name")?;
    assert_eq!(
        doc.get_attribute_ns(element, Some("urn:one"), "name")?,
        Some("1")
    );

    let snapshot = doc.attribute_pairs_ns(element)?;
    let name = snapshot
        .iter()
        .find(|attribute| attribute.namespace.as_deref() == Some("urn:one"))
        .ok_or(DomError::InvalidNode)?;
    assert_eq!(name.name, "a:name");
    assert_eq!(name.local_name, "name");
    assert_eq!(name.prefix.as_deref(), Some("a"));
    assert_eq!(name.value, "1");
    Ok(())
}

#[test]
fn attribute_delete_and_creation_validate_like_their_interfaces() -> Result<(), DomError> {
    let mut doc = document()?;
    let created = doc.create_attribute_ns(Some("urn:x"), "p:name", "v")?;
    assert_eq!(created.name, "p:name");
    assert_eq!(created.local_name, "name");
    assert_eq!(created.namespace.as_deref(), Some("urn:x"));
    assert_eq!(created.prefix.as_deref(), Some("p"));
    assert_eq!(
        doc.create_attribute_ns(None, "p:name", "v"),
        Err(DomError::Namespace)
    );
    assert_eq!(
        doc.create_attribute_ns(Some("urn:x"), "p:", "v"),
        Err(DomError::InvalidCharacter)
    );
    let element = doc.create_element("div")?;
    assert_eq!(
        doc.create_attribute_ns(Some("urn:x"), "p:name", "v"),
        Ok(created),
        "creation does not need an element"
    );
    assert_eq!(doc.attribute_names(element)?.len(), 0);
    Ok(())
}

#[test]
fn fragment_import_keeps_foreign_attribute_namespaces() -> Result<(), DomError> {
    let mut doc = document()?;
    let div = doc.create_element("div")?;
    doc.set_inner_html(div, r#"<svg><g xlink:href="v" class="c"></g></svg>"#)?;
    let svg = doc.first_child(div)?.ok_or(DomError::InvalidNode)?;
    let g = doc.first_child(svg)?.ok_or(DomError::InvalidNode)?;

    assert_eq!(
        doc.get_attribute_ns(g, Some("http://www.w3.org/1999/xlink"), "href")?,
        Some("v")
    );
    assert_eq!(
        doc.get_attribute_ns(g, None, "xlink:href")?,
        None,
        "the parser adjusted the attribute, so its local name is `href`"
    );
    let snapshot = doc.attribute_pairs_ns(g)?;
    let href = snapshot
        .iter()
        .find(|attribute| attribute.local_name == "href")
        .ok_or(DomError::InvalidNode)?;
    assert_eq!(href.name, "xlink:href");
    assert_eq!(href.prefix.as_deref(), Some("xlink"));
    assert_eq!(
        href.namespace.as_deref(),
        Some("http://www.w3.org/1999/xlink")
    );
    assert_eq!(
        doc.inner_html(div)?,
        r#"<svg><g xlink:href="v" class="c"></g></svg>"#
    );
    Ok(())
}

#[test]
fn arbitrary_namespace_elements_serialize_and_clone_with_their_prefix() -> Result<(), DomError> {
    let mut doc = document()?;
    let element = doc.create_element_ns_uri(Some("urn:x"), "p:div")?;
    let text = doc.create_text("x")?;
    doc.append_child(element, text)?;
    assert_eq!(doc.outer_html(element)?, "<p:div>x</p:div>");

    let clone = doc.clone_node(element, true)?;
    assert_eq!(doc.element_prefix(clone)?, Some("p"));
    assert_eq!(doc.element_namespace_uri(clone)?, Some("urn:x"));
    assert_eq!(doc.outer_html(clone)?, "<p:div>x</p:div>");

    // An arbitrary-URI element's innerHTML parses with HTML rules (an AE
    // limitation of the three-namespace fragment parser), so markup that
    // contains a prefix is not reconstructed as an arbitrary-URI element.
    doc.set_inner_html(element, "<b>y</b>")?;
    assert_eq!(doc.inner_html(element)?, "<b>y</b>");
    Ok(())
}

/// Spec: WICG declarative-partial-updates — a `ProcessingInstruction` carries
/// pseudo-attributes parsed out of its data: `Name S* "=" S* quoted-value` pairs
/// separated by whitespace, values passing through XML's `Reference` production,
/// and the mutation observable as `characterData`.
#[test]
fn processing_instruction_pseudo_attributes_parse_validate_and_record() -> Result<(), DomError> {
    let mut doc = document()?;
    doc.set_content_type("application/xml");
    let observer = doc.create_observer()?;
    let pi =
        doc.create_processing_instruction("xml-stylesheet", r#"type="text/css" href="a?b&amp;c""#)?;
    doc.observe(observer, pi, character_data_options())?;

    // Parsing resolves character references and keeps document order.
    assert_eq!(doc.pi_attribute(pi, "href")?, Some("a?b&c".to_owned()));
    assert_eq!(doc.pi_attribute_names(pi)?, vec!["type", "href"]);
    assert!(doc.pi_has_attributes(pi)?);
    assert_eq!(doc.pi_attribute(pi, "nope")?, None);

    // Single quotes delimit too, and the pairing does not have to be uniform.
    let mixed = doc.create_processing_instruction("t", r#"a='b'   c = "d""#)?;
    assert_eq!(doc.pi_attribute_names(mixed)?, vec!["a", "c"]);

    // Malformed data simply has no attributes, and stays byte-identical.
    for data in [
        "a=b",
        r#"a="1"b="2""#,
        r#"a="<""#,
        r#"a="&unknown;""#,
        r#"a="1" a="2""#,
        "a=\"1\u{0}2\"",
    ] {
        let broken = doc.create_processing_instruction("t", data)?;
        assert_eq!(
            doc.pi_attribute_names(broken)?,
            Vec::<String>::new(),
            "{data}"
        );
        doc.pi_remove_attribute(broken, "a")?;
        assert_eq!(doc.text_content(broken)?, data, "{data}");
    }

    // setAttribute upserts in place, and both halves are validated.
    doc.pi_set_attribute(pi, "href", "b")?;
    assert_eq!(doc.pi_attribute(pi, "href")?, Some("b".to_owned()));
    assert_eq!(doc.pi_attribute_names(pi)?, vec!["type", "href"]);
    assert_eq!(
        doc.pi_set_attribute(pi, "novalue", "\u{1}"),
        Err(DomError::InvalidCharacter)
    );
    assert_eq!(
        doc.pi_set_attribute(pi, "no name", "x"),
        Err(DomError::InvalidCharacter)
    );
    assert_eq!(doc.text_content(pi)?, r#"type="text/css" href="b""#);

    // toggleAttribute and removeAttribute report the resulting presence.
    assert!(!doc.pi_toggle_attribute(pi, "href", None)?);
    assert_eq!(doc.pi_attribute_names(pi)?, vec!["type"]);
    assert!(doc.pi_toggle_attribute(pi, "href", None)?);
    assert_eq!(doc.pi_attribute(pi, "href")?, Some(String::new()));
    assert!(!doc.pi_toggle_attribute(pi, "type", Some(false))?);

    // Every rewrite is one characterData record on the instruction.
    let records = doc.take_records(observer)?;
    assert!(!records.is_empty(), "the rewrites must record");
    assert!(
        records
            .iter()
            .all(|record| record.kind == crate::MutationKind::CharacterData && record.target == pi)
    );
    Ok(())
}

/// Spec: WHATWG DOM §4.11 with WICG declarative-partial-updates — cloning and
/// importing keep the data, and a clone's attribute edits are independent.
#[test]
fn processing_instruction_clones_keep_and_diverge_from_data() -> Result<(), DomError> {
    let mut doc = document()?;
    doc.set_content_type("application/xml");
    let pi = doc.create_processing_instruction("t", r#"a="1""#)?;
    let clone = doc.clone_node(pi, false)?;
    assert_eq!(doc.node_type(clone)?, 7);
    assert_eq!(doc.text_content(clone)?, r#"a="1""#);

    doc.pi_set_attribute(clone, "a", "2")?;
    assert_eq!(doc.pi_attribute(clone, "a")?, Some("2".to_owned()));
    assert_eq!(doc.pi_attribute(pi, "a")?, Some("1".to_owned()));

    let mut other = document()?;
    other.set_content_type("application/xml");
    let imported = doc.clone_node_into(&mut other, pi, false)?;
    assert_eq!(other.node_type(imported)?, 7);
    assert_eq!(other.pi_attribute(imported, "a")?, Some("1".to_owned()));
    Ok(())
}

/// Spec: WHATWG DOM §4.11 — a CDATA section is a `Text` subclass: node type 4,
/// `#cdata-section` name, verbatim data, byte-identical equality and cloning, and
/// a `<![CDATA[…]]>` XML serialization. An HTML document rejects creation.
#[test]
fn cdata_sections_are_text_subclass_nodes_rejected_only_by_html_documents() -> Result<(), DomError>
{
    let mut doc = document()?;
    doc.set_content_type("application/xml");
    let cdata = doc.create_cdata_section("a < b & c")?;
    assert_eq!(doc.node_type(cdata)?, 4);
    assert_eq!(doc.node_name(cdata)?, "#cdata-section");
    assert_eq!(doc.text_content(cdata)?, "a < b & c");
    assert_eq!(doc.node_length(cdata)?, 9);

    // Character-data rules still apply.
    doc.replace_data(cdata, 0, 1, "A")?;
    assert_eq!(doc.text_content(cdata)?, "A < b & c");

    // A CDATA section is not equal to a text node with the same data.
    let text = doc.create_text("A < b & c")?;
    assert_ne!(doc.node_type(text)?, doc.node_type(cdata)?);

    // Clones keep the node type, and serialization uses the section markers
    // instead of XML-escaping the data.
    let clone = doc.clone_node(cdata, false)?;
    assert_eq!(doc.node_type(clone)?, 4);
    assert_eq!(doc.serialize_xml(clone)?, "<![CDATA[A < b & c]]>");
    assert_eq!(doc.serialize_xml(text)?, "A &lt; b &amp; c");

    // Importing into another XML document keeps the type.
    let mut other = document()?;
    other.set_content_type("image/svg+xml");
    let imported = doc.clone_node_into(&mut other, cdata, false)?;
    assert_eq!(other.node_type(imported)?, 4);
    assert_eq!(other.node_name(imported)?, "#cdata-section");

    // A clone into an HTML document stays a CDATA section.
    let mut html_doc = document()?;
    let into_html = doc.clone_node_into(&mut html_doc, cdata, false)?;
    assert_eq!(html_doc.node_type(into_html)?, 4);

    // An HTML document throws NotSupportedError; an XHTML document allows sections.
    let mut html = document()?;
    assert_eq!(html.content_type(), "text/html");
    assert_eq!(html.create_cdata_section("x"), Err(DomError::NotSupported));
    let mut xhtml = document()?;
    xhtml.set_content_type("application/xhtml+xml");
    let section = xhtml.create_cdata_section("x")?;
    assert_eq!(xhtml.node_type(section)?, 4);

    // The section markers may not appear in the data.
    assert_eq!(
        doc.create_cdata_section(" ]]>  "),
        Err(DomError::InvalidCharacter)
    );
    Ok(())
}

/// Spec: WHATWG DOM §4.11 — `wholeText` gathers the logically adjacent *exclusive*
/// `Text` siblings around the receiver; a sibling `CDATASection` ends the run
/// because it is not a `Text` node.
#[test]
fn whole_text_stops_at_cdata_and_keep_text_runs_contiguous() -> Result<(), DomError> {
    let mut doc = document()?;
    doc.set_content_type("application/xml");
    let parent = doc.create_element("p")?;
    let first = doc.create_text("a")?;
    let middle = doc.create_cdata_section("B")?;
    let last = doc.create_text("c")?;
    for node in [first, middle, last] {
        doc.append_child(parent, node)?;
    }
    // The plain runs stop at the CDATA section, which is the spec point.
    assert_eq!(doc.whole_text(first)?, "a");
    assert_eq!(doc.whole_text(middle)?, "aBc");
    assert_eq!(doc.whole_text(last)?, "c");

    // Two adjacent plain texts concatenate, and each reports the run.
    let second = doc.create_text("b")?;
    doc.insert_before(parent, second, middle)?;
    assert_eq!(doc.whole_text(first)?, "ab");
    assert_eq!(doc.whole_text(second)?, "ab");
    // The CDATA receiver gathers the same adjacent text run around itself.
    assert_eq!(doc.whole_text(middle)?, "abBc");

    // `normalize()` merges the plain pair but leaves the CDATA section alone.
    doc.normalize(parent)?;
    let mut kinds = Vec::new();
    let mut child = doc.first_child(parent)?;
    while let Some(current) = child {
        kinds.push(doc.node_type(current)?);
        child = doc.next_sibling(current)?;
    }
    assert_eq!(kinds, vec![3, 4, 3]);
    assert_eq!(doc.text_content(parent)?, "abBc");
    Ok(())
}

/// Spec: Web Animations 1 §4.8 — strictly offscreen infinite CSS `@keyframes`
/// animations are throttled from waking the event loop until scrolled into
/// view, whereas finite animations and fixed/sticky (`None`) boxes are never
/// throttled.
#[test]
fn offscreen_infinite_animations_throttle_until_scrolled_into_view_while_finite_never_throttles()
-> Result<(), DomError> {
    let mut doc = document()?;
    let root = doc.create_element("div")?;
    let inf_el = doc.create_element("div")?;
    let fin_el = doc.create_element("div")?;
    let fixed_el = doc.create_element("div")?;
    doc.append_child(doc.root(), root)?;
    doc.append_child(root, inf_el)?;
    doc.append_child(root, fin_el)?;
    doc.append_child(root, fixed_el)?;
    doc.set_transition_time_ms(0.0);

    let make_anim = |iterations: f64| crate::ActiveCssAnimation {
        start_ms: 0.0,
        paused_at_ms: None,
        duration_ms: 1000.0,
        delay_ms: 0.0,
        iterations,
        started: true,
        last_iteration: 0,
        finished: false,
    };
    doc.with_transitions_mut(inf_el, |s| {
        s.active_animations
            .insert("spin".to_owned(), make_anim(f64::INFINITY));
    })?;

    // Before layout bounds are recorded, nothing is throttled.
    assert_eq!(doc.next_animation_event_deadline_ms(), Some(1000));

    // Place `inf_el` strictly below a 1000x700 viewport at scroll (0, 0).
    let mut bounds = std::collections::HashMap::new();
    bounds.insert(inf_el, Some((0.0, 2000.0, 100.0, 2100.0)));
    doc.sync_animation_layout_bounds(1000.0, 700.0, &bounds);
    assert_eq!(
        doc.next_animation_event_deadline_ms(),
        None,
        "offscreen infinite animation must not schedule a wake"
    );
    doc.set_transition_time_ms(1500.0);
    assert!(
        doc.drain_pending_animation_events().is_empty(),
        "offscreen infinite animation must not emit iteration events"
    );

    // Scrolling into view immediately unthrottles the infinite animation.
    doc.set_scroll_offset(0, 1500);
    assert_eq!(doc.next_animation_event_deadline_ms(), Some(1000));
    let events = doc.drain_pending_animation_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, inf_el);

    // Scroll back away -> throttled again.
    doc.set_scroll_offset(0, 0);
    assert_eq!(doc.next_animation_event_deadline_ms(), None);

    // Add a finite offscreen animation -> MUST NOT be throttled so animationend fires.
    doc.with_transitions_mut(fin_el, |s| {
        s.active_animations
            .insert("fade".to_owned(), make_anim(2.0));
    })?;
    bounds.insert(fin_el, Some((0.0, 3000.0, 100.0, 3100.0)));
    doc.sync_animation_layout_bounds(1000.0, 700.0, &bounds);
    assert_eq!(
        doc.next_animation_event_deadline_ms(),
        Some(1000),
        "finite offscreen animation must never be throttled"
    );

    // Fixed/sticky infinite animation mapped to `None` -> MUST NOT be throttled.
    doc.with_transitions_mut(fin_el, |s| s.active_animations.clear())?;
    doc.with_transitions_mut(fixed_el, |s| {
        s.active_animations
            .insert("pulse".to_owned(), make_anim(f64::INFINITY));
    })?;
    bounds.insert(fixed_el, None);
    doc.sync_animation_layout_bounds(1000.0, 700.0, &bounds);
    assert_eq!(
        doc.next_animation_event_deadline_ms(),
        Some(1000),
        "fixed/sticky infinite animation must never be throttled"
    );
    Ok(())
}

/// Verifies `suppress_transition_state_updates()` preserves existing transition
/// and animation state across scratch mutations and restores writes on drop.
#[test]
fn suppress_transition_state_updates_preserves_existing_transitions_and_animations()
-> Result<(), DomError> {
    let mut doc = document()?;
    let el = doc.create_element("div")?;
    doc.append_child(doc.root(), el)?;
    doc.with_transitions_mut(el, |s| {
        s.active_animations.insert(
            "spin".to_owned(),
            crate::ActiveCssAnimation {
                start_ms: 0.0,
                paused_at_ms: None,
                duration_ms: 500.0,
                delay_ms: 0.0,
                iterations: f64::INFINITY,
                started: true,
                last_iteration: 0,
                finished: false,
            },
        );
    })?;

    {
        let _guard = doc.suppress_transition_state_updates();
        doc.with_transitions_mut(el, |s| {
            s.active_animations.clear();
        })?;
    }

    assert!(
        doc.has_any_tracked_animations(),
        "suppressed pass must not clear real active animations"
    );

    // After the guard drops, real mutations persist again.
    doc.with_transitions_mut(el, |s| {
        s.active_animations.clear();
    })?;
    assert!(!doc.has_any_tracked_animations());
    Ok(())
}

#[test]
fn session_html_carries_live_form_state_and_never_a_password() -> Result<(), DomError> {
    let markup = "<!DOCTYPE html><html><head></head><body>\
        <input id=\"text\" value=\"old\"><input id=\"same\" value=\"kept\">\
        <input id=\"secret\" type=\"password\"><input id=\"on\" type=\"checkbox\">\
        <input id=\"off\" type=\"checkbox\" checked=\"\"><textarea id=\"area\">before</textarea>\
        <select id=\"pick\"><option selected=\"\">a</option><option>b</option></select>\
        </body></html>";
    let mut doc = document()?;
    doc.set_document_html(markup)?;
    assert_eq!(
        doc.session_html()?,
        markup,
        "untouched controls keep their markup"
    );

    let find = |doc: &Document, id: &str| -> Result<NodeSlot, DomError> {
        doc.get_element_by_id(id)?.ok_or(DomError::NotFound)
    };
    let edits = [
        ("text", "new \"<&"),
        ("secret", "hunter2"),
        ("area", "\nline <b>"),
        ("pick", "b"),
    ];
    for (id, value) in edits {
        let node = find(&doc, id)?;
        doc.set_control_value(node, value)?;
    }
    for (id, checked) in [("on", true), ("off", false)] {
        let node = find(&doc, id)?;
        doc.set_checked(node, checked)?;
    }
    let saved = doc.session_html()?;
    assert!(!saved.contains("hunter2"));

    let mut restored = document()?;
    restored.set_document_html(&saved)?;
    for (id, value) in edits {
        let node = find(&restored, id)?;
        let expected = if id == "secret" { "" } else { value };
        assert_eq!(restored.control_value(node)?, expected, "{id}");
    }
    for (id, checked) in [("on", true), ("off", false)] {
        let node = find(&restored, id)?;
        assert_eq!(restored.checkedness(node)?, checked, "{id}");
    }
    Ok(())
}
