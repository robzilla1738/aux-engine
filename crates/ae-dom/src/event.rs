//! Event path, retargeting, and capture/bubble dispatch.
//!
//! Spec: WHATWG DOM §2.9 (dispatch), §4.8 (`ShadowRoot` get the parent),
//! retargeting against a shadow tree. Slot assignment and the browsing-context
//! `Window` parent are absent. Legacy webkit animation aliases are absent because
//! events dispatched here are not trusted.

use ae_base::NodeSlot;

use crate::document::{Document, NodeKind};
use crate::error::DomError;
use crate::types::{
    DispatchOutcome, DispatchRecord, EventInit, EventPhase, ListenerEffect, ListenerOptions,
};

/// One registered listener. `removed` is a flag bit so removal during dispatch is visible
/// on the target's list, which inner invoke snapshots by index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listener {
    type_name: String,
    flags: u8,
    effect: ListenerEffect,
}

const CAPTURE: u8 = 1;
const ONCE: u8 = 2;
const PASSIVE: u8 = 4;
const REMOVED: u8 = 8;

struct PathItem {
    invocation: NodeSlot,
    adjusted: Option<NodeSlot>,
}

struct Flags {
    stop: bool,
    stop_immediate: bool,
    canceled: bool,
}

/// Which listener list a path step consults. Distinct from [`EventPhase`]: a
/// shadow-adjusted target is `AT_TARGET` in both the capturing and bubbling loops.
enum ListenerPhase {
    Capturing,
    Bubbling,
}

struct Invoke<'a> {
    path: &'a [PathItem],
    index: usize,
    type_name: &'a str,
    listener_phase: ListenerPhase,
    phase: EventPhase,
    init: EventInit,
}

