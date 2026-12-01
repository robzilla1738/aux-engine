//! Algebraic rewrites. Each rule is semantics-preserving on wrapping `u64` math.
//!
//! Spectre masks are opaque: these rules never match `SpectreMask` or `CheckedIndex`,
//! so saturation cannot delete a speculation barrier. Float add, subtract,
//! multiply, division, and remainder are also opaque. Folding them would delete the
//! `fadd`/`fsub`/`fmul`/`fdiv`/`frem` the baseline JIT has to publish, and integer
//! identities are not valid on IEEE-754 values.

use crate::egraph::{ClassId, EGraph, Op};
use crate::error::CodegenError;
use crate::ir::Opcode;

const FUEL: u32 = 16;

#[derive(Clone, Copy)]
enum Action {
    Union(ClassId, ClassId),
    Fold {
        class: ClassId,
        value: i64,
    },
    Reassoc {
        class: ClassId,
        other: ClassId,
        value: i64,
    },
}

/// Runs identity, constant-fold, and constant-reassociation rules to a fixpoint.
pub(crate) fn saturate(graph: &mut EGraph) -> Result<(), CodegenError> {
    for _ in 0..FUEL {
        let actions = collect(graph)?;
        if actions.is_empty() {
            return Ok(());
        }
        let mut changed = false;
        for action in actions {
            changed |= apply(graph, action)?;
        }
        if !changed {
            return Ok(());
        }
        graph.rebuild()?;
    }
    Ok(())
}

fn collect(graph: &EGraph) -> Result<Vec<Action>, CodegenError> {
    let snapshot: Vec<_> = graph.nodes().collect();
    let mut actions = Vec::new();
    for (op, left, right, class) in snapshot {
        let Some(opcode) = binary_op(op) else {
            continue;
        };
        let Some(left) = left else {
            return Err(CodegenError::BadArity { op: "rewrite" });
        };
        let Some(right) = right else {
            return Err(CodegenError::BadArity { op: "rewrite" });
        };
        let left_root = graph.root(left)?;
        let right_root = graph.root(right)?;
        let left_const = graph.class_const(left_root)?;
        let right_const = graph.class_const(right_root)?;
        if let (Some(lhs), Some(rhs)) = (left_const, right_const) {
            actions.push(Action::Fold {
                class,
                value: opcode
                    .apply(lhs.cast_unsigned(), rhs.cast_unsigned())
                    .cast_signed(),
            });
            continue;
        }
        identity(
            op,
            class,
            left_root,
            right_root,
            left_const,
            right_const,
            &mut actions,
        );
        if op == Op::Add {
            reassoc(
                graph,
                class,
                left_root,
                right_root,
                left_const,
                right_const,
                &mut actions,
            )?;
        }
    }
    Ok(actions)
}

fn identity(
    op: Op,
    class: ClassId,
    left: ClassId,
    right: ClassId,
    left_const: Option<i64>,
    right_const: Option<i64>,
    actions: &mut Vec<Action>,
) {
    let left_zero = left_const == Some(0);
    let right_zero = right_const == Some(0);
    let same = left == right;
    // `0 + x` must join `x` before the right-zero rule joins the zero.
    if matches!(op, Op::Add | Op::Or | Op::Xor) && left_zero {
        actions.push(Action::Union(class, right));
        return;
    }
    if matches!(op, Op::Add | Op::Or | Op::Xor | Op::Sub | Op::Shl | Op::Shr) && right_zero {
        actions.push(Action::Union(class, left));
        return;
    }
    let fold_zero = (matches!(op, Op::Sub | Op::Xor) && same)
        || (matches!(op, Op::Mul | Op::And) && (left_zero || right_zero));
    if fold_zero {
        actions.push(Action::Fold { class, value: 0 });
        return;
    }
    if op == Op::Mul && left_const == Some(1) {
        actions.push(Action::Union(class, right));
        return;
    }
    if op == Op::Mul && right_const == Some(1) {
        actions.push(Action::Union(class, left));
        return;
    }
    if matches!(op, Op::And | Op::Or) && same {
        actions.push(Action::Union(class, left));
    }
}

fn reassoc(
    graph: &EGraph,
    class: ClassId,
    left: ClassId,
    right: ClassId,
    left_const: Option<i64>,
    right_const: Option<i64>,
    actions: &mut Vec<Action>,
) -> Result<(), CodegenError> {
    if let Some(outer) = right_const
        && let Some((other, inner)) = add_with_const(graph, left)?
    {
        actions.push(Action::Reassoc {
            class,
            other,
            value: outer.wrapping_add(inner),
        });
    }
    if let Some(outer) = left_const
        && let Some((other, inner)) = add_with_const(graph, right)?
    {
        actions.push(Action::Reassoc {
            class,
            other,
            value: outer.wrapping_add(inner),
        });
    }
    Ok(())
}

fn add_with_const(graph: &EGraph, class: ClassId) -> Result<Option<(ClassId, i64)>, CodegenError> {
    let root = graph.root(class)?;
    let snapshot: Vec<_> = graph.nodes().collect();
    for (op, left, right, node_class) in snapshot {
        if op != Op::Add || graph.root(node_class)? != root {
            continue;
        }
        let Some(left) = left else { continue };
        let Some(right) = right else { continue };
        let left = graph.root(left)?;
        let right = graph.root(right)?;
        let left_const = graph.class_const(left)?;
        let right_const = graph.class_const(right)?;
        match (left_const, right_const) {
            (Some(value), None) => return Ok(Some((right, value))),
            (None, Some(value)) => return Ok(Some((left, value))),
            _ => {}
        }
    }
    Ok(None)
}

fn apply(graph: &mut EGraph, action: Action) -> Result<bool, CodegenError> {
    match action {
        Action::Union(left, right) => graph.union(left, right),
        Action::Fold { class, value } => {
            let folded = graph.leaf(Op::Const(value))?;
            graph.union(class, folded)
        }
        Action::Reassoc {
            class,
            other,
            value,
        } => {
            let constant = graph.leaf(Op::Const(value))?;
            let sum = graph.bin(Op::Add, other, constant)?;
            graph.union(class, sum)
        }
    }
}

fn binary_op(op: Op) -> Option<Opcode> {
    match op {
        Op::Add => Some(Opcode::Add),
        Op::Sub => Some(Opcode::Sub),
        Op::Mul => Some(Opcode::Mul),
        Op::And => Some(Opcode::And),
        Op::Or => Some(Opcode::Or),
        Op::Xor => Some(Opcode::Xor),
        Op::Shl => Some(Opcode::Shl),
        Op::Shr => Some(Opcode::Shr),
        Op::Arg(_)
        | Op::Const(_)
        | Op::CheckedIndex
        | Op::SpectreMask
        | Op::FAdd
        | Op::FSub
        | Op::FMul
        | Op::FDiv
        | Op::FRem
        | Op::FloatToInt => None,
    }
}
