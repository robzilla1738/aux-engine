#![forbid(unsafe_code)]

//! Structure-of-arrays DOM for Aux Engine.
//!
//! Spec: WHATWG DOM §2.9 (dispatch), §4.2 (tree mutation), §4.3 (mutation observers),
//! §4.8 (shadow trees); WHATWG HTML custom elements and the HTML event loop's reaction
//! queue are represented as data on the document. `WebIDL` column offsets come from
//! [`core_member_offset`]. Each node has one `GC` cell ([`ae_gc::DomNodeCell`]) rooted
//! for the life of the [`Document`].
//!
//! Not implemented, and not stubbed: `document.all`, manual slot assignment,
//! declarative shadow adoption, focus delegation, node iterators, `Attr`
//! wrappers (`createAttribute`/`createAttributeNS` return data, not nodes),
//! `AbortSignal` listeners, trusted-event legacy aliases, and running
//! a custom element constructor as JavaScript `this`.
//!
//! [`forms`], [`editing`], and [`ime`] cover form controls, live ranges and
//! selection, contenteditable insertion, the document copy payload, drag and
//! drop, find-in-page, and an edit session. `EditContext`, `execCommand`,
//! `designMode`, and the `AppKit` `NSTextInputClient` binding are absent.

mod attrs;
mod canvas;
mod custom;
mod delta;
mod details;
mod dialog;
mod document;
mod editing;
mod error;
mod event;
mod forms;
mod html;
mod html_steps;
mod ime;
mod name;
mod observe;
mod parts;
mod popover;
mod slots;
mod storage;
mod tables;
mod types;

pub use canvas::{
    CanvasBitmap, CanvasBlendMode, CanvasColorSpace, CanvasDrawImage, CanvasFill, CanvasLineCap,
    CanvasLineJoin, CanvasPathCommand, CanvasPathPaint, CanvasPutPixels, CanvasStrokeStyle,
};
pub use delta::{DeltaNodeKind, DomDelta};
pub use dialog::dialog_command_valid;
pub use document::{
    ActiveCssAnimation, ActiveDisplayTransition, ActiveOpacityTransition, ActivePropertyTransition,
    AnimationBounds, AnimationEventKind, AttributeValue, Document, ElementTransitions,
    PendingAnimationEvent, PendingTransitionEnd, PendingTransitionLifecycle,
    TransitionLifecycleKind, TransitionMutationGuard,
};
pub use editing::{
    BoundaryPoint, CollapseTo, CompareHow, ContentEditableState, DragOperation, EffectAllowed,
    LiveRangeId, PointOrder, Range, Selection, StaticRange,
};
pub use error::DomError;
pub use forms::{
    ControlDisplay, FormEntry, FormSubmission, SelectPhase, SelectPopup, SubmitEncoding,
    SubmitMethod, ValidationReport, ValidityState,
};
pub use html_steps::RenderingUpdate;
pub use ime::{CodeUnitRange, CompositionSession, EditSession, ImeError};
pub use parts::{PartAssignments, PartExposure};
pub use slots::SlotAssignments;
pub use storage::{Atom, SlotBucket, bloom_mask_with};
pub use types::{
    ClosedBy, CustomElementDefinition, CustomElementState, DetailsToggle, DialogEvent,
    DialogPointer, DispatchOutcome, DispatchRecord, EventInit, EventPhase, ListenerEffect,
    ListenerOptions, MutationKind, MutationRecord, ObserveOptions, ObserverId, PopoverKind,
    PopoverToggle, Reaction, ShadowOptions, StorageEvent, StorageEventInit,
};

pub use ae_html::{Namespace, ShadowRootMode, SlotAssignmentMode};

use std::sync::OnceLock;

/// `DOMJIT` column offset of one pinned core DOM member.
///
/// The offset is [`ae_webidl::SoaField::offset`] when the member has a `SoA` column.
/// Members without `[DOMJIT]`, and pure getters with no column, return `None`.
///
/// # Errors
/// Returns [`DomError::Bindings`] when the pinned snapshot cannot be lowered.
pub fn core_member_offset(interface: &str, member: &str) -> Result<Option<u16>, DomError> {
    let bindings = pinned_bindings()?;
    let Some(found) = bindings.member(interface, member) else {
        return Ok(None);
    };
    Ok(found.domjit.as_ref().and_then(|domjit| domjit.field_offset))
}

fn pinned_bindings() -> Result<&'static ae_webidl::Bindings, DomError> {
    static PINNED: OnceLock<Result<ae_webidl::Bindings, String>> = OnceLock::new();
    let cached =
        PINNED.get_or_init(|| ae_webidl::core_dom_bindings().map_err(|error| error.to_string()));
    match cached {
        Ok(bindings) => Ok(bindings),
        Err(message) => Err(DomError::Bindings(message.clone())),
    }
}

#[cfg(test)]
mod tests;
