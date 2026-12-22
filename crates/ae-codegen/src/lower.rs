//! ISLE-style lowering table.
//!
//! Rules are data. [`lower`] walks the table in order and executes the first
//! rule whose pattern and predicate match. The arm64 encoder does not see the
//! high-level operator, only the instructions this table emits.

use crate::arm64::{ArithImm, fits_arith_imm};
use crate::error::CodegenError;
use crate::ir::Opcode;
use crate::program::{Scheduled, VInst, VOp, VReg};

/// Virtual instruction after instruction selection, before register allocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LInst {
    Entry {
        dst: VReg,
        arg: u8,
    },
    Binary {
        op: Opcode,
        dst: VReg,
        left: VReg,
        right: VReg,
    },
    AddImm {
        dst: VReg,
        left: VReg,
        imm: ArithImm,
    },
    SubImm {
        dst: VReg,
        left: VReg,
        imm: ArithImm,
    },
    MovZ {
        dst: VReg,
        imm16: u16,
        shift_hw: u8,
    },
    MovK {
        dst: VReg,
        imm16: u16,
        shift_hw: u8,
    },
    MovXzr {
        dst: VReg,
    },
    Cmp {
        left: VReg,
        right: VReg,
    },
    /// `csel dest, taken, xzr, lo`.
    CselLo {
        dst: VReg,
        taken: VReg,
    },
    Csdb,
    Ret {
        value: VReg,
    },
    /// `FCVTZS` of an `f64` bit pattern held in `src`.
    FloatToInt {
        dst: VReg,
        src: VReg,
    },
}

/// Uses and the definition of one lowered instruction.
pub(crate) struct Operands {
    pub(crate) def: Option<VReg>,
    pub(crate) uses: [Option<VReg>; 2],
    pub(crate) side_effect: bool,
}

