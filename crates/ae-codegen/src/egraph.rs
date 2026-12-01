//! Equality-saturation e-graph.
//!
//! Nodes are operators over e-class ids. `union` merges classes and `rebuild`
//! restores the congruence invariant: identical operators with equivalent
//! children live in one class. Extraction is cost-based and refuses to pick a
//! bounds check that the Spectre pass has not hardened.

use std::collections::{HashMap, HashSet};

use crate::error::CodegenError;
use crate::ir::{Function, InstKind, Opcode, Value};
use crate::program::{Scheduled, VInst, VOp, VReg};

const NODE_LIMIT: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ClassId(u32);

impl ClassId {
    fn index(self) -> usize {
        usize::try_from(self.0).unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Op {
    Arg(u8),
    Const(i64),
    Add,
    Sub,
    Mul,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    FAdd,
    FSub,
    FMul,
    FDiv,
    FRem,
    CheckedIndex,
    SpectreMask,
    FloatToInt,
}

impl Op {
    pub(crate) const fn from_opcode(op: Opcode) -> Self {
        match op {
            Opcode::Add => Self::Add,
            Opcode::Sub => Self::Sub,
            Opcode::Mul => Self::Mul,
            Opcode::And => Self::And,
            Opcode::Or => Self::Or,
            Opcode::Xor => Self::Xor,
            Opcode::Shl => Self::Shl,
            Opcode::Shr => Self::Shr,
            Opcode::FAdd => Self::FAdd,
            Opcode::FSub => Self::FSub,
            Opcode::FMul => Self::FMul,
            Opcode::FDiv => Self::FDiv,
            Opcode::FRem => Self::FRem,
        }
    }

    const fn binary(self) -> Option<Opcode> {
        match self {
            Self::Add => Some(Opcode::Add),
            Self::Sub => Some(Opcode::Sub),
            Self::Mul => Some(Opcode::Mul),
            Self::And => Some(Opcode::And),
            Self::Or => Some(Opcode::Or),
            Self::Xor => Some(Opcode::Xor),
            Self::Shl => Some(Opcode::Shl),
            Self::Shr => Some(Opcode::Shr),
            Self::FAdd => Some(Opcode::FAdd),
            Self::FSub => Some(Opcode::FSub),
            Self::FMul => Some(Opcode::FMul),
            Self::FDiv => Some(Opcode::FDiv),
            Self::FRem => Some(Opcode::FRem),
            Self::Arg(_)
            | Self::Const(_)
            | Self::CheckedIndex
            | Self::SpectreMask
            | Self::FloatToInt => None,
        }
    }

    const fn rank(self) -> u8 {
        match self {
            Self::Arg(_) => 0,
            Self::Const(_) => 1,
            Self::SpectreMask => 2,
            Self::CheckedIndex => 4,
            Self::Add
            | Self::Sub
            | Self::Mul
            | Self::And
            | Self::Or
            | Self::Xor
            | Self::Shl
            | Self::Shr
            | Self::FAdd
            | Self::FSub
            | Self::FMul
            | Self::FDiv
            | Self::FRem
            | Self::FloatToInt => 3,
        }
    }

    const fn base_cost(self) -> u32 {
        match self {
            Self::Arg(_) => 0,
            Self::SpectreMask => 4,
            Self::CheckedIndex => u32::MAX / 4,
            Self::Const(_)
            | Self::Add
            | Self::Sub
            | Self::Mul
            | Self::And
            | Self::Or
            | Self::Xor
            | Self::Shl
            | Self::Shr
            | Self::FAdd
            | Self::FSub
            | Self::FMul
            | Self::FDiv
            | Self::FRem
            | Self::FloatToInt => 1,
        }
    }
}

#[derive(Clone, Debug)]
struct Node {
    op: Op,
    left: Option<ClassId>,
    right: Option<ClassId>,
    class: ClassId,
}

#[derive(Clone, Debug)]
pub(crate) struct EGraph {
    nodes: Vec<Node>,
    parent: Vec<ClassId>,
    rank: Vec<u8>,
}

impl EGraph {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            parent: Vec::new(),
            rank: Vec::new(),
        }
    }

    pub(crate) fn leaf(&mut self, op: Op) -> Result<ClassId, CodegenError> {
        self.intern(op, None, None)
    }

