use ae_base::NodeSlot;
use ae_html::{ShadowRootMode, SlotAssignmentMode};

use crate::{
    CustomElementDefinition, CustomElementState, Document, DomError, EventInit, EventPhase,
    ListenerEffect, ListenerOptions, MutationKind, ObserveOptions, PopoverKind, PopoverToggle,
    Reaction, ShadowOptions, StorageEvent, StorageEventInit,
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

fn child_list() -> ObserveOptions {
    ObserveOptions {
        subtree: false,
        child_list: true,
        attributes: false,
        attribute_old_value: false,
        attribute_filter: None,
    }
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
