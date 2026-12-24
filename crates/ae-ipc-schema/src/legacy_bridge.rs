//! Pure domain-type bridge delegating all legacy v1/v5 wire encoding and decoding
//! to the `.aeidl`-generated `generated::legacy_v1` and `generated::legacy_v5` codecs.
//!
//! Contains zero hand-written binary parsing or serialization.

use ae_base::{CapabilityToken, ProcessId, SiteKey, StoragePartitionId};

use crate::generated::legacy_v1 as v1;
use crate::generated::legacy_v5 as v5;
use crate::generated::types as gt;
use crate::{
    A11yNode, ActivationResult, ActivationTarget, DamageRect, DocumentState, DomOp, DomResult,
    EditableOp, ErrorCode, FocusAction, FocusStop, FrameSeq, GeometryQuery, GeometryReport,
    ImeKind, KernelToRenderer, KeyKind, MAX_BULK_BYTES, MAX_CHUNK_BYTES, MAX_FONT_SHM_BYTES,
    MAX_URL_BYTES, NavId, PendingNavigation, PixelFormat, PointerKind, RendererToKernel,
    SelectionOp, SelectionReport, ShutdownReason, TaskId, TextSource, ViewId, WireError,
};

fn req_nonzero(raw: u64) -> Result<u64, WireError> {
    if raw == 0 {
        Err(WireError::InvalidDomainValue)
    } else {
        Ok(raw)
    }
}

fn to_gview(v: ViewId) -> Result<gt::ViewId, WireError> {
    gt::ViewId::new(v.raw()).ok_or(WireError::InvalidDomainValue)
}

fn from_gview(v: gt::ViewId) -> Result<ViewId, WireError> {
    ViewId::new(v.raw()).ok_or(WireError::InvalidDomainValue)
}

fn to_gtask(v: TaskId) -> Result<gt::TaskId, WireError> {
    gt::TaskId::new(v.raw()).ok_or(WireError::InvalidDomainValue)
}

fn from_gtask(v: gt::TaskId) -> Result<TaskId, WireError> {
    TaskId::new(v.raw()).ok_or(WireError::InvalidDomainValue)
}

fn to_gseq(v: FrameSeq) -> Result<gt::FrameSeq, WireError> {
    gt::FrameSeq::new(v.raw()).ok_or(WireError::InvalidDomainValue)
}

fn from_gseq(v: gt::FrameSeq) -> Result<FrameSeq, WireError> {
    FrameSeq::new(v.raw()).ok_or(WireError::InvalidDomainValue)
}

fn decode_utf8(bytes: Vec<u8>) -> Result<String, WireError> {
    String::from_utf8(bytes).map_err(|_| WireError::InvalidUtf8)
}

/// Accepts the announced length of a bulk message only inside its bounds.
fn bulk_len(bytes: u32) -> Result<u32, WireError> {
    match usize::try_from(bytes) {
        Ok(0) => Err(WireError::InvalidDomainValue),
        Ok(len) if len <= MAX_BULK_BYTES => Ok(bytes),
        _ => Err(WireError::BlobTooLong),
    }
}

/// Bounds the URL length announced for a shared-memory document.
fn shm_url_len(bytes: u32) -> Result<u32, WireError> {
    if usize::try_from(bytes).unwrap_or(usize::MAX) > MAX_URL_BYTES {
        return Err(WireError::StringTooLong);
    }
    Ok(bytes)
}

/// A bulk chunk always makes progress and always fits one frame.
fn bulk_chunk(bytes: &[u8]) -> Result<Vec<u8>, WireError> {
    match bytes.len() {
        0 => Err(WireError::InvalidDomainValue),
        len if len <= MAX_CHUNK_BYTES => Ok(bytes.to_vec()),
        _ => Err(WireError::BlobTooLong),
    }
}

fn decode_canonical_site(scheme: &str, host: &str) -> Result<SiteKey, WireError> {
    let site = SiteKey::new(scheme, host).map_err(|_| WireError::InvalidDomainValue)?;
    if site.scheme() != scheme || site.host() != host {
        return Err(WireError::InvalidDomainValue);
    }
    Ok(site)
}

const fn to_reason(r: ShutdownReason) -> v5::LegacyShutdownReason {
    match r {
        ShutdownReason::Clean => v5::LegacyShutdownReason::Clean,
        ShutdownReason::Restart => v5::LegacyShutdownReason::Restart,
        ShutdownReason::ParentExit => v5::LegacyShutdownReason::ParentExit,
        ShutdownReason::ProtocolViolation => v5::LegacyShutdownReason::ProtocolViolation,
    }
}

const fn from_reason(r: v5::LegacyShutdownReason) -> ShutdownReason {
    match r {
        v5::LegacyShutdownReason::Clean => ShutdownReason::Clean,
        v5::LegacyShutdownReason::Restart => ShutdownReason::Restart,
        v5::LegacyShutdownReason::ParentExit => ShutdownReason::ParentExit,
        v5::LegacyShutdownReason::ProtocolViolation => ShutdownReason::ProtocolViolation,
    }
}

const fn to_err_code(c: ErrorCode) -> v5::LegacyErrorCode {
    match c {
        ErrorCode::UnexpectedMessage => v5::LegacyErrorCode::UnexpectedMessage,
        ErrorCode::UnknownView => v5::LegacyErrorCode::UnknownView,
        ErrorCode::TooManyChunks => v5::LegacyErrorCode::TooManyChunks,
        ErrorCode::SequenceMismatch => v5::LegacyErrorCode::SequenceMismatch,
        ErrorCode::RenderFailed => v5::LegacyErrorCode::RenderFailed,
        ErrorCode::PayloadTooLarge => v5::LegacyErrorCode::PayloadTooLarge,
        ErrorCode::Cancelled => v5::LegacyErrorCode::Cancelled,
        ErrorCode::QueueFull => v5::LegacyErrorCode::QueueFull,
        ErrorCode::StaleGeneration => v5::LegacyErrorCode::StaleGeneration,
    }
}

const fn from_err_code(c: v5::LegacyErrorCode) -> ErrorCode {
    match c {
        v5::LegacyErrorCode::UnexpectedMessage => ErrorCode::UnexpectedMessage,
        v5::LegacyErrorCode::UnknownView => ErrorCode::UnknownView,
        v5::LegacyErrorCode::TooManyChunks => ErrorCode::TooManyChunks,
        v5::LegacyErrorCode::SequenceMismatch => ErrorCode::SequenceMismatch,
        v5::LegacyErrorCode::RenderFailed => ErrorCode::RenderFailed,
        v5::LegacyErrorCode::PayloadTooLarge => ErrorCode::PayloadTooLarge,
        v5::LegacyErrorCode::Cancelled => ErrorCode::Cancelled,
        v5::LegacyErrorCode::QueueFull => ErrorCode::QueueFull,
        v5::LegacyErrorCode::StaleGeneration => ErrorCode::StaleGeneration,
    }
}