    pub(crate) fn bin(
        &mut self,
        op: Op,
        left: ClassId,
        right: ClassId,
    ) -> Result<ClassId, CodegenError> {
        self.intern(op, Some(left), Some(right))
    }

    pub(crate) fn one(&mut self, op: Op, arg: ClassId) -> Result<ClassId, CodegenError> {
        self.intern(op, Some(arg), None)
    }

    pub(crate) fn union(&mut self, left: ClassId, right: ClassId) -> Result<bool, CodegenError> {
        let mut left = self.find(left)?;
        let mut right = self.find(right)?;
        if left == right {
            return Ok(false);
        }
        let left_rank = self.rank(left)?;
        let right_rank = self.rank(right)?;
        if left_rank < right_rank {
            std::mem::swap(&mut left, &mut right);
        }
        self.set_parent(right, left)?;
        if left_rank == right_rank {
            self.set_rank(left, left_rank.saturating_add(1))?;
        }
        Ok(true)
    }

    pub(crate) fn find(&mut self, id: ClassId) -> Result<ClassId, CodegenError> {
        let root = self.root(id)?;
        let mut cursor = id;
        let mut hops = 0usize;
        while cursor != root && hops <= self.parent.len() {
            let next = self.parent_of(cursor)?;
            self.set_parent(cursor, root)?;
            cursor = next;
            hops = hops.saturating_add(1);
        }
        Ok(root)
    }

    pub(crate) fn root(&self, id: ClassId) -> Result<ClassId, CodegenError> {
        let mut cursor = id;
        let mut hops = 0usize;
        loop {
            let parent = self.parent_of(cursor)?;
            if parent == cursor {
                return Ok(cursor);
            }
            cursor = parent;
            hops = hops.saturating_add(1);
            if hops > self.parent.len() {
                return Err(CodegenError::EgraphLimit);
            }
        }
    }

    pub(crate) fn rebuild(&mut self) -> Result<(), CodegenError> {
        let limit = self.nodes.len().saturating_add(1);
        for _ in 0..limit {
            if !self.merge_congruent()? {
                self.compress_all()?;
                return Ok(());
            }
        }
        Err(CodegenError::EgraphLimit)
    }

    pub(crate) fn class_const(&self, id: ClassId) -> Result<Option<i64>, CodegenError> {
        let root = self.root(id)?;
        let mut found = None;
        for index in 0..self.nodes.len() {
            let op = self.nodes[index].op;
            let class = self.nodes[index].class;
            if self.root(class)? != root {
                continue;
            }
            if let Op::Const(value) = op {
                if let Some(previous) = found
                    && previous != value
                {
                    return Err(CodegenError::Internal(
                        "inconsistent constants in one e-class",
                    ));
                }
                found = Some(value);
            }
        }
        Ok(found)
    }