pub(crate) fn operands(inst: &LInst) -> Operands {
    match *inst {
        LInst::Entry { dst, .. } | LInst::MovZ { dst, .. } | LInst::MovXzr { dst } => Operands {
            def: Some(dst),
            uses: [None, None],
            side_effect: false,
        },
        LInst::MovK { dst, .. } => Operands {
            def: Some(dst),
            uses: [Some(dst), None],
            side_effect: false,
        },
        LInst::Binary {
            dst, left, right, ..
        } => Operands {
            def: Some(dst),
            uses: [Some(left), Some(right)],
            side_effect: false,
        },
        LInst::AddImm { dst, left, .. } | LInst::SubImm { dst, left, .. } => Operands {
            def: Some(dst),
            uses: [Some(left), None],
            side_effect: false,
        },
        LInst::CselLo { dst, taken } => Operands {
            def: Some(dst),
            uses: [Some(taken), None],
            side_effect: false,
        },
        LInst::Cmp { left, right } => Operands {
            def: None,
            uses: [Some(left), Some(right)],
            side_effect: true,
        },
        LInst::Csdb => Operands {
            def: None,
            uses: [None, None],
            side_effect: true,
        },
        LInst::Ret { value } => Operands {
            def: None,
            uses: [Some(value), None],
            side_effect: true,
        },
        LInst::FloatToInt { dst, src } => Operands {
            def: Some(dst),
            uses: [Some(src), None],
            side_effect: false,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinKind {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Mul,
    Shl,
    Shr,
    FAdd,
    FSub,
    FMul,
    FDiv,
    FRem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Match {
    BinImm { kind: BinKind, side: Side },
    BinReg { kind: BinKind },
    Spectre,
    ImmZero,
    ImmAny,
    FloatToInt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Emit {
    AddImm,
    SubImm,
    BinReg,
    Spectre,
    MovXzr,
    MovWide,
    FloatToInt,
}

struct Rule {
    /// Stable label. The executor matches [`Rule::pattern`]; tests read this.
    #[allow(dead_code)]
    name: &'static str,
    pattern: Match,
    emit: Emit,
}

/// The lowering table. Earlier rules win.
static ISLE_RULES: &[Rule] = &[
    Rule {
        name: "add_imm_right",
        pattern: Match::BinImm {
            kind: BinKind::Add,
            side: Side::Right,
        },
        emit: Emit::AddImm,
    },
    Rule {
        name: "add_imm_left",
        pattern: Match::BinImm {
            kind: BinKind::Add,
            side: Side::Left,
        },
        emit: Emit::AddImm,
    },
    Rule {
        name: "sub_imm_right",
        pattern: Match::BinImm {
            kind: BinKind::Sub,
            side: Side::Right,
        },
        emit: Emit::SubImm,
    },
    Rule {
        name: "add_reg",
        pattern: Match::BinReg { kind: BinKind::Add },
        emit: Emit::BinReg,
    },
    Rule {
        name: "sub_reg",
        pattern: Match::BinReg { kind: BinKind::Sub },
        emit: Emit::BinReg,
    },
    Rule {
        name: "and_reg",
        pattern: Match::BinReg { kind: BinKind::And },
        emit: Emit::BinReg,
    },
    Rule {
        name: "or_reg",
        pattern: Match::BinReg { kind: BinKind::Or },
        emit: Emit::BinReg,
    },
    Rule {
        name: "xor_reg",
        pattern: Match::BinReg { kind: BinKind::Xor },
        emit: Emit::BinReg,
    },
    Rule {
        name: "mul_reg",
        pattern: Match::BinReg { kind: BinKind::Mul },
        emit: Emit::BinReg,
    },
    Rule {
        name: "shl_reg",
        pattern: Match::BinReg { kind: BinKind::Shl },
        emit: Emit::BinReg,
    },
    Rule {
        name: "shr_reg",
        pattern: Match::BinReg { kind: BinKind::Shr },
        emit: Emit::BinReg,
    },
    Rule {
        name: "fadd",
        pattern: Match::BinReg {
            kind: BinKind::FAdd,
        },
        emit: Emit::BinReg,
    },
    Rule {
        name: "fsub",
        pattern: Match::BinReg {
            kind: BinKind::FSub,
        },
        emit: Emit::BinReg,
    },
    Rule {
        name: "fmul",
        pattern: Match::BinReg {
            kind: BinKind::FMul,
        },
        emit: Emit::BinReg,
    },
    Rule {
        name: "fdiv",
        pattern: Match::BinReg {
            kind: BinKind::FDiv,
        },
        emit: Emit::BinReg,
    },
    Rule {
        name: "frem",
        pattern: Match::BinReg {
            kind: BinKind::FRem,
        },
        emit: Emit::BinReg,
    },
    Rule {
        name: "float_to_int",
        pattern: Match::FloatToInt,
        emit: Emit::FloatToInt,
    },
    Rule {
        name: "spectre_mask",
        pattern: Match::Spectre,
        emit: Emit::Spectre,
    },
    Rule {
        name: "mov_xzr",
        pattern: Match::ImmZero,
        emit: Emit::MovXzr,
    },
    Rule {
        name: "mov_wide",
        pattern: Match::ImmAny,
        emit: Emit::MovWide,
    },
];

#[cfg(test)]
fn rule_names() -> impl Iterator<Item = &'static str> {
    ISLE_RULES.iter().map(|rule| rule.name)
}

/// Lowers a scheduled program by executing [`ISLE_RULES`].
pub(crate) fn lower(program: &Scheduled) -> Result<Vec<LInst>, CodegenError> {
    let mut out = Vec::new();
    let mut entries = Vec::new();
    for (index, pinned) in program.fixed.iter().enumerate() {
        let Some(arg) = pinned else { continue };
        let raw = u16::try_from(index).map_err(|_| CodegenError::TooManyValues)?;
        entries.push((*arg, VReg(raw)));
    }
    entries.sort_by_key(|(arg, _)| *arg);
    for (arg, dst) in entries {
        out.push(LInst::Entry { dst, arg });
    }
    for inst in &program.insts {
        lower_one(inst, &program.insts, &mut out)?;
    }
    out.push(LInst::Ret { value: program.ret });
    Ok(dce(out))
}

fn lower_one(inst: &VInst, defs: &[VInst], out: &mut Vec<LInst>) -> Result<(), CodegenError> {
    for rule in ISLE_RULES {
        if let Some(matched) = try_match(rule.pattern, inst, defs) {
            emit(rule.emit, inst, &matched, out)?;
            return Ok(());
        }
    }
    Err(CodegenError::NoLoweringRule { op: inst.op.name() })
}

struct Matched {
    other: VReg,
    immediate: ArithImm,
}

fn try_match(pattern: Match, inst: &VInst, defs: &[VInst]) -> Option<Matched> {
    match pattern {
        Match::BinImm { kind, side } => match_imm(kind, side, inst, defs),
        Match::BinReg { kind } => match_reg(kind, inst).map(|_| empty_match(inst)),
        Match::Spectre => matches!(inst.op, VOp::SpectreMask).then(|| empty_match(inst)),
        Match::FloatToInt => matches!(inst.op, VOp::FloatToInt).then(|| empty_match(inst)),
        Match::ImmZero => imm_value(inst)
            .filter(|value| *value == 0)
            .map(|_| empty_match(inst)),
        Match::ImmAny => imm_value(inst).map(|_| empty_match(inst)),
    }
}

fn empty_match(inst: &VInst) -> Matched {
    Matched {
        other: inst.dst,
        immediate: ArithImm {
            imm12: 0,
            shift12: false,
        },
    }
}

fn match_reg(kind: BinKind, inst: &VInst) -> Option<(VReg, VReg)> {
    let VOp::Binary(op) = inst.op else {
        return None;
    };
    if bin_kind(op) != kind {
        return None;
    }
    Some((inst.left?, inst.right?))
}

fn match_imm(kind: BinKind, side: Side, inst: &VInst, defs: &[VInst]) -> Option<Matched> {
    let (left, right) = match_reg(kind, inst)?;
    let (imm_reg, other) = match side {
        Side::Left => (left, right),
        Side::Right => (right, left),
    };
    let value = def_immediate(defs, imm_reg)?;
    let immediate = fits_arith_imm(value)?;
    Some(Matched { other, immediate })
}

fn emit(
    kind: Emit,
    inst: &VInst,
    matched: &Matched,
    out: &mut Vec<LInst>,
) -> Result<(), CodegenError> {
    match kind {
        Emit::AddImm => out.push(LInst::AddImm {
            dst: inst.dst,
            left: matched.other,
            imm: matched.immediate,
        }),
        Emit::SubImm => out.push(LInst::SubImm {
            dst: inst.dst,
            left: matched.other,
            imm: matched.immediate,
        }),
        Emit::BinReg => {
            let VOp::Binary(op) = inst.op else {
                return Err(CodegenError::Internal("bin rule on a non-binary op"));
            };
            let Some(left) = inst.left else {
                return Err(CodegenError::BadArity { op: op.name() });
            };
            let Some(right) = inst.right else {
                return Err(CodegenError::BadArity { op: op.name() });
            };
            out.push(LInst::Binary {
                op,
                dst: inst.dst,
                left,
                right,
            });
        }
        Emit::Spectre => {
            let Some(index) = inst.left else {
                return Err(CodegenError::BadArity { op: "spectre_mask" });
            };
            let Some(length) = inst.right else {
                return Err(CodegenError::BadArity { op: "spectre_mask" });
            };
            out.push(LInst::Cmp {
                left: index,
                right: length,
            });
            out.push(LInst::CselLo {
                dst: inst.dst,
                taken: index,
            });
            out.push(LInst::Csdb);
        }
        Emit::MovXzr => out.push(LInst::MovXzr { dst: inst.dst }),
        Emit::FloatToInt => {
            let Some(src) = inst.left else {
                return Err(CodegenError::BadArity { op: "float_to_int" });
            };
            out.push(LInst::FloatToInt { dst: inst.dst, src });
        }
        Emit::MovWide => {
            let Some(value) = imm_value(inst) else {
                return Err(CodegenError::Internal("mov-wide without an immediate"));
            };
            out.extend(mov_wide(inst.dst, value.cast_unsigned()));
        }
    }
    Ok(())
}

fn mov_wide(dst: VReg, value: u64) -> Vec<LInst> {
    if value == 0 {
        return vec![LInst::MovXzr { dst }];
    }
    let mut first = None;
    for lane in 0..4_u8 {
        if lane_bits(value, lane) != 0 {
            first = Some(lane);
            break;
        }
    }
    let Some(start) = first else {
        return vec![LInst::MovXzr { dst }];
    };
    let mut out = vec![LInst::MovZ {
        dst,
        imm16: lane_bits(value, start),
        shift_hw: start,
    }];
    let mut lane = start.saturating_add(1);
    while lane < 4 {
        let bits = lane_bits(value, lane);
        if bits != 0 {
            out.push(LInst::MovK {
                dst,
                imm16: bits,
                shift_hw: lane,
            });
        }
        lane = lane.saturating_add(1);
    }
    out
}

fn lane_bits(value: u64, lane: u8) -> u16 {
    let shift = u32::from(lane).saturating_mul(16);
    let bits = (value >> shift) & 0xFFFF;
    u16::try_from(bits).unwrap_or(0)
}

fn imm_value(inst: &VInst) -> Option<i64> {
    inst.op.immediate()
}

fn def_immediate(defs: &[VInst], reg: VReg) -> Option<i64> {
    defs.iter()
        .find(|inst| inst.dst == reg)
        .and_then(|inst| inst.op.immediate())
}

fn bin_kind(op: Opcode) -> BinKind {
    match op {
        Opcode::Add => BinKind::Add,
        Opcode::Sub => BinKind::Sub,
        Opcode::And => BinKind::And,
        Opcode::Or => BinKind::Or,
        Opcode::Xor => BinKind::Xor,
        Opcode::Mul => BinKind::Mul,
        Opcode::Shl => BinKind::Shl,
        Opcode::Shr => BinKind::Shr,
        Opcode::FAdd => BinKind::FAdd,
        Opcode::FSub => BinKind::FSub,
        Opcode::FMul => BinKind::FMul,
        Opcode::FDiv => BinKind::FDiv,
        Opcode::FRem => BinKind::FRem,
    }
}

fn dce(insts: Vec<LInst>) -> Vec<LInst> {
    let mut used = vec![false; vreg_span(&insts)];
    let mut keep = vec![false; insts.len()];
    for index in (0..insts.len()).rev() {
        let ops = operands(&insts[index]);
        let defined = ops.def.map(VReg::index);
        let needed =
            ops.side_effect || defined.is_some_and(|slot| used.get(slot).copied().unwrap_or(false));
        if !needed {
            continue;
        }
        keep[index] = true;
        for reg in ops.uses.into_iter().flatten() {
            if let Some(flag) = used.get_mut(reg.index()) {
                *flag = true;
            }
        }
    }
    insts
        .into_iter()
        .zip(keep)
        .filter_map(|(inst, needed)| needed.then_some(inst))
        .collect()
}

fn vreg_span(insts: &[LInst]) -> usize {
    let mut max = 0_usize;
    for inst in insts {
        let ops = operands(inst);
        for reg in ops.def.into_iter().chain(ops.uses.into_iter().flatten()) {
            max = max.max(reg.index().saturating_add(1));
        }
    }
    max
}

// ---------------------------------------------------------------------------
// Control-flow SSA lowering (JS-20b): RPO ordering, critical-edge splitting,
// and target-independent CFG representation consumed by split-range regalloc.
// ---------------------------------------------------------------------------

use crate::ir::{BlockId, CfgFunction, CfgOp, CfgVal, Terminator, ValueType};

/// Lowered basic block produced by [`lower_cfg`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CfgLBlock {
    /// Original or trampoline block id (matches index in [`LoweredCfg::blocks`]).
    pub(crate) id: usize,
    /// Block parameter SSA values defined on entry.
    pub(crate) params: Vec<CfgVal>,
    /// Non-terminator instructions executed sequentially.
    pub(crate) insts: Vec<CfgLInst>,
    /// Outgoing control-flow terminator.
    pub(crate) terminator: CfgLTerminator,
    /// Single predecessor block if this is a branch-edge trampoline.
    pub(crate) tramp_pred: Option<usize>,
}

/// One instruction inside a [`CfgLBlock`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CfgLInst {
    pub(crate) result: Option<CfgVal>,
    pub(crate) op: CfgOp,
}

/// Outgoing edge carrying parallel assignments `(target_param, src_arg)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CfgLEdge {
    pub(crate) target: usize,
    pub(crate) moves: Vec<(CfgVal, CfgVal)>,
}

/// Lowered terminator with critical edges already split into trampoline blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CfgLTerminator {
    Jump(CfgLEdge),
    Branch {
        cond: CfgVal,
        then_edge: CfgLEdge,
        else_edge: CfgLEdge,
    },
    Return(CfgVal),
    Trap(u32),
}

