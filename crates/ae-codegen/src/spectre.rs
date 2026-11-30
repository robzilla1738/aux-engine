//! Speculative bounds-check masking.
//!
//! Every `CheckedIndex` is unioned with a `SpectreMask` node. Extraction will
//! not select the original check once that node exists, and ISLE lowers the mask
//! to a branchless `cmp`/`csel` plus an ARM64 `csdb` barrier.
//!
//! Spec: SPEC.md §4 (speculative bounds-check masking).

use crate::egraph::{EGraph, Op};
use crate::error::CodegenError;

/// Rewrites every bounds-checked index into the hardened mask operator.
pub(crate) fn mask_bounds_checks(graph: &mut EGraph) -> Result<(), CodegenError> {
    let mut pending = Vec::new();
    for (op, left, right, class) in graph.nodes() {
        if op != Op::CheckedIndex {
            continue;
        }
        let Some(left) = left else {
            return Err(CodegenError::BadArity {
                op: "checked_index",
            });
        };
        let Some(right) = right else {
            return Err(CodegenError::BadArity {
                op: "checked_index",
            });
        };
        pending.push((class, left, right));
    }
    for (class, left, right) in pending {
        let masked = graph.bin(Op::SpectreMask, left, right)?;
        let _ = graph.union(class, masked)?;
    }
    graph.rebuild()
}