    pub(crate) fn nodes(
        &self,
    ) -> impl Iterator<Item = (Op, Option<ClassId>, Option<ClassId>, ClassId)> + '_ {
        self.nodes
            .iter()
            .map(|node| (node.op, node.left, node.right, node.class))
    }

    fn intern(
        &mut self,
        op: Op,
        left: Option<ClassId>,
        right: Option<ClassId>,
    ) -> Result<ClassId, CodegenError> {
        let left = match left {
            Some(class) => Some(self.find(class)?),
            None => None,
        };
        let right = match right {
            Some(class) => Some(self.find(class)?),
            None => None,
        };
        let len = self.nodes.len();
        for index in 0..len {
            if self.nodes[index].op != op {
                continue;
            }
            let node_left = self.nodes[index].left;
            let node_right = self.nodes[index].right;
            let canonical_left = match node_left {
                Some(class) => Some(self.root(class)?),
                None => None,
            };
            let canonical_right = match node_right {
                Some(class) => Some(self.root(class)?),
                None => None,
            };
            if canonical_left == left && canonical_right == right {
                let class = self.nodes[index].class;
                return self.find(class);
            }
        }
        if self.nodes.len() >= NODE_LIMIT {
            return Err(CodegenError::TooManyValues);
        }
        let class = self.new_class()?;
        self.nodes.push(Node {
            op,
            left,
            right,
            class,
        });
        Ok(class)
    }

    fn merge_congruent(&mut self) -> Result<bool, CodegenError> {
        let mut groups: HashMap<(Op, Option<ClassId>, Option<ClassId>), ClassId> = HashMap::new();
        let mut merged = false;
        let len = self.nodes.len();
        for index in 0..len {
            let op = self.nodes[index].op;
            let left = self.nodes[index].left;
            let right = self.nodes[index].right;
            let class = self.nodes[index].class;
            let left = match left {
                Some(child) => Some(self.find(child)?),
                None => None,
            };
            let right = match right {
                Some(child) => Some(self.find(child)?),
                None => None,
            };
            let class = self.find(class)?;
            let key = (op, left, right);
            if let Some(other) = groups.get(&key).copied() {
                if self.union(class, other)? {
                    merged = true;
                }
            } else {
                groups.insert(key, class);
            }
        }
        Ok(merged)
    }

    fn compress_all(&mut self) -> Result<(), CodegenError> {
        let len = self.parent.len();
        for index in 0..len {
            let Some(raw) = u32::try_from(index).ok() else {
                break;
            };
            let _ = self.find(ClassId(raw))?;
        }
        Ok(())
    }

    fn new_class(&mut self) -> Result<ClassId, CodegenError> {
        let raw = u32::try_from(self.parent.len()).map_err(|_| CodegenError::TooManyValues)?;
        let id = ClassId(raw);
        self.parent.push(id);
        self.rank.push(0);
        Ok(id)
    }

    fn parent_of(&self, id: ClassId) -> Result<ClassId, CodegenError> {
        self.parent
            .get(id.index())
            .copied()
            .ok_or(CodegenError::Internal("e-class parent"))
    }

    fn set_parent(&mut self, id: ClassId, parent: ClassId) -> Result<(), CodegenError> {
        let slot = self
            .parent
            .get_mut(id.index())
            .ok_or(CodegenError::Internal("e-class parent"))?;
        *slot = parent;
        Ok(())
    }

    fn rank(&self, id: ClassId) -> Result<u8, CodegenError> {
        self.rank
            .get(id.index())
            .copied()
            .ok_or(CodegenError::Internal("e-class rank"))
    }

    fn set_rank(&mut self, id: ClassId, rank: u8) -> Result<(), CodegenError> {
        let slot = self
            .rank
            .get_mut(id.index())
            .ok_or(CodegenError::Internal("e-class rank"))?;
        *slot = rank;
        Ok(())
    }
}

/// Builds an e-graph whose return class is the function's return value.
pub(crate) fn build(func: &Function) -> Result<(EGraph, ClassId), CodegenError> {
    let mut graph = EGraph::new();
    let mut args = [None; 8];
    for index in 0..func.arg_count() {
        args[usize::from(index)] = Some(graph.leaf(Op::Arg(index))?);
    }
    let mut defined = Vec::with_capacity(func.insts().len());
    for inst in func.insts() {
        let class = match inst.kind {
            InstKind::Const => graph.leaf(Op::Const(inst.immediate))?,
            InstKind::Binary(op) => {
                let left = class_of(&args, &defined, inst.left)?;
                let right = class_of(&args, &defined, inst.right)?;
                graph.bin(Op::from_opcode(op), left, right)?
            }
            InstKind::CheckedIndex => {
                let left = class_of(&args, &defined, inst.left)?;
                let right = class_of(&args, &defined, inst.right)?;
                graph.bin(Op::CheckedIndex, left, right)?
            }
            InstKind::FloatToInt => {
                let arg = class_of(&args, &defined, inst.left)?;
                graph.one(Op::FloatToInt, arg)?
            }
        };
        defined.push(class);
    }
    let ret = func.return_value().ok_or(CodegenError::MissingReturn)?;
    let class = value_class(&args, &defined, ret)?;
    Ok((graph, class))
}

fn class_of(
    args: &[Option<ClassId>],
    defined: &[ClassId],
    value: Option<Value>,
) -> Result<ClassId, CodegenError> {
    let Some(value) = value else {
        return Err(CodegenError::BadArity { op: "e-graph" });
    };
    value_class(args, defined, value)
}