impl CfgLTerminator {
    pub(crate) fn for_each_use(&self, mut f: impl FnMut(CfgVal)) {
        match self {
            Self::Jump(edge) => {
                for &(_, src) in &edge.moves {
                    f(src);
                }
            }
            Self::Branch {
                cond,
                then_edge,
                else_edge,
            } => {
                f(*cond);
                for &(_, src) in &then_edge.moves {
                    f(src);
                }
                for &(_, src) in &else_edge.moves {
                    f(src);
                }
            }
            Self::Return(v) => f(*v),
            Self::Trap(_) => {}
        }
    }

    pub(crate) fn successors(&self) -> Vec<usize> {
        match self {
            Self::Jump(edge) => vec![edge.target],
            Self::Branch {
                then_edge,
                else_edge,
                ..
            } => {
                if then_edge.target == else_edge.target {
                    vec![then_edge.target]
                } else {
                    vec![then_edge.target, else_edge.target]
                }
            }
            Self::Return(_) | Self::Trap(_) => Vec::new(),
        }
    }
}

/// Validated, RPO-ordered, critical-edge-split lowered CFG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoweredCfg {
    pub(crate) param_types: Vec<ValueType>,
    pub(crate) return_type: ValueType,
    pub(crate) val_types: Vec<ValueType>,
    pub(crate) blocks: Vec<CfgLBlock>,
    /// Indices into [`Self::blocks`] in reverse-postorder starting from entry `0`.
    pub(crate) rpo: Vec<usize>,
}