impl Document {
    /// Registers a listener on `node`.
    ///
    /// Spec: WHATWG DOM §2.7, add an event listener. No `AbortSignal`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn add_listener(
        &mut self,
        node: NodeSlot,
        type_name: &str,
        options: ListenerOptions,
    ) -> Result<(), DomError> {
        let index = self.must(node)?;
        let mut flags = 0;
        if options.capture {
            flags |= CAPTURE;
        }
        if options.once {
            flags |= ONCE;
        }
        if options.passive {
            flags |= PASSIVE;
        }
        self.listeners[index].push(Listener {
            type_name: type_name.to_owned(),
            flags,
            effect: options.effect,
        });
        Ok(())
    }

    /// Retargets `object` against `against`.
    ///
    /// Spec: WHATWG DOM, retargeting.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when either slot is stale or a shadow root has no host.
    pub fn retarget(&self, object: NodeSlot, against: NodeSlot) -> Result<NodeSlot, DomError> {
        self.must(object)?;
        self.must(against)?;
        let mut current = object;
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let root = self.tree_root(current)?;
            let root_index = self.must(root)?;
            if self.columns.kind[root_index] != NodeKind::ShadowRoot {
                return Ok(current);
            }
            if self.shadow_chain_contains(root, against)? {
                return Ok(current);
            }
            current = self.columns.host[root_index].ok_or(DomError::InvalidNode)?;
            self.must(current)?;
        }
        Err(DomError::InvalidNode)
    }

    /// Dispatches `type_name` at `target`.
    ///
    /// Spec: WHATWG DOM §2.9. The trace lists listeners whose effect is
    /// [`ListenerEffect::Record`]. `stopPropagation` still ends later targets.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when `target` is stale.
    pub fn dispatch(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        init: EventInit,
    ) -> Result<DispatchOutcome, DomError> {
        self.must(target)?;
        let path = self.build_path(target, init.composed)?;
        let mut flags = Flags {
            stop: false,
            stop_immediate: false,
            canceled: false,
        };
        let mut trace = Vec::new();
        for index in (0..path.len()).rev() {
            let phase = if path[index].adjusted.is_some() {
                EventPhase::AtTarget
            } else {
                EventPhase::Capture
            };
            self.invoke(
                &Invoke {
                    path: &path,
                    index,
                    type_name,
                    listener_phase: ListenerPhase::Capturing,
                    phase,
                    init,
                },
                &mut flags,
                &mut trace,
            )?;
        }
        for index in 0..path.len() {
            if path[index].adjusted.is_none() && !init.bubbles {
                continue;
            }
            let phase = if path[index].adjusted.is_some() {
                EventPhase::AtTarget
            } else {
                EventPhase::Bubble
            };
            self.invoke(
                &Invoke {
                    path: &path,
                    index,
                    type_name,
                    listener_phase: ListenerPhase::Bubbling,
                    phase,
                    init,
                },
                &mut flags,
                &mut trace,
            )?;
        }
        Ok(DispatchOutcome {
            trace,
            default_prevented: flags.canceled,
        })
    }

    fn build_path(&self, target: NodeSlot, composed: bool) -> Result<Vec<PathItem>, DomError> {
        let original = target;
        let mut current_target = target;
        let mut path = vec![PathItem {
            invocation: target,
            adjusted: Some(target),
        }];
        let mut parent = self.event_parent(target, composed, original)?;
        let limit = self.columns.kind.len().saturating_add(1);
        let mut steps = 0;
        while let Some(parent_node) = parent {
            steps += 1;
            if steps > limit {
                return Err(DomError::InvalidNode);
            }
            let root = self.tree_root(current_target)?;
            if self.shadow_chain_contains(root, parent_node)? {
                path.push(PathItem {
                    invocation: parent_node,
                    adjusted: None,
                });
            } else {
                current_target = parent_node;
                path.push(PathItem {
                    invocation: parent_node,
                    adjusted: Some(current_target),
                });
            }
            parent = self.event_parent(parent_node, composed, original)?;
        }
        Ok(path)
    }

    /// Spec: WHATWG DOM, get the parent. A node returns its parent. A document returns
    /// null. A shadow root returns null when `composed` is unset and this root is the
    /// tree root of the original target; otherwise it returns its host.
    fn event_parent(
        &self,
        node: NodeSlot,
        composed: bool,
        original: NodeSlot,
    ) -> Result<Option<NodeSlot>, DomError> {
        let index = self.must(node)?;
        match self.columns.kind[index] {
            NodeKind::Document => Ok(None),
            NodeKind::ShadowRoot => {
                let target_root = self.tree_root(original)?;
                if !composed && target_root == node {
                    Ok(None)
                } else {
                    Ok(Some(self.columns.host[index].ok_or(DomError::InvalidNode)?))
                }
            }
            NodeKind::Element
            | NodeKind::Text
            | NodeKind::ProcessingInstruction
            | NodeKind::Comment
            | NodeKind::DocumentType
            | NodeKind::DocumentFragment
            | NodeKind::Vacant => Ok(self.columns.parent[index]),
        }
    }

    fn invoke(
        &mut self,
        call: &Invoke<'_>,
        flags: &mut Flags,
        trace: &mut Vec<DispatchRecord>,
    ) -> Result<(), DomError> {
        if flags.stop {
            return Ok(());
        }
        let current = call.path[call.index].invocation;
        let target = adjusted_target(call.path, call.index).ok_or(DomError::InvalidNode)?;
        let current_index = self.must(current)?;
        let snapshot = self.listeners[current_index].len();
        #[allow(clippy::needless_range_loop)]
        for listener_index in 0..snapshot {
            let listener = &self.listeners[current_index][listener_index];
            if listener.flags & REMOVED != 0 || listener.type_name != call.type_name {
                continue;
            }
            let capture = listener.flags & CAPTURE != 0;
            if matches!(call.listener_phase, ListenerPhase::Capturing) && !capture {
                continue;
            }
            if matches!(call.listener_phase, ListenerPhase::Bubbling) && capture {
                continue;
            }
            let once = listener.flags & ONCE != 0;
            let passive = listener.flags & PASSIVE != 0;
            let effect = listener.effect;
            if once {
                self.listeners[current_index][listener_index].flags |= REMOVED;
            }
            match effect {
                ListenerEffect::Record => trace.push(DispatchRecord {
                    current_target: current,
                    target,
                    phase: call.phase,
                }),
                ListenerEffect::StopPropagation => flags.stop = true,
                ListenerEffect::StopImmediatePropagation => {
                    flags.stop = true;
                    flags.stop_immediate = true;
                }
                ListenerEffect::PreventDefault => {
                    if !passive && call.init.cancelable {
                        flags.canceled = true;
                    }
                }
            }
            if flags.stop_immediate {
                break;
            }
        }
        Ok(())
    }
}

fn adjusted_target(path: &[PathItem], mut index: usize) -> Option<NodeSlot> {
    loop {
        if let Some(target) = path.get(index).and_then(|item| item.adjusted) {
            return Some(target);
        }
        index = index.checked_sub(1)?;
    }
}