fn value_class(
    args: &[Option<ClassId>],
    defined: &[ClassId],
    value: Value,
) -> Result<ClassId, CodegenError> {
    if let Some(index) = value.argument_index() {
        return args
            .get(usize::from(index))
            .copied()
            .flatten()
            .ok_or(CodegenError::UnknownArgument { index, count: 0 });
    }
    let Some(raw) = value.instruction_index() else {
        return Err(CodegenError::BadValue { raw: value.raw() });
    };
    let index = usize::try_from(raw).map_err(|_| CodegenError::BadValue { raw: value.raw() })?;
    defined
        .get(index)
        .copied()
        .ok_or(CodegenError::BadValue { raw: value.raw() })
}

#[derive(Clone, Copy)]
struct Choice {
    cost: u32,
    node: usize,
    rank: u8,
}

/// Schedules the cheapest hardened DAG for `ret` into virtual instructions.
pub(crate) fn schedule(graph: &EGraph, ret: ClassId) -> Result<Scheduled, CodegenError> {
    let best = best_nodes(graph)?;
    let mut state = Scheduler {
        graph,
        best: &best,
        insts: Vec::new(),
        fixed: Vec::new(),
        memo: HashMap::new(),
        visiting: HashSet::new(),
    };
    let ret = state.emit(ret)?;
    Ok(Scheduled {
        insts: state.insts,
        fixed: state.fixed,
        ret,
    })
}