/// Validates `func`, computes RPO order, and splits critical branch edges that
/// carry block arguments so parallel copies always sit on single-entry edges.
pub(crate) fn lower_cfg(func: &CfgFunction) -> Result<LoweredCfg, CodegenError> {
    func.validate()?;
    let orig_blocks = func.blocks();
    let mut blocks: Vec<CfgLBlock> = Vec::with_capacity(orig_blocks.len());
    for (idx, block) in orig_blocks.iter().enumerate() {
        let insts = block
            .insts
            .iter()
            .map(|inst| CfgLInst {
                result: inst.result,
                op: inst.op.clone(),
            })
            .collect();
        let term = block
            .terminator
            .as_ref()
            .ok_or(CodegenError::MissingReturn)?;
        let lowered_term = match term {
            Terminator::Jump { target, args } => {
                CfgLTerminator::Jump(make_edge(orig_blocks, *target, args)?)
            }
            Terminator::Branch {
                cond,
                then_block,
                then_args,
                else_block,
                else_args,
            } => CfgLTerminator::Branch {
                cond: *cond,
                then_edge: make_edge(orig_blocks, *then_block, then_args)?,
                else_edge: make_edge(orig_blocks, *else_block, else_args)?,
            },
            Terminator::Return(v) => CfgLTerminator::Return(*v),
            Terminator::Trap(code) => CfgLTerminator::Trap(*code),
        };
        blocks.push(CfgLBlock {
            id: idx,
            params: block.params.clone(),
            insts,
            terminator: lowered_term,
            tramp_pred: None,
        });
    }

    // Split every branch arm so parallel copies (both block-arg moves and
    // split-range live-in reconciliations) run strictly on that taken edge.
    let orig_len = blocks.len();
    for bi in 0..orig_len {
        let (cond, then_edge, else_edge) = match &blocks[bi].terminator {
            CfgLTerminator::Branch {
                cond,
                then_edge,
                else_edge,
            } => (*cond, then_edge.clone(), else_edge.clone()),
            _ => continue,
        };
        let then_tramp = blocks.len();
        blocks.push(CfgLBlock {
            id: then_tramp,
            params: Vec::new(),
            insts: Vec::new(),
            terminator: CfgLTerminator::Jump(then_edge),
            tramp_pred: Some(bi),
        });
        let else_tramp = blocks.len();
        blocks.push(CfgLBlock {
            id: else_tramp,
            params: Vec::new(),
            insts: Vec::new(),
            terminator: CfgLTerminator::Jump(else_edge),
            tramp_pred: Some(bi),
        });
        blocks[bi].terminator = CfgLTerminator::Branch {
            cond,
            then_edge: CfgLEdge {
                target: then_tramp,
                moves: Vec::new(),
            },
            else_edge: CfgLEdge {
                target: else_tramp,
                moves: Vec::new(),
            },
        };
    }

    let rpo = compute_rpo(&blocks);
    Ok(LoweredCfg {
        param_types: func.param_types().to_vec(),
        return_type: func.return_type(),
        val_types: func.val_types().to_vec(),
        blocks,
        rpo,
    })
}