fn to_dom_op(op: &DomOp) -> v5::LegacyDomOp {
    match op {
        DomOp::State { now_ms } => v5::LegacyDomOp::State(*now_ms),
        DomOp::Focus(f) => v5::LegacyDomOp::Focus(match f {
            FocusAction::None => v5::LegacyFocusAction::None,
            FocusAction::Handle(h) => v5::LegacyFocusAction::Handle(*h),
            FocusAction::ElementId(id) => v5::LegacyFocusAction::ElementId(id.clone()),
            FocusAction::SetVisible(v) => v5::LegacyFocusAction::SetVisible(*v),
        }),
        DomOp::Geometry(g) => v5::LegacyDomOp::Geometry(match g {
            GeometryQuery::Handle(h) => v5::LegacyGeometryQuery::Handle(*h),
            GeometryQuery::ElementId(id) => v5::LegacyGeometryQuery::ElementId(id.clone()),
            GeometryQuery::FragmentTarget(t) => v5::LegacyGeometryQuery::FragmentTarget(t.clone()),
        }),
        DomOp::Selection(s) => v5::LegacyDomOp::Selection(match s {
            SelectionOp::Clear => v5::LegacySelectionOp::Clear,
            SelectionOp::SelectAllText => v5::LegacySelectionOp::SelectAllText,
            SelectionOp::SelectTextById {
                element_id,
                start,
                end,
            } => v5::LegacySelectionOp::SelectTextById(v5::LegacySelectTextById {
                element_id: element_id.clone(),
                start: *start,
                end: *end,
            }),
            SelectionOp::SetRange { handle, start, end } => {
                v5::LegacySelectionOp::SetRange(v5::LegacySetRange {
                    handle: *handle,
                    start: *start,
                    end: *end,
                })
            }
            SelectionOp::DragRange {
                start_handle,
                end_handle,
            } => v5::LegacySelectionOp::DragRange(v5::LegacyDragRange {
                start_handle: *start_handle,
                end_handle: *end_handle,
            }),
            SelectionOp::SelectElementText { handle } => {
                v5::LegacySelectionOp::SelectElementText(*handle)
            }
            SelectionOp::Extract => v5::LegacySelectionOp::Extract,
        }),
        DomOp::FindText { query } => v5::LegacyDomOp::FindText(query.clone()),
        DomOp::Activate(a) => v5::LegacyDomOp::Activate(match a {
            ActivationTarget::Handle(h) => v5::LegacyActivationTarget::Handle(*h),
            ActivationTarget::FocusedForm => v5::LegacyActivationTarget::FocusedForm,
        }),
        DomOp::ControlWrite {
            handle,
            value,
            reflect_attribute,
        } => v5::LegacyDomOp::ControlWrite(v5::LegacyControlWrite {
            handle: *handle,
            value: value.as_bytes().to_vec(),
            reflect_attribute: *reflect_attribute,
        }),
        DomOp::Editable(e) => v5::LegacyDomOp::Editable(match e {
            EditableOp::InsertText(t) => v5::LegacyEditableOp::InsertText(t.as_bytes().to_vec()),
            EditableOp::Backspace => v5::LegacyEditableOp::Backspace,
        }),
        DomOp::TakeNavigation => v5::LegacyDomOp::TakeNavigation,
        DomOp::ReadText(source) => v5::LegacyDomOp::ReadText(match source {
            TextSource::FocusedValue => v5::LegacyTextSource::FocusedValue,
            TextSource::Selection => v5::LegacyTextSource::Selection,
            TextSource::Document => v5::LegacyTextSource::Document,
        }),
    }
}

fn from_dom_op(op: v5::LegacyDomOp) -> Result<DomOp, WireError> {
    Ok(match op {
        v5::LegacyDomOp::State(now_ms) => DomOp::State { now_ms },
        v5::LegacyDomOp::Focus(f) => DomOp::Focus(match f {
            v5::LegacyFocusAction::None => FocusAction::None,
            v5::LegacyFocusAction::Handle(h) => FocusAction::Handle(h),
            v5::LegacyFocusAction::ElementId(id) => FocusAction::ElementId(id),
            v5::LegacyFocusAction::SetVisible(v) => FocusAction::SetVisible(v),
        }),
        v5::LegacyDomOp::Geometry(g) => DomOp::Geometry(match g {
            v5::LegacyGeometryQuery::Handle(h) => GeometryQuery::Handle(h),
            v5::LegacyGeometryQuery::ElementId(id) => GeometryQuery::ElementId(id),
            v5::LegacyGeometryQuery::FragmentTarget(t) => GeometryQuery::FragmentTarget(t),
        }),
        v5::LegacyDomOp::Selection(s) => DomOp::Selection(match s {
            v5::LegacySelectionOp::Clear => SelectionOp::Clear,
            v5::LegacySelectionOp::SelectAllText => SelectionOp::SelectAllText,
            v5::LegacySelectionOp::SelectTextById(v) => SelectionOp::SelectTextById {
                element_id: v.element_id,
                start: v.start,
                end: v.end,
            },
            v5::LegacySelectionOp::SetRange(v) => SelectionOp::SetRange {
                handle: v.handle,
                start: v.start,
                end: v.end,
            },
            v5::LegacySelectionOp::DragRange(v) => SelectionOp::DragRange {
                start_handle: v.start_handle,
                end_handle: v.end_handle,
            },
            v5::LegacySelectionOp::SelectElementText(handle) => {
                SelectionOp::SelectElementText { handle }
            }
            v5::LegacySelectionOp::Extract => SelectionOp::Extract,
        }),
        v5::LegacyDomOp::FindText(query) => DomOp::FindText { query },
        v5::LegacyDomOp::Activate(a) => DomOp::Activate(match a {
            v5::LegacyActivationTarget::Handle(h) => ActivationTarget::Handle(h),
            v5::LegacyActivationTarget::FocusedForm => ActivationTarget::FocusedForm,
        }),
        v5::LegacyDomOp::ControlWrite(c) => DomOp::ControlWrite {
            handle: c.handle,
            value: decode_utf8(c.value)?,
            reflect_attribute: c.reflect_attribute,
        },
        v5::LegacyDomOp::Editable(e) => DomOp::Editable(match e {
            v5::LegacyEditableOp::InsertText(t) => EditableOp::InsertText(decode_utf8(t)?),
            v5::LegacyEditableOp::Backspace => EditableOp::Backspace,
        }),
        v5::LegacyDomOp::TakeNavigation => DomOp::TakeNavigation,
        v5::LegacyDomOp::ReadText(source) => DomOp::ReadText(match source {
            v5::LegacyTextSource::FocusedValue => TextSource::FocusedValue,
            v5::LegacyTextSource::Selection => TextSource::Selection,
            v5::LegacyTextSource::Document => TextSource::Document,
        }),
    })
}