fn best_nodes(graph: &EGraph) -> Result<Vec<Option<Choice>>, CodegenError> {
    let mut best = vec![None; graph.parent.len()];
    let rounds = graph.nodes.len().saturating_add(1);
    for _ in 0..rounds {
        let mut changed = false;
        for index in 0..graph.nodes.len() {
            let op = graph.nodes[index].op;
            let left = graph.nodes[index].left;
            let right = graph.nodes[index].right;
            let node_class = graph.nodes[index].class;
            if matches!(op, Op::CheckedIndex) {
                continue;
            }
            let class = graph.root(node_class)?;
            if class_forces_spectre(graph, class)? && !matches!(op, Op::SpectreMask) {
                continue;
            }
            let Some(cost) = node_cost(graph, op, left, right, &best)? else {
                continue;
            };
            let choice = Choice {
                cost,
                node: index,
                rank: op.rank(),
            };
            let slot = best
                .get_mut(class.index())
                .ok_or(CodegenError::Internal("best-node slot"))?;
            let replace = match slot {
                None => true,
                Some(current) => {
                    choice.cost < current.cost
                        || (choice.cost == current.cost && choice.rank < current.rank)
                }
            };
            if replace {
                *slot = Some(choice);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Ok(best)
}

/// A class that contains `SpectreMask` must extract that node.
///
/// Unioning the mask with a cheaper algebraic form would delete the `csdb`
/// barrier, so cost is ignored once the transform has hardened the class.
fn class_forces_spectre(graph: &EGraph, class: ClassId) -> Result<bool, CodegenError> {
    for index in 0..graph.nodes.len() {
        let op = graph.nodes[index].op;
        let node_class = graph.nodes[index].class;
        if matches!(op, Op::SpectreMask) && graph.root(node_class)? == class {
            return Ok(true);
        }
    }
    Ok(false)
}

fn node_cost(
    graph: &EGraph,
    op: Op,
    left: Option<ClassId>,
    right: Option<ClassId>,
    best: &[Option<Choice>],
) -> Result<Option<u32>, CodegenError> {
    let mut cost = op.base_cost();
    for child in [left, right].into_iter().flatten() {
        let child = graph.root(child)?;
        let Some(choice) = best.get(child.index()).copied().flatten() else {
            return Ok(None);
        };
        cost = cost.saturating_add(choice.cost);
    }
    Ok(Some(cost))
}

struct Scheduler<'a> {
    graph: &'a EGraph,
    best: &'a [Option<Choice>],
    insts: Vec<VInst>,
    fixed: Vec<Option<u8>>,
    memo: HashMap<ClassId, VReg>,
    visiting: HashSet<ClassId>,
}

impl Scheduler<'_> {
    fn emit(&mut self, class: ClassId) -> Result<VReg, CodegenError> {
        let class = self.graph.root(class)?;
        if let Some(reg) = self.memo.get(&class).copied() {
            return Ok(reg);
        }
        if !self.visiting.insert(class) {
            return Err(CodegenError::CyclicValue);
        }
        let Some(choice) = self.best.get(class.index()).copied().flatten() else {
            if unlowered_check(self.graph, class)? {
                return Err(CodegenError::UnloweredCheck);
            }
            return Err(CodegenError::CyclicValue);
        };
        let (op, left, right) = {
            let node = self
                .graph
                .nodes
                .get(choice.node)
                .ok_or(CodegenError::Internal("best node"))?;
            (node.op, node.left, node.right)
        };
        let left_reg = match left {
            Some(child) => Some(self.emit(child)?),
            None => None,
        };
        let right_reg = match right {
            Some(child) => Some(self.emit(child)?),
            None => None,
        };
        let pinned = match op {
            Op::Arg(index) => Some(index),
            _ => None,
        };
        let dst = self.fresh(pinned)?;
        if let Some(vop) = virtual_op(op)? {
            self.insts.push(VInst {
                dst,
                op: vop,
                left: left_reg,
                right: right_reg,
            });
        }
        self.memo.insert(class, dst);
        self.visiting.remove(&class);
        Ok(dst)
    }

    fn fresh(&mut self, pinned: Option<u8>) -> Result<VReg, CodegenError> {
        let raw = u16::try_from(self.fixed.len()).map_err(|_| CodegenError::TooManyValues)?;
        self.fixed.push(pinned);
        Ok(VReg(raw))
    }
}

fn unlowered_check(graph: &EGraph, class: ClassId) -> Result<bool, CodegenError> {
    if class_forces_spectre(graph, class)? {
        return Ok(false);
    }
    for index in 0..graph.nodes.len() {
        let op = graph.nodes[index].op;
        let node_class = graph.nodes[index].class;
        if op == Op::CheckedIndex && graph.root(node_class)? == class {
            return Ok(true);
        }
    }
    Ok(false)
}

fn virtual_op(op: Op) -> Result<Option<VOp>, CodegenError> {
    match op {
        Op::Arg(_) => Ok(None),
        Op::Const(value) => Ok(Some(VOp::Const(value))),
        Op::CheckedIndex => Err(CodegenError::UnloweredCheck),
        Op::SpectreMask => Ok(Some(VOp::SpectreMask)),
        Op::Add
        | Op::Sub
        | Op::Mul
        | Op::And
        | Op::Or
        | Op::Xor
        | Op::Shl
        | Op::Shr
        | Op::FAdd
        | Op::FSub
        | Op::FMul
        | Op::FDiv
        | Op::FRem => {
            let binary = op.binary().ok_or(CodegenError::Internal("binary op"))?;
            Ok(Some(VOp::Binary(binary)))
        }
        Op::FloatToInt => Ok(Some(VOp::FloatToInt)),
    }
}

#[cfg(test)]
mod tests {
    use super::{EGraph, Op, schedule};

    #[test]
    fn congruent_adds_merge_after_union() -> Result<(), crate::error::CodegenError> {
        let mut graph = EGraph::new();
        let left = graph.leaf(Op::Arg(0))?;
        let mid = graph.leaf(Op::Arg(1))?;
        let right = graph.leaf(Op::Arg(2))?;
        let first = graph.bin(Op::Add, left, mid)?;
        let second = graph.bin(Op::Add, left, right)?;
        assert_ne!(graph.root(first)?, graph.root(second)?);
        assert!(graph.union(mid, right)?);
        graph.rebuild()?;
        assert_eq!(graph.root(first)?, graph.root(second)?);
        Ok(())
    }

    #[test]
    fn bare_bounds_check_does_not_schedule() -> Result<(), crate::error::CodegenError> {
        let mut graph = EGraph::new();
        let index = graph.leaf(Op::Arg(0))?;
        let length = graph.leaf(Op::Arg(1))?;
        let check = graph.bin(Op::CheckedIndex, index, length)?;
        if !matches!(
            schedule(&graph, check),
            Err(crate::error::CodegenError::UnloweredCheck)
        ) {
            return Err(crate::error::CodegenError::Internal("unmasked check"));
        }
        Ok(())
    }
}