fn make_edge(
    blocks: &[crate::ir::CfgBlock],
    target: BlockId,
    args: &[CfgVal],
) -> Result<CfgLEdge, CodegenError> {
    let tgt = blocks
        .get(target.index())
        .ok_or(CodegenError::BadValue { raw: target.0 })?;
    let moves = tgt
        .params
        .iter()
        .copied()
        .zip(args.iter().copied())
        .collect();
    Ok(CfgLEdge {
        target: target.index(),
        moves,
    })
}

fn compute_rpo(blocks: &[CfgLBlock]) -> Vec<usize> {
    let mut visited = vec![false; blocks.len()];
    let mut postorder = Vec::with_capacity(blocks.len());
    let mut stack: Vec<(usize, bool)> = vec![(0, false)];
    while let Some((node, expanded)) = stack.pop() {
        if expanded {
            postorder.push(node);
            continue;
        }
        if visited.get(node).copied().unwrap_or(true) {
            continue;
        }
        visited[node] = true;
        stack.push((node, true));
        let succs = blocks[node].terminator.successors();
        for succ in succs.into_iter().rev() {
            if !visited.get(succ).copied().unwrap_or(true) {
                stack.push((succ, false));
            }
        }
    }
    postorder.reverse();
    postorder
}

#[cfg(test)]
mod tests {
    #[test]
    fn immediate_add_rules_precede_the_register_rule() -> Result<(), crate::error::CodegenError> {
        let names: Vec<_> = super::rule_names().collect();
        let immediate = names
            .iter()
            .position(|name| *name == "add_imm_right")
            .ok_or(crate::error::CodegenError::Internal("add_imm_right"))?;
        let register = names
            .iter()
            .position(|name| *name == "add_reg")
            .ok_or(crate::error::CodegenError::Internal("add_reg"))?;
        if immediate >= register || !names.contains(&"spectre_mask") {
            return Err(crate::error::CodegenError::Internal("isle order"));
        }
        Ok(())
    }
}