fn to_dom_result(result: &DomResult) -> v5::LegacyDomResult {
    match result {
        DomResult::State(s) => v5::LegacyDomResult::State(v5::LegacyDocumentState {
            scroll_x: s.scroll_x,
            scroll_y: s.scroll_y,
            focused_handle: s.focused_handle,
            focused_id: s.focused_id.clone(),
            focused_tag: s.focused_tag.clone(),
            focused_input_type: s.focused_input_type.clone(),
            focused_has_link: s.focused_has_link,
            focused_is_password: s.focused_is_password,
            focused_is_text_entry: s.focused_is_text_entry,
            focused_is_editable: s.focused_is_editable,
            has_selected_text: s.has_selected_text,
            selected_fragments: s.selected_fragments,
            hovered_handle: s.hovered_handle,
            active_transitions: s.active_transitions,
            pending_animation_events: s.pending_animation_events,
            next_wake_deadline_ms: s.next_wake_deadline_ms,
            title: s.title.clone(),
            history_index: s.history_index,
            history_length: s.history_length,
        }),
        DomResult::Focus {
            focused,
            focused_id,
        } => v5::LegacyDomResult::Focus(v5::LegacyFocusReq {
            focused: *focused,
            focused_id: focused_id.clone(),
        }),
        DomResult::Geometry(g) => v5::LegacyDomResult::Geometry(v5::LegacyGeometryReport {
            found: g.found,
            handle: g.handle,
            x: g.x,
            y: g.y,
            width: g.width,
            height: g.height,
        }),
        DomResult::Selection(s) => v5::LegacyDomResult::Selection(v5::LegacySelectionReport {
            changed: s.changed,
            selected_text: s.selected_text.as_bytes().to_vec(),
            copied_text: s.copied_text.as_bytes().to_vec(),
            highlighted_fragments: s.highlighted_fragments,
        }),
        DomResult::Find(matches) => v5::LegacyDomResult::Find(
            matches
                .iter()
                .map(|&(handle, start, end)| v5::LegacyFindMatch { handle, start, end })
                .collect(),
        ),
        DomResult::Activation(a) => v5::LegacyDomResult::Activation(match a {
            ActivationResult::None => v5::LegacyActivationResult::None,
            ActivationResult::Toggled => v5::LegacyActivationResult::Toggled,
            ActivationResult::Link { href, target } => {
                v5::LegacyActivationResult::Link(v5::LegacyLink {
                    href: href.clone(),
                    target: target.clone(),
                })
            }
            ActivationResult::Form {
                action,
                method,
                encoding,
                body,
            } => v5::LegacyActivationResult::Form(v5::LegacyForm {
                action: action.clone(),
                method: *method,
                encoding: *encoding,
                body: body.clone(),
            }),
        }),
        DomResult::Ack { changed } => v5::LegacyDomResult::Ack(*changed),
        DomResult::Text { text } => v5::LegacyDomResult::Text(text.as_bytes().to_vec()),
        DomResult::Navigation { pending } => {
            v5::LegacyDomResult::Navigation(pending.as_ref().map(|p| v5::LegacyPendingNavigation {
                url: p.url.clone(),
                replace: p.replace,
                reload: p.reload,
                history_delta: p.history_delta,
            }))
        }
    }
}

fn from_dom_result(result: v5::LegacyDomResult) -> Result<DomResult, WireError> {
    Ok(match result {
        v5::LegacyDomResult::State(s) => DomResult::State(DocumentState {
            scroll_x: s.scroll_x,
            scroll_y: s.scroll_y,
            focused_handle: s.focused_handle,
            focused_id: s.focused_id,
            focused_tag: s.focused_tag,
            focused_input_type: s.focused_input_type,
            focused_has_link: s.focused_has_link,
            focused_is_password: s.focused_is_password,
            focused_is_text_entry: s.focused_is_text_entry,
            focused_is_editable: s.focused_is_editable,
            has_selected_text: s.has_selected_text,
            selected_fragments: s.selected_fragments,
            hovered_handle: s.hovered_handle,
            active_transitions: s.active_transitions,
            pending_animation_events: s.pending_animation_events,
            next_wake_deadline_ms: s.next_wake_deadline_ms,
            title: s.title,
            history_index: s.history_index,
            history_length: s.history_length,
        }),
        v5::LegacyDomResult::Focus(f) => DomResult::Focus {
            focused: f.focused,
            focused_id: f.focused_id,
        },
        v5::LegacyDomResult::Geometry(g) => DomResult::Geometry(GeometryReport {
            found: g.found,
            handle: g.handle,
            x: g.x,
            y: g.y,
            width: g.width,
            height: g.height,
        }),
        v5::LegacyDomResult::Selection(s) => DomResult::Selection(SelectionReport {
            changed: s.changed,
            selected_text: decode_utf8(s.selected_text)?,
            copied_text: decode_utf8(s.copied_text)?,
            highlighted_fragments: s.highlighted_fragments,
        }),
        v5::LegacyDomResult::Find(matches) => DomResult::Find(
            matches
                .into_iter()
                .map(|m| (m.handle, m.start, m.end))
                .collect(),
        ),
        v5::LegacyDomResult::Activation(a) => DomResult::Activation(match a {
            v5::LegacyActivationResult::None => ActivationResult::None,
            v5::LegacyActivationResult::Toggled => ActivationResult::Toggled,
            v5::LegacyActivationResult::Link(l) => ActivationResult::Link {
                href: l.href,
                target: l.target,
            },
            v5::LegacyActivationResult::Form(f) => ActivationResult::Form {
                action: f.action,
                method: f.method,
                encoding: f.encoding,
                body: f.body,
            },
        }),
        v5::LegacyDomResult::Ack(changed) => DomResult::Ack { changed },
        v5::LegacyDomResult::Text(t) => DomResult::Text {
            text: decode_utf8(t)?,
        },
        v5::LegacyDomResult::Navigation(p) => DomResult::Navigation {
            pending: p.map(|p| PendingNavigation {
                url: p.url,
                replace: p.replace,
                reload: p.reload,
                history_delta: p.history_delta,
            }),
        },
    })
}

