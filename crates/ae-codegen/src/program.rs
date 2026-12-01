//! Scheduled virtual instructions between extraction and register allocation.

use crate::error::CodegenError;
use crate::ir::Opcode;

/// Virtual register. Each SSA value that survives scheduling gets one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct VReg(pub u16);

impl VReg {
    pub(crate) fn index(self) -> usize {
        usize::from(self.0)
    }
}

/// Operator after scheduling and, for immediates, after blinding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum VOp {
    /// Attacker-controlled immediate. The blinding pass may rewrite it.
    Const(i64),
    /// Immediate produced by blinding. It is materialized as written.
    Materialize(i64),
    /// Integer or float operator on two virtual registers.
    Binary(Opcode),
    /// Hardened index mask inserted by the Spectre pass.
    SpectreMask,
    /// `FCVTZS` of an `f64` bit pattern.
    FloatToInt,
}

impl VOp {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Const(_) | Self::Materialize(_) => "const",
            Self::Binary(op) => op.name(),
            Self::SpectreMask => "spectre_mask",
            Self::FloatToInt => "float_to_int",
        }
    }

    pub(crate) const fn immediate(self) -> Option<i64> {
        match self {
            Self::Const(value) | Self::Materialize(value) => Some(value),
            Self::Binary(_) | Self::SpectreMask | Self::FloatToInt => None,
        }
    }
}

/// One scheduled SSA definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VInst {
    pub(crate) dst: VReg,
    pub(crate) op: VOp,
    pub(crate) left: Option<VReg>,
    pub(crate) right: Option<VReg>,
}

/// Straight-line program extracted from the e-graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Scheduled {
    pub(crate) insts: Vec<VInst>,
    /// `fixed[vreg] = Some(arg)` pins that virtual register to `x{arg}`.
    pub(crate) fixed: Vec<Option<u8>>,
    pub(crate) ret: VReg,
}

impl Scheduled {
    pub(crate) fn fresh(&mut self) -> Result<VReg, CodegenError> {
        let raw = u16::try_from(self.fixed.len()).map_err(|_| CodegenError::TooManyValues)?;
        self.fixed.push(None);
        Ok(VReg(raw))
    }
}