#[allow(clippy::too_many_lines)]
pub(crate) fn encode_kernel_v5(msg: &KernelToRenderer) -> Result<Vec<u8>, WireError> {
    let wire = match msg {
        KernelToRenderer::Hello {
            min_version,
            max_version,
        } => {
            if min_version > max_version {
                return Err(WireError::EmptyVersionRange);
            }
            v5::LegacyKernel::Hello {
                min_version: *min_version,
                max_version: *max_version,
            }
        }
        KernelToRenderer::InitRenderer {
            process_id,
            protocol_version,
        } => v5::LegacyKernel::InitRenderer {
            process_id: process_id.raw(),
            protocol_version: *protocol_version,
        },
        KernelToRenderer::AssignSite {
            partition_id,
            site,
            capability_token,
        } => v5::LegacyKernel::AssignSite {
            partition_id: partition_id.raw(),
            scheme: site.scheme().to_owned(),
            host: site.host().to_owned(),
            capability_token: capability_token.raw(),
        },
        KernelToRenderer::CreateView {
            view,
            width,
            height,
            scale_milli,
        } => v5::LegacyKernel::CreateView {
            view: to_gview(*view)?,
            width: *width,
            height: *height,
            scale_milli: *scale_milli,
        },
        KernelToRenderer::DestroyView { view, keep_ring } => v5::LegacyKernel::DestroyView {
            view: to_gview(*view)?,
            keep_ring: *keep_ring,
        },
        KernelToRenderer::LoadDocument {
            view,
            nav,
            task,
            request,
            url,
            html,
            scroll_x,
            scroll_y,
            first_frame,
        } => v5::LegacyKernel::LoadDocument {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            task: to_gtask(*task)?,
            request: *request,
            url: url.clone(),
            html: html.as_bytes().to_vec(),
            scroll_x: *scroll_x,
            scroll_y: *scroll_y,
            first_frame: *first_frame,
        },
        KernelToRenderer::Tick {
            view,
            nav,
            task,
            request,
            now_ms,
            advance_clock_only,
        } => v5::LegacyKernel::Tick {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            task: to_gtask(*task)?,
            request: *request,
            now_ms: *now_ms,
            advance_clock_only: *advance_clock_only,
        },
        KernelToRenderer::Scroll {
            view,
            request,
            x,
            y,
        } => v5::LegacyKernel::Scroll {
            view: to_gview(*view)?,
            request: *request,
            x: *x,
            y: *y,
        },
        KernelToRenderer::Resize {
            view,
            width,
            height,
            scale_milli,
        } => v5::LegacyKernel::Resize {
            view: to_gview(*view)?,
            width: *width,
            height: *height,
            scale_milli: *scale_milli,
        },
        KernelToRenderer::Cancel { task } => v5::LegacyKernel::Cancel {
            task: to_gtask(*task)?,
        },
        KernelToRenderer::Ping { nonce } => v5::LegacyKernel::Ping { nonce: *nonce },
        KernelToRenderer::Shutdown { reason } => v5::LegacyKernel::Shutdown {
            reason: to_reason(*reason),
        },
        KernelToRenderer::Eval {
            view,
            nav,
            task,
            request,
            expr,
        } => v5::LegacyKernel::Eval {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            task: to_gtask(*task)?,
            request: *request,
            expr: expr.as_bytes().to_vec(),
        },
        KernelToRenderer::HitTest {
            view,
            nav,
            request,
            x,
            y,
        } => v5::LegacyKernel::HitTest {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            x: *x,
            y: *y,
        },
        KernelToRenderer::Focusables { view, nav, request } => v5::LegacyKernel::Focusables {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
        },
        KernelToRenderer::VisibleText { view, nav, request } => v5::LegacyKernel::VisibleText {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
        },
        KernelToRenderer::Pointer {
            view,
            nav,
            request,
            pointer,
            x,
            y,
            dx,
            dy,
            button,
            click_count,
            modifiers,
        } => v5::LegacyKernel::Pointer {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            pointer: match pointer {
                PointerKind::Down => v5::LegacyPointerKind::Down,
                PointerKind::Up => v5::LegacyPointerKind::Up,
                PointerKind::Move => v5::LegacyPointerKind::Move,
                PointerKind::Wheel => v5::LegacyPointerKind::Wheel,
            },
            x: *x,
            y: *y,
            dx: *dx,
            dy: *dy,
            button: *button,
            click_count: *click_count,
            modifiers: *modifiers,
        },
        KernelToRenderer::Key {
            view,
            nav,
            request,
            key,
            name,
            code,
            text,
            modifiers,
            repeat,
        } => v5::LegacyKernel::Key {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            key: match key {
                KeyKind::Down => v5::LegacyKeyKind::Down,
                KeyKind::Up => v5::LegacyKeyKind::Up,
            },
            name: name.clone(),
            code: code.clone(),
            text: text.clone(),
            modifiers: *modifiers,
            repeat: *repeat,
        },
        KernelToRenderer::AttachRing { view, name, bytes } => v5::LegacyKernel::AttachRing {
            view: to_gview(*view)?,
            name: name.clone(),
            bytes: *bytes,
        },
        KernelToRenderer::FrameRelease { view, frame } => v5::LegacyKernel::FrameRelease {
            view: to_gview(*view)?,
            frame: to_gseq(*frame)?,
        },
        KernelToRenderer::Ime {
            view,
            nav,
            request,
            ime,
            text,
        } => v5::LegacyKernel::Ime {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            ime: match ime {
                ImeKind::Preedit => v5::LegacyImeKind::Preedit,
                ImeKind::Commit => v5::LegacyImeKind::Commit,
                ImeKind::Cancel => v5::LegacyImeKind::Cancel,
            },
            text: text.clone(),
        },
        KernelToRenderer::Accessibility { view, nav, request } => v5::LegacyKernel::Accessibility {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
        },
        KernelToRenderer::Dom {
            view,
            nav,
            request,
            op,
        } => v5::LegacyKernel::Dom {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            op: to_dom_op(op),
        },
        KernelToRenderer::AttachFonts { bytes } => {
            if usize::try_from(*bytes).unwrap_or(usize::MAX) > MAX_FONT_SHM_BYTES {
                return Err(WireError::BlobTooLong);
            }
            v5::LegacyKernel::AttachFonts { bytes: *bytes }
        }
        KernelToRenderer::AttachLoader { view, policy } => {
            if policy.len() > v5::MAX_POLICY_BYTES {
                return Err(WireError::BlobTooLong);
            }
            v5::LegacyKernel::AttachLoader {
                view: to_gview(*view)?,
                policy: policy.clone(),
            }
        }
        KernelToRenderer::LoadDocumentShm {
            view,
            nav,
            task,
            request,
            url_bytes,
            html_bytes,
            scroll_x,
            scroll_y,
            first_frame,
        } => {
            if usize::try_from(*html_bytes).unwrap_or(usize::MAX) > MAX_BULK_BYTES {
                return Err(WireError::BlobTooLong);
            }
            v5::LegacyKernel::LoadDocumentShm {
                view: to_gview(*view)?,
                nav: gt::NavId::new(nav.raw()),
                task: to_gtask(*task)?,
                request: *request,
                url_bytes: shm_url_len(*url_bytes)?,
                html_bytes: *html_bytes,
                scroll_x: *scroll_x,
                scroll_y: *scroll_y,
                first_frame: *first_frame,
            }
        }
        KernelToRenderer::BulkCommand { bytes } => v5::LegacyKernel::BulkCommand {
            bytes: bulk_len(*bytes)?,
        },
    };
    Ok(v5::encode_legacy_kernel(&wire)?.bytes)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn decode_kernel_v5(bytes: &[u8]) -> Result<KernelToRenderer, WireError> {
    let msg = v5::decode_legacy_kernel(bytes, &[])?;
    Ok(match msg {
        v5::LegacyKernel::Hello {
            min_version,
            max_version,
        } => {
            if min_version > max_version {
                return Err(WireError::EmptyVersionRange);
            }
            KernelToRenderer::Hello {
                min_version,
                max_version,
            }
        }
        v5::LegacyKernel::InitRenderer {
            process_id,
            protocol_version,
        } => KernelToRenderer::InitRenderer {
            process_id: ProcessId::new(process_id),
            protocol_version,
        },
        v5::LegacyKernel::AssignSite {
            partition_id,
            scheme,
            host,
            capability_token,
        } => KernelToRenderer::AssignSite {
            partition_id: StoragePartitionId::new(partition_id),
            site: decode_canonical_site(&scheme, &host)?,
            capability_token: CapabilityToken::new(capability_token)
                .ok_or(WireError::InvalidDomainValue)?,
        },
        v5::LegacyKernel::CreateView {
            view,
            width,
            height,
            scale_milli,
        } => KernelToRenderer::CreateView {
            view: from_gview(view)?,
            width,
            height,
            scale_milli,
        },
        v5::LegacyKernel::DestroyView { view, keep_ring } => KernelToRenderer::DestroyView {
            view: from_gview(view)?,
            keep_ring,
        },
        v5::LegacyKernel::LoadDocument {
            view,
            nav,
            task,
            request,
            url,
            html,
            scroll_x,
            scroll_y,
            first_frame,
        } => KernelToRenderer::LoadDocument {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            task: from_gtask(task)?,
            request: req_nonzero(request)?,
            url,
            html: decode_utf8(html)?,
            scroll_x,
            scroll_y,
            first_frame,
        },
        v5::LegacyKernel::Tick {
            view,
            nav,
            task,
            request,
            now_ms,
            advance_clock_only,
        } => KernelToRenderer::Tick {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            task: from_gtask(task)?,
            request: req_nonzero(request)?,
            now_ms,
            advance_clock_only,
        },
        v5::LegacyKernel::Scroll {
            view,
            request,
            x,
            y,
        } => KernelToRenderer::Scroll {
            view: from_gview(view)?,
            request: req_nonzero(request)?,
            x,
            y,
        },
        v5::LegacyKernel::Resize {
            view,
            width,
            height,
            scale_milli,
        } => KernelToRenderer::Resize {
            view: from_gview(view)?,
            width,
            height,
            scale_milli,
        },
        v5::LegacyKernel::Cancel { task } => KernelToRenderer::Cancel {
            task: from_gtask(task)?,
        },
        v5::LegacyKernel::Ping { nonce } => KernelToRenderer::Ping { nonce },
        v5::LegacyKernel::Shutdown { reason } => KernelToRenderer::Shutdown {
            reason: from_reason(reason),
        },
        v5::LegacyKernel::Eval {
            view,
            nav,
            task,
            request,
            expr,
        } => KernelToRenderer::Eval {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            task: from_gtask(task)?,
            request: req_nonzero(request)?,
            expr: decode_utf8(expr)?,
        },
        v5::LegacyKernel::HitTest {
            view,
            nav,
            request,
            x,
            y,
        } => KernelToRenderer::HitTest {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            x,
            y,
        },
        v5::LegacyKernel::Focusables { view, nav, request } => KernelToRenderer::Focusables {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
        },
        v5::LegacyKernel::VisibleText { view, nav, request } => KernelToRenderer::VisibleText {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
        },
        v5::LegacyKernel::Pointer {
            view,
            nav,
            request,
            pointer,
            x,
            y,
            dx,
            dy,
            button,
            click_count,
            modifiers,
        } => KernelToRenderer::Pointer {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            pointer: match pointer {
                v5::LegacyPointerKind::Down => PointerKind::Down,
                v5::LegacyPointerKind::Up => PointerKind::Up,
                v5::LegacyPointerKind::Move => PointerKind::Move,
                v5::LegacyPointerKind::Wheel => PointerKind::Wheel,
            },
            x,
            y,
            dx,
            dy,
            button,
            click_count,
            modifiers,
        },
        v5::LegacyKernel::Key {
            view,
            nav,
            request,
            key,
            name,
            code,
            text,
            modifiers,
            repeat,
        } => KernelToRenderer::Key {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            key: match key {
                v5::LegacyKeyKind::Down => KeyKind::Down,
                v5::LegacyKeyKind::Up => KeyKind::Up,
            },
            name,
            code,
            text,
            modifiers,
            repeat,
        },
        v5::LegacyKernel::AttachRing { view, name, bytes } => KernelToRenderer::AttachRing {
            view: from_gview(view)?,
            name,
            bytes,
        },
        v5::LegacyKernel::FrameRelease { view, frame } => KernelToRenderer::FrameRelease {
            view: from_gview(view)?,
            frame: from_gseq(frame)?,
        },
        v5::LegacyKernel::Ime {
            view,
            nav,
            request,
            ime,
            text,
        } => KernelToRenderer::Ime {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            ime: match ime {
                v5::LegacyImeKind::Preedit => ImeKind::Preedit,
                v5::LegacyImeKind::Commit => ImeKind::Commit,
                v5::LegacyImeKind::Cancel => ImeKind::Cancel,
            },
            text,
        },
        v5::LegacyKernel::Accessibility { view, nav, request } => KernelToRenderer::Accessibility {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
        },
        v5::LegacyKernel::Dom {
            view,
            nav,
            request,
            op,
        } => KernelToRenderer::Dom {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            op: from_dom_op(op)?,
        },
        v5::LegacyKernel::AttachFonts { bytes } => {
            if usize::try_from(bytes).unwrap_or(usize::MAX) > MAX_FONT_SHM_BYTES {
                return Err(WireError::BlobTooLong);
            }
            KernelToRenderer::AttachFonts { bytes }
        }
        v5::LegacyKernel::AttachLoader { view, policy } => KernelToRenderer::AttachLoader {
            view: from_gview(view)?,
            policy,
        },
        v5::LegacyKernel::LoadDocumentShm {
            view,
            nav,
            task,
            request,
            url_bytes,
            html_bytes,
            scroll_x,
            scroll_y,
            first_frame,
        } => {
            if usize::try_from(html_bytes).unwrap_or(usize::MAX) > MAX_BULK_BYTES {
                return Err(WireError::BlobTooLong);
            }
            KernelToRenderer::LoadDocumentShm {
                view: from_gview(view)?,
                nav: NavId::new(nav.raw()),
                task: from_gtask(task)?,
                request: req_nonzero(request)?,
                url_bytes: shm_url_len(url_bytes)?,
                html_bytes,
                scroll_x,
                scroll_y,
                first_frame,
            }
        }
        v5::LegacyKernel::BulkCommand { bytes } => KernelToRenderer::BulkCommand {
            bytes: bulk_len(bytes)?,
        },
    })
}

#[allow(clippy::too_many_lines)]
pub(crate) fn encode_renderer_v5(msg: &RendererToKernel) -> Result<Vec<u8>, WireError> {
    let wire = match msg {
        RendererToKernel::HelloAck { accepted_version } => v5::LegacyRenderer::HelloAck {
            accepted_version: *accepted_version,
        },
        RendererToKernel::Reject {
            min_version,
            max_version,
        } => {
            if min_version > max_version {
                return Err(WireError::EmptyVersionRange);
            }
            v5::LegacyRenderer::Reject {
                min_version: *min_version,
                max_version: *max_version,
            }
        }
        RendererToKernel::RendererReady {
            process_id,
            sandbox_enforced,
        } => v5::LegacyRenderer::RendererReady {
            process_id: process_id.raw(),
            sandbox_enforced: *sandbox_enforced,
        },
        RendererToKernel::SiteAssigned { site } => v5::LegacyRenderer::SiteAssigned {
            scheme: site.scheme().to_owned(),
            host: site.host().to_owned(),
        },
        RendererToKernel::DocLoaded {
            view,
            nav,
            request,
            dom_mutations,
            script_errors,
            elapsed_us,
        } => v5::LegacyRenderer::DocLoaded {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            dom_mutations: *dom_mutations,
            script_errors: *script_errors,
            elapsed_us: *elapsed_us,
        },
        RendererToKernel::FrameHeader {
            view,
            nav,
            frame,
            width,
            height,
            stride,
            format,
            total_bytes,
            chunks,
            damage,
            paint_kind,
        } => v5::LegacyRenderer::FrameHeader {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            frame: to_gseq(*frame)?,
            width: *width,
            height: *height,
            stride: *stride,
            format: match format {
                PixelFormat::Rgba8 => v5::LegacyPixelFormat::Rgba8,
            },
            total_bytes: *total_bytes,
            chunks: *chunks,
            damage: v5::RawRect {
                x: damage.x,
                y: damage.y,
                width: damage.width,
                height: damage.height,
            },
            paint_kind: *paint_kind,
        },
        RendererToKernel::FrameChunk {
            view,
            frame,
            index,
            bytes,
        } => v5::LegacyRenderer::FrameChunk {
            view: to_gview(*view)?,
            frame: to_gseq(*frame)?,
            index: *index,
            bytes: bytes.clone(),
        },
        RendererToKernel::TickDone {
            view,
            nav,
            task,
            request,
            dom_mutations,
            painted,
            callbacks_ran,
            active_dom_animations,
        } => v5::LegacyRenderer::TickDone {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            task: to_gtask(*task)?,
            request: *request,
            dom_mutations: *dom_mutations,
            painted: *painted,
            callbacks_ran: *callbacks_ran,
            active_dom_animations: *active_dom_animations,
        },
        RendererToKernel::Cancelled { task, request } => v5::LegacyRenderer::Cancelled {
            task: to_gtask(*task)?,
            request: *request,
        },
        RendererToKernel::Error {
            code,
            detail,
            request,
        } => v5::LegacyRenderer::Error {
            code: to_err_code(*code),
            request: *request,
            detail: detail.clone(),
        },
        RendererToKernel::Pong { nonce } => v5::LegacyRenderer::Pong { nonce: *nonce },
        RendererToKernel::ShuttingDown { reason } => v5::LegacyRenderer::ShuttingDown {
            reason: to_reason(*reason),
        },
        RendererToKernel::EvalDone {
            view,
            nav,
            task,
            request,
            dom_mutations,
            painted,
            value,
        } => v5::LegacyRenderer::EvalDone {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            task: to_gtask(*task)?,
            request: *request,
            dom_mutations: *dom_mutations,
            painted: *painted,
            value: value.as_bytes().to_vec(),
        },
        RendererToKernel::HitTestDone {
            view,
            nav,
            request,
            found,
            tag,
            dom_id,
            handle,
            href,
            x,
            y,
            width,
            height,
        } => v5::LegacyRenderer::HitTestDone {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            found: *found,
            tag: tag.clone(),
            dom_id: dom_id.clone(),
            handle: *handle,
            href: href.clone(),
            x: *x,
            y: *y,
            width: *width,
            height: *height,
        },
        RendererToKernel::FocusablesDone {
            view,
            nav,
            request,
            stops,
        } => v5::LegacyRenderer::FocusablesDone {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            stops: stops
                .iter()
                .map(|s| v5::LegacyFocusStop {
                    id: s.id,
                    handle: s.handle,
                    label: s.label.clone(),
                })
                .collect(),
        },
        RendererToKernel::VisibleTextDone {
            view,
            nav,
            request,
            text,
        } => v5::LegacyRenderer::VisibleTextDone {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            text: text.as_bytes().to_vec(),
        },
        RendererToKernel::RingAttached { view, name, bytes } => v5::LegacyRenderer::RingAttached {
            view: to_gview(*view)?,
            name: name.clone(),
            bytes: *bytes,
        },
        RendererToKernel::RingFailed { view, detail } => v5::LegacyRenderer::RingFailed {
            view: to_gview(*view)?,
            detail: detail.clone(),
        },
        RendererToKernel::FrameReady {
            view,
            nav,
            frame,
            copied,
            damage,
        } => v5::LegacyRenderer::FrameReady {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            frame: to_gseq(*frame)?,
            copied: *copied,
            damage: damage
                .iter()
                .map(|&(x, y, width, height)| v5::RawRect {
                    x,
                    y,
                    width,
                    height,
                })
                .collect(),
        },
        RendererToKernel::InputDone {
            view,
            nav,
            request,
            changed,
            painted,
            allowed,
            hover_changed,
        } => v5::LegacyRenderer::InputDone {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            changed: *changed,
            painted: *painted,
            allowed: *allowed,
            hover_changed: *hover_changed,
        },
        RendererToKernel::AccessibilityDone {
            view,
            nav,
            request,
            nodes,
        } => v5::LegacyRenderer::AccessibilityDone {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            nodes: nodes
                .iter()
                .map(|n| v5::LegacyA11yNode {
                    id: n.id,
                    role: n.role.clone(),
                    level: n.level,
                    name: n.name.as_bytes().to_vec(),
                    description: n.description.as_bytes().to_vec(),
                    dom_id: n.dom_id.clone(),
                    handle: n.handle,
                    focused: n.focused,
                    x: n.x,
                    y: n.y,
                    width: n.width,
                    height: n.height,
                })
                .collect(),
        },
        RendererToKernel::DomDone {
            view,
            nav,
            request,
            result,
        } => v5::LegacyRenderer::DomDone {
            view: to_gview(*view)?,
            nav: gt::NavId::new(nav.raw()),
            request: *request,
            result: to_dom_result(result),
        },
        RendererToKernel::BulkBegin { request, bytes } => v5::LegacyRenderer::BulkBegin {
            request: req_nonzero(*request)?,
            bytes: bulk_len(*bytes)?,
        },
        RendererToKernel::BulkChunk { request, bytes } => v5::LegacyRenderer::BulkChunk {
            request: req_nonzero(*request)?,
            bytes: bulk_chunk(bytes)?,
        },
    };
    Ok(v5::encode_legacy_renderer(&wire)?.bytes)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn decode_renderer_v5(bytes: &[u8]) -> Result<RendererToKernel, WireError> {
    let msg = v5::decode_legacy_renderer(bytes, &[])?;
    Ok(match msg {
        v5::LegacyRenderer::HelloAck { accepted_version } => {
            RendererToKernel::HelloAck { accepted_version }
        }
        v5::LegacyRenderer::Reject {
            min_version,
            max_version,
        } => {
            if min_version > max_version {
                return Err(WireError::EmptyVersionRange);
            }
            RendererToKernel::Reject {
                min_version,
                max_version,
            }
        }
        v5::LegacyRenderer::RendererReady {
            process_id,
            sandbox_enforced,
        } => RendererToKernel::RendererReady {
            process_id: ProcessId::new(process_id),
            sandbox_enforced,
        },
        v5::LegacyRenderer::SiteAssigned { scheme, host } => RendererToKernel::SiteAssigned {
            site: decode_canonical_site(&scheme, &host)?,
        },
        v5::LegacyRenderer::DocLoaded {
            view,
            nav,
            request,
            dom_mutations,
            script_errors,
            elapsed_us,
        } => RendererToKernel::DocLoaded {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            dom_mutations,
            script_errors,
            elapsed_us,
        },
        v5::LegacyRenderer::FrameHeader {
            view,
            nav,
            frame,
            width,
            height,
            stride,
            format,
            total_bytes,
            chunks,
            damage,
            paint_kind,
        } => RendererToKernel::FrameHeader {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            frame: from_gseq(frame)?,
            width,
            height,
            stride,
            format: match format {
                v5::LegacyPixelFormat::Rgba8 => PixelFormat::Rgba8,
            },
            total_bytes,
            chunks,
            damage: DamageRect {
                x: damage.x,
                y: damage.y,
                width: damage.width,
                height: damage.height,
            },
            paint_kind,
        },
        v5::LegacyRenderer::FrameChunk {
            view,
            frame,
            index,
            bytes,
        } => RendererToKernel::FrameChunk {
            view: from_gview(view)?,
            frame: from_gseq(frame)?,
            index,
            bytes,
        },
        v5::LegacyRenderer::TickDone {
            view,
            nav,
            task,
            request,
            dom_mutations,
            painted,
            callbacks_ran,
            active_dom_animations,
        } => RendererToKernel::TickDone {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            task: from_gtask(task)?,
            request: req_nonzero(request)?,
            dom_mutations,
            painted,
            callbacks_ran,
            active_dom_animations,
        },
        v5::LegacyRenderer::Cancelled { task, request } => RendererToKernel::Cancelled {
            task: from_gtask(task)?,
            request,
        },
        v5::LegacyRenderer::Error {
            code,
            request,
            detail,
        } => RendererToKernel::Error {
            code: from_err_code(code),
            detail,
            request,
        },
        v5::LegacyRenderer::Pong { nonce } => RendererToKernel::Pong { nonce },
        v5::LegacyRenderer::ShuttingDown { reason } => RendererToKernel::ShuttingDown {
            reason: from_reason(reason),
        },
        v5::LegacyRenderer::EvalDone {
            view,
            nav,
            task,
            request,
            dom_mutations,
            painted,
            value,
        } => RendererToKernel::EvalDone {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            task: from_gtask(task)?,
            request: req_nonzero(request)?,
            dom_mutations,
            painted,
            value: decode_utf8(value)?,
        },
        v5::LegacyRenderer::HitTestDone {
            view,
            nav,
            request,
            found,
            tag,
            dom_id,
            handle,
            href,
            x,
            y,
            width,
            height,
        } => RendererToKernel::HitTestDone {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            found,
            tag,
            dom_id,
            handle,
            href,
            x,
            y,
            width,
            height,
        },
        v5::LegacyRenderer::FocusablesDone {
            view,
            nav,
            request,
            stops,
        } => RendererToKernel::FocusablesDone {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            stops: stops
                .into_iter()
                .map(|s| FocusStop {
                    id: s.id,
                    handle: s.handle,
                    label: s.label,
                })
                .collect(),
        },
        v5::LegacyRenderer::VisibleTextDone {
            view,
            nav,
            request,
            text,
        } => RendererToKernel::VisibleTextDone {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            text: decode_utf8(text)?,
        },
        v5::LegacyRenderer::RingAttached { view, name, bytes } => RendererToKernel::RingAttached {
            view: from_gview(view)?,
            name,
            bytes,
        },
        v5::LegacyRenderer::RingFailed { view, detail } => RendererToKernel::RingFailed {
            view: from_gview(view)?,
            detail,
        },
        v5::LegacyRenderer::FrameReady {
            view,
            nav,
            frame,
            copied,
            damage,
        } => RendererToKernel::FrameReady {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            frame: from_gseq(frame)?,
            copied,
            damage: damage
                .into_iter()
                .map(|r| (r.x, r.y, r.width, r.height))
                .collect(),
        },
        v5::LegacyRenderer::InputDone {
            view,
            nav,
            request,
            changed,
            painted,
            allowed,
            hover_changed,
        } => RendererToKernel::InputDone {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            changed,
            painted,
            allowed,
            hover_changed,
        },
        v5::LegacyRenderer::AccessibilityDone {
            view,
            nav,
            request,
            nodes,
        } => {
            let mut decoded_nodes = Vec::with_capacity(nodes.len());
            for n in nodes {
                decoded_nodes.push(A11yNode {
                    id: n.id,
                    role: n.role,
                    level: n.level,
                    name: decode_utf8(n.name)?,
                    description: decode_utf8(n.description)?,
                    dom_id: n.dom_id,
                    handle: n.handle,
                    focused: n.focused,
                    x: n.x,
                    y: n.y,
                    width: n.width,
                    height: n.height,
                });
            }
            RendererToKernel::AccessibilityDone {
                view: from_gview(view)?,
                nav: NavId::new(nav.raw()),
                request: req_nonzero(request)?,
                nodes: decoded_nodes,
            }
        }
        v5::LegacyRenderer::DomDone {
            view,
            nav,
            request,
            result,
        } => RendererToKernel::DomDone {
            view: from_gview(view)?,
            nav: NavId::new(nav.raw()),
            request: req_nonzero(request)?,
            result: from_dom_result(result)?,
        },
        v5::LegacyRenderer::BulkBegin { request, bytes } => RendererToKernel::BulkBegin {
            request: req_nonzero(request)?,
            bytes: bulk_len(bytes)?,
        },
        v5::LegacyRenderer::BulkChunk { request, bytes } => RendererToKernel::BulkChunk {
            request: req_nonzero(request)?,
            bytes: bulk_chunk(&bytes)?,
        },
    })
}

pub(crate) fn encode_kernel_v1(msg: &KernelToRenderer) -> Result<Vec<u8>, WireError> {
    let wire = match msg {
        KernelToRenderer::InitRenderer {
            process_id,
            protocol_version,
        } => v1::LegacyV1Kernel::InitRenderer {
            process_id: process_id.raw(),
            protocol_version: *protocol_version,
        },
        KernelToRenderer::AssignSite {
            partition_id,
            site,
            capability_token,
        } => v1::LegacyV1Kernel::AssignSite {
            partition_id: partition_id.raw(),
            scheme: site.scheme().to_owned(),
            host: site.host().to_owned(),
            capability_token: capability_token.raw(),
        },
        KernelToRenderer::Ping { nonce } => v1::LegacyV1Kernel::Ping { nonce: *nonce },
        KernelToRenderer::Shutdown { .. } => v1::LegacyV1Kernel::Shutdown {},
        _ => return Err(WireError::UnknownTag(0)),
    };
    Ok(v1::encode_legacy_v1_kernel(&wire)?.bytes)
}

pub(crate) fn decode_kernel_v1(bytes: &[u8]) -> Result<KernelToRenderer, WireError> {
    let msg = v1::decode_legacy_v1_kernel(bytes, &[])?;
    Ok(match msg {
        v1::LegacyV1Kernel::InitRenderer {
            process_id,
            protocol_version,
        } => KernelToRenderer::InitRenderer {
            process_id: ProcessId::new(process_id),
            protocol_version,
        },
        v1::LegacyV1Kernel::AssignSite {
            partition_id,
            scheme,
            host,
            capability_token,
        } => KernelToRenderer::AssignSite {
            partition_id: StoragePartitionId::new(partition_id),
            site: decode_canonical_site(&scheme, &host)?,
            capability_token: CapabilityToken::new(capability_token)
                .ok_or(WireError::InvalidDomainValue)?,
        },
        v1::LegacyV1Kernel::Ping { nonce } => KernelToRenderer::Ping { nonce },
        v1::LegacyV1Kernel::Shutdown {} => KernelToRenderer::Shutdown {
            reason: ShutdownReason::Clean,
        },
    })
}

pub(crate) fn encode_renderer_v1(msg: &RendererToKernel) -> Result<Vec<u8>, WireError> {
    let wire = match msg {
        RendererToKernel::RendererReady {
            process_id,
            sandbox_enforced,
        } => v1::LegacyV1Renderer::RendererReady {
            process_id: process_id.raw(),
            sandbox_enforced: *sandbox_enforced,
        },
        RendererToKernel::SiteAssigned { site } => v1::LegacyV1Renderer::SiteAssigned {
            scheme: site.scheme().to_owned(),
            host: site.host().to_owned(),
        },
        RendererToKernel::Pong { nonce } => v1::LegacyV1Renderer::Pong { nonce: *nonce },
        RendererToKernel::ShuttingDown { .. } => v1::LegacyV1Renderer::ShuttingDown {},
        _ => return Err(WireError::UnknownTag(0)),
    };
    Ok(v1::encode_legacy_v1_renderer(&wire)?.bytes)
}

pub(crate) fn decode_renderer_v1(bytes: &[u8]) -> Result<RendererToKernel, WireError> {
    let msg = v1::decode_legacy_v1_renderer(bytes, &[])?;
    Ok(match msg {
        v1::LegacyV1Renderer::RendererReady {
            process_id,
            sandbox_enforced,
        } => RendererToKernel::RendererReady {
            process_id: ProcessId::new(process_id),
            sandbox_enforced,
        },
        v1::LegacyV1Renderer::SiteAssigned { scheme, host } => RendererToKernel::SiteAssigned {
            site: decode_canonical_site(&scheme, &host)?,
        },
        v1::LegacyV1Renderer::Pong { nonce } => RendererToKernel::Pong { nonce },
        v1::LegacyV1Renderer::ShuttingDown {} => RendererToKernel::ShuttingDown {
            reason: ShutdownReason::Clean,
        },
    })
}
