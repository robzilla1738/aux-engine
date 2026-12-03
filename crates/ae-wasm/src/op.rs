//! Numeric opcodes this interpreter executes.
//!
//! Spec: WebAssembly 3.0 §5.4 (Binary Format — Instructions), limited to i32
//! and i64 numeric instructions, f32/f64 constants, arithmetic, comparisons,
//! unary operators, min, max, copysign, fixed-width SIMD operations, non-trapping conversions, reinterpret,
//! non-saturating truncating float-to-int conversions, and saturating
//! truncations, plus structured control, calls, and `return_call`.
//! `return_call` replaces the current frame. `call_indirect` and
//! `return_call_indirect` target the indexed funcref table. Integer and f32/f64 linear
//! memory, `memory.fill`, `memory.copy`, and `memory.init` run. `data.drop`
//! empties one segment and does not write memory. `table.size` returns the
//! indexed table's length. `table.init` copies element items into a table of
//! the same element type. `table.copy` copies slots within or between tables
//! of one element type, including overlapping ranges, and does not grow it.
//! `table.get` and `table.set` move that table's reference and do not grow it.
//! `ref.null` pushes null.
//! `ref.func` pushes a function index. `ref.is_null` returns 1 for null.
//! `call_ref` and `return_call_ref` call the funcref on the stack. A null
//! traps. A signature mismatch traps. Instructions after `return_call_ref`
//! do not run. `elem.drop` empties one segment and does not write the table.
//! Passive element prefix `0x01` is stored and copied only by `table.init`.
//! An active element segment is dropped after its instantiation copy.
//! `table.grow` appends slots of that table's element type and returns the old
//! length. A negative delta, an overflow, a new length above the declared
//! maximum, or a failed reservation returns `-1` and writes nothing.
//! `table.fill` writes a range of that element type and does not grow the table.
//! The other bulk opcodes
//! do not run. A nullable or non-null funcref parameter and result are
//! allowed. A null does not satisfy a non-null parameter. Externref values carry opaque host identities.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Width {
    I32,
    I64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bin {
    Add,
    Sub,
    Mul,
    DivS,
    DivU,
    RemS,
    RemU,
    And,
    Or,
    Xor,
    Shl,
    ShrS,
    ShrU,
    Rotl,
    Rotr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Un {
    Clz,
    Ctz,
    Popcnt,
    Eqz,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cmp {
    Eq,
    Ne,
    LtS,
    LtU,
    GtS,
    GtU,
    LeS,
    LeU,
    GeS,
    GeU,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FloatWidth {
    F32,
    F64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FloatUn {
    Abs,
    Neg,
    Ceil,
    Floor,
    Trunc,
    Nearest,
    Sqrt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FloatBin {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
    CopySign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FloatCmp {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cvt {
    WrapI64,
    ExtendI32S,
    ExtendI32U,
    I32Extend8S,
    I32Extend16S,
    I64Extend8S,
    I64Extend16S,
    I64Extend32S,
    F32ConvertI32S,
    F32ConvertI32U,
    F32ConvertI64S,
    F32ConvertI64U,
    F32DemoteF64,
    F64ConvertI32S,
    F64ConvertI32U,
    F64ConvertI64S,
    F64ConvertI64U,
    F64PromoteF32,
    I32TruncF32S,
    I32TruncF32U,
    I32TruncF64S,
    I32TruncF64U,
    I64TruncF32S,
    I64TruncF32U,
    I64TruncF64S,
    I64TruncF64U,
    I32TruncSatF32S,
    I32TruncSatF32U,
    I32TruncSatF64S,
    I32TruncSatF64U,
    I64TruncSatF32S,
    I64TruncSatF32U,
    I64TruncSatF64S,
    I64TruncSatF64U,
    I32ReinterpretF32,
    I64ReinterpretF64,
    F32ReinterpretI32,
    F64ReinterpretI64,
}

/// Wide-arithmetic operations producing 128-bit results as `lo, hi` pairs.
///
/// Spec: WebAssembly wide-arithmetic proposal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WideOp {
    Add128,
    Sub128,
    MulWideS,
    MulWideU,
}

/// Atomic access width: full-width or a zero-extending sub-width access.
///
/// Spec: WebAssembly threads proposal (atomic memory accesses).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtomicAccess {
    I32,
    I64,
    I32x8,
    I32x16,
    I64x8,
    I64x16,
    I64x32,
}

impl AtomicAccess {
    pub(crate) const fn access_size(self) -> u32 {
        match self {
            Self::I32x8 | Self::I64x8 => 1,
            Self::I32x16 | Self::I64x16 => 2,
            Self::I32 | Self::I64x32 => 4,
            Self::I64 => 8,
        }
    }

    /// Value type of the operand and result: sub-width accesses still use the
    /// full width's type.
    pub(crate) const fn val_type(self) -> Width {
        match self {
            Self::I32 | Self::I32x8 | Self::I32x16 => Width::I32,
            Self::I64 | Self::I64x8 | Self::I64x16 | Self::I64x32 => Width::I64,
        }
    }
}

/// Atomic read-modify-write operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RmwKind {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Xchg,
}

/// An atomic memory instruction's operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtomicOp {
    Load(AtomicAccess),
    Store(AtomicAccess),
    Rmw(RmwKind, AtomicAccess),
    Cmpxchg(AtomicAccess),
}

impl AtomicOp {
    pub(crate) const fn access(self) -> AtomicAccess {
        match self {
            Self::Load(access)
            | Self::Store(access)
            | Self::Rmw(_, access)
            | Self::Cmpxchg(access) => access,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemOp {
    I32Load,
    I64Load,
    I32Load8S,
    I32Load8U,
    I32Load16S,
    I32Load16U,
    I64Load8S,
    I64Load8U,
    I64Load16S,
    I64Load16U,
    I64Load32S,
    I64Load32U,
    F32Load,
    F64Load,
    I32Store,
    I64Store,
    F32Store,
    F64Store,
    I32Store8,
    I32Store16,
    I64Store8,
    I64Store16,
    I64Store32,
}

impl MemOp {
    pub(crate) const fn access_size(self) -> u32 {
        match self {
            Self::I32Load8S
            | Self::I32Load8U
            | Self::I64Load8S
            | Self::I64Load8U
            | Self::I32Store8
            | Self::I64Store8 => 1,
            Self::I32Load16S
            | Self::I32Load16U
            | Self::I64Load16S
            | Self::I64Load16U
            | Self::I32Store16
            | Self::I64Store16 => 2,
            Self::I32Load
            | Self::I64Load32S
            | Self::I64Load32U
            | Self::F32Load
            | Self::I32Store
            | Self::I64Store32
            | Self::F32Store => 4,
            Self::I64Load | Self::F64Load | Self::I64Store | Self::F64Store => 8,
        }
    }

    pub(crate) const fn is_store(self) -> bool {
        matches!(
            self,
            Self::I32Store
                | Self::I64Store
                | Self::F32Store
                | Self::F64Store
                | Self::I32Store8
                | Self::I32Store16
                | Self::I64Store8
                | Self::I64Store16
                | Self::I64Store32
        )
    }
}

/// SIMD lane interpretation.
///
/// Spec: WebAssembly 3.0 §2.3.1 (Number Types and Vector Types). Integer
/// shapes do not carry signedness; individual operations interpret lanes as
/// signed or unsigned. Float shapes use IEEE-754 binary32/binary64 lanes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimdShape {
    I8x16,
    I16x8,
    I32x4,
    I64x2,
    F32x4,
    F64x2,
}

impl SimdShape {
    pub(crate) const fn lane_bits(self) -> u32 {
        match self {
            Self::I8x16 => 8,
            Self::I16x8 => 16,
            Self::I32x4 | Self::F32x4 => 32,
            Self::I64x2 | Self::F64x2 => 64,
        }
    }

    pub(crate) const fn lanes(self) -> u32 {
        128 / self.lane_bits()
    }

    pub(crate) const fn is_float(self) -> bool {
        matches!(self, Self::F32x4 | Self::F64x2)
    }
}

/// Fixed-width SIMD memory operation. Lane widths are bytes.
///
/// The extend loads read eight bytes and widen each element to a lane twice
/// as wide. Their natural alignment is therefore eight bytes. Lane loads and
/// stores use the accessed element's width as natural alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimdMemOp {
    Load,
    Load8x8S,
    Load8x8U,
    Load16x4S,
    Load16x4U,
    Load32x2S,
    Load32x2U,
    Load8Splat,
    Load16Splat,
    Load32Splat,
    Load64Splat,
    Store,
    Load32Zero,
    Load64Zero,
    LoadLane { width: u8, lane: u8 },
    StoreLane { width: u8, lane: u8 },
}

impl SimdMemOp {
    pub(crate) const fn access_size(self) -> u32 {
        match self {
            Self::Load | Self::Store => 16,
            Self::Load8x8S
            | Self::Load8x8U
            | Self::Load16x4S
            | Self::Load16x4U
            | Self::Load32x2S
            | Self::Load32x2U
            | Self::Load64Splat
            | Self::Load64Zero => 8,
            Self::Load32Splat | Self::Load32Zero => 4,
            Self::Load16Splat => 2,
            Self::Load8Splat => 1,
            Self::LoadLane { width, .. } | Self::StoreLane { width, .. } => width as u32,
        }
    }

    pub(crate) const fn is_store(self) -> bool {
        matches!(self, Self::Store | Self::StoreLane { .. })
    }

    pub(crate) const fn is_lane(self) -> bool {
        matches!(self, Self::LoadLane { .. } | Self::StoreLane { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimdCmp {
    Eq,
    Ne,
    LtS,
    LtU,
    GtS,
    GtU,
    LeS,
    LeU,
    GeS,
    GeU,
    Lt,
    Gt,
    Le,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimdUnary {
    Abs,
    Neg,
    Popcnt,
    Ceil,
    Floor,
    Trunc,
    Nearest,
    Sqrt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimdBinary {
    Add,
    AddSatS,
    AddSatU,
    Sub,
    SubSatS,
    SubSatU,
    Mul,
    MinS,
    MinU,
    MaxS,
    MaxU,
    AvgrU,
    Q15MulrSatS,
    Div,
    Min,
    Max,
    PMin,
    PMax,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimdShift {
    Shl,
    ShrS,
    ShrU,
}

/// Float-to-int and float/integer shape conversion. Lane-wise saturating
/// truncations map NaN to zero and clamp out-of-range values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimdConvert {
    TruncSatF32x4S,
    TruncSatF32x4U,
    ConvertI32x4S,
    ConvertI32x4U,
    TruncSatF64x2SZero,
    TruncSatF64x2UZero,
    ConvertLowI32x4S,
    ConvertLowI32x4U,
    DemoteF64x2Zero,
    PromoteLowF32x4,
}

/// One fixed-width SIMD instruction.
///
/// Lane bytes are little-endian. `Narrow` and `Extend` widths are the source
/// integer lane width in bits. `ExtAddPairwise` and `ExtMul` likewise use the
/// source width in bits; their result lanes are twice as wide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimdOp {
    Mem {
        op: SimdMemOp,
        mem: u32,
        offset: u64,
    },
    Const([u8; 16]),
    Shuffle([u8; 16]),
    Swizzle,
    Splat(SimdShape),
    ExtractLane {
        shape: SimdShape,
        lane: u8,
        signed: bool,
    },
    ReplaceLane {
        shape: SimdShape,
        lane: u8,
    },
    Compare {
        shape: SimdShape,
        op: SimdCmp,
    },
    Not,
    And,
    AndNot,
    Or,
    Xor,
    Bitselect,
    AnyTrue,
    AllTrue(SimdShape),
    Bitmask(SimdShape),
    Unary {
        shape: SimdShape,
        op: SimdUnary,
    },
    Binary {
        shape: SimdShape,
        op: SimdBinary,
    },
    Shift {
        shape: SimdShape,
        op: SimdShift,
    },
    Narrow {
        from_bits: u8,
        signed: bool,
    },
    Extend {
        from_bits: u8,
        high: bool,
        signed: bool,
    },
    ExtAddPairwise {
        from_bits: u8,
        signed: bool,
    },
    ExtMul {
        from_bits: u8,
        high: bool,
        signed: bool,
    },
    DotI16x8S,
    Convert(SimdConvert),
    /// Relaxed fused multiply-add `a * b + c` lane-wise. `negated` negates
    /// the first operand before the fused operation, matching the reference
    /// interpreter's deterministic choice among the relaxed behaviors.
    RelaxedMadd {
        shape: SimdShape,
        negated: bool,
    },
    /// `i16x8.relaxed_dot_i8x16_i7x16_s`: sign-extended byte pairs multiply
    /// and add into wrapping `i16` lanes, the reference behavior.
    RelaxedDotI8x16S,
    /// `i32x4.relaxed_dot_i8x16_i7x16_add_s`: the `i16` dot lanes sign-extend
    /// pairwise into `i32` sums plus the accumulator operand lane-wise.
    RelaxedDotAddI8x16S,
}

/// A validated instruction. Branch targets are instruction indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    /// `cont.new $ct`. Pops one funcref and produces a continuation reference.
    /// The operand is the continuation type index.
    ContNew(u32),
    /// `cont.bind $ct1 $ct2`. Partially applies continuation arguments.
    ContBind(u32, u32),
    /// `suspend $tag`. Suspends the current continuation through this tag.
    Suspend(u32),
    /// `resume $ct` with a table of `on` handlers in the body side table.
    /// `handler_start`/`handler_len` index [`crate::validate::Body::resume_handlers`].
    Resume {
        cont: u32,
        handler_start: u32,
        handler_len: u32,
    },
    /// `resume_throw $ct $tag` with a table of `on` handlers.
    ResumeThrow {
        cont: u32,
        tag: u32,
        handler_start: u32,
        handler_len: u32,
    },
    /// `resume_throw_ref $ct` with a table of `on` handlers.
    ResumeThrowRef {
        cont: u32,
        handler_start: u32,
        handler_len: u32,
    },
    /// `switch $ct $tag`. Tail-switches to the continuation, abandoning the
    /// current one through this tag.
    Switch(u32, u32),
    Unreachable,
    /// `throw` of a tag index. Pops that tag's parameters.
    ///
    /// A `try_table` catch for this tag branches to its label with those
    /// parameters. `catch_all` branches with no values. `catch_ref` branches
    /// with those parameters and one exnref. `catch_all_ref` branches with
    /// one exnref and no payload values. Otherwise this traps.
    Throw(u32),
    /// `throw_ref`. Pops one exnref and rethrows that exception.
    ///
    /// A null exnref traps. Handler dispatch matches `throw`, and a
    /// `catch_ref` or `catch_all_ref` handler receives this same exnref.
    ThrowRef,
    Nop,
    Block {
        params: u32,
        results: u32,
        end: u32,
    },
    Loop {
        params: u32,
        results: u32,
        end: u32,
    },
    If {
        params: u32,
        results: u32,
        else_at: u32,
        end: u32,
        has_else: bool,
    },
    /// `try_table`. A block plus `catch` clauses.
    ///
    /// `catch_start` and `catch_len` index [`crate::validate::Body::catches`].
    /// Each label depth is measured from this block. `catch_all` carries no
    /// tag. `catch_ref` carries the tag and the branch receives one exnref.
    /// `catch_all_ref` carries no tag and the branch receives one exnref.
    TryTable {
        params: u32,
        results: u32,
        end: u32,
        catch_start: u32,
        catch_len: u32,
    },
    Else,
    End,
    Br(u32),
    BrIf(u32),
    /// `br_on_null`. Pops a funcref or an exnref.
    ///
    /// A null branches to the label. The reference is consumed and is not a
    /// branch value. A non-null reference is pushed again and execution continues.
    BrOnNull(u32),
    /// `br_on_non_null`. Pops a funcref or an exnref.
    ///
    /// A non-null reference is passed to the label as its last branch value.
    /// The label's last type is that same heap. A null is consumed and
    /// execution continues.
    BrOnNonNull(u32),
    BrTable {
        start: u32,
        len: u32,
        default: u32,
    },
    Return,
    Call(u32),
    /// `return_call` of a function index. Replaces the current frame.
    ReturnCall(u32),
    /// `call_indirect` of `type_index`. The table index selects a funcref table.
    CallIndirect {
        type_index: u32,
        table_index: u32,
    },
    /// `return_call_indirect` of `type_index`. The table index selects a funcref table.
    ///
    /// Replaces the current frame. An empty slot traps. A slot whose type
    /// does not match `type_index` traps.
    ReturnCallIndirect {
        type_index: u32,
        table_index: u32,
    },
    /// `call_ref` of `type_index`. The funcref sits on the stack.
    ///
    /// A null traps and does not call. A signature that differs from
    /// `type_index` traps and does not call. The table is not read.
    CallRef {
        type_index: u32,
    },
    /// `return_call_ref` of `type_index`. Replaces the current frame.
    ///
    /// A null traps. A signature that differs from `type_index` traps.
    /// Instructions after this do not run. The table is not read.
    ReturnCallRef {
        type_index: u32,
    },
    /// `table.size` of the selected funcref table.
    ///
    /// The length starts at the declared minimum, or the host length when the
    /// table is imported. `table.grow` can make it larger.
    TableSize(u32),
    /// `table.init` from element segment `elem` into table `table`.
    ///
    /// Passive prefix `0x01` is stored and copied only by this instruction.
    /// An active segment is dropped after its instantiation copy.
    TableInit {
        elem: u32,
        table: u32,
    },
    /// `elem.drop` empties element segment `elem` and does not write the table.
    ElemDrop {
        elem: u32,
    },
    /// `table.copy` from table `src` into table `dst`.
    ///
    /// Copies funcref slots between tables or within an overlapping range. The table is not grown.
    TableCopy {
        dst: u32,
        src: u32,
    },
    /// `table.grow` of the selected funcref table.
    ///
    /// Appends funcref slots and returns the old length. Failure returns `-1`
    /// and writes nothing when the delta is negative, the addition overflows,
    /// the new length is above the declared maximum, or the reservation fails.
    TableGrow(u32),
    /// `table.fill` of the selected funcref table.
    ///
    /// Writes one funcref into each slot of a range and does not grow the
    /// table. A range outside the table traps and writes nothing.
    TableFill(u32),
    /// `table.get` of the selected table. Pops an `i32` and pushes a funcref.
    ///
    /// A null slot pushes null. The table is not grown.
    TableGet(u32),
    /// `table.set` of the selected table. Pops a funcref, then an `i32`.
    ///
    /// A null writes an empty slot. The table length does not change.
    TableSet(u32),
    /// `ref.null` funcref. Pushes a null funcref.
    RefNull,
    /// `ref.null` of an internal or bottom reference hierarchy.
    RefNullTyped(crate::types::AbstractHeap),
    /// `ref.null` exn. Pushes a null exnref.
    RefNullExn,
    /// Null host reference.
    RefNullExtern,
    /// `ref.is_null`. Pops a funcref or an exnref and pushes `i32` 1 when it is null.
    RefIsNull,
    /// `ref.as_non_null`. Pops a funcref or an exnref and pushes it again.
    ///
    /// A null traps with `Trap::NullReference` and pushes nothing.
    RefAsNonNull,
    /// `ref.func` of a function index in this module.
    RefFunc(u32),
    /// `ref.i31`: convert the low 31 bits of an `i32` into a non-null
    /// unboxed `i31` reference.
    RefI31,
    /// `i31.get_s` / `i31.get_u`: extract the payload of an `i31` reference,
    /// trapping on null. Signed extraction sign-extends from bit 30.
    I31Get {
        signed: bool,
    },
    /// `ref.eq`: equality of two nullable `eq` references. Nulls compare
    /// equal to each other; `i31` payloads compare bitwise.
    RefEq,
    /// `struct.new`: pop each field value in order and allocate a struct.
    StructNew(u32),
    /// `struct.new_default`: allocate a struct with default field values.
    StructNewDefault(u32),
    /// `struct.get`/`struct.get_s`/`struct.get_u`: read one field, trapping
    /// on null. `sign` is `Some` for packed `i8`/`i16` storage.
    StructGet {
        type_index: u32,
        field: u32,
        sign: Option<bool>,
    },
    /// `struct.set`: write one mutable field, trapping on null.
    StructSet {
        type_index: u32,
        field: u32,
    },
    /// `array.new`: pop the length and one initialization value, then
    /// allocate an array of that length with every element initialized.
    ArrayNew(u32),
    /// `array.new_default`: pop the length and allocate a zero/null array.
    ArrayNewDefault(u32),
    /// `array.new_fixed`: pop `count` elements and allocate them in order.
    ArrayNewFixed {
        type_index: u32,
        count: u32,
    },
    /// `array.get`/`array.get_s`/`array.get_u`: read one element, trapping
    /// on null or an out-of-bounds index.
    ArrayGet {
        type_index: u32,
        sign: Option<bool>,
    },
    /// `array.set`: write one element of a mutable array.
    ArraySet(u32),
    /// `array.len`: length of any array reference, trapping on null.
    ArrayLen,
    /// `array.new_data`: pop length then data offset and allocate an array
    /// whose elements are read little-endian from the data segment.
    ArrayNewData {
        type_index: u32,
        data: u32,
    },
    /// `array.new_elem`: pop length then element offset and allocate an
    /// array of the element segment's reference values.
    ArrayNewElem {
        type_index: u32,
        elem: u32,
    },
    /// `array.fill`: pop length, value, start index, and array reference;
    /// write the value across the range.
    ArrayFill(u32),
    /// `array.copy`: copy a possibly overlapping range between arrays.
    ArrayCopy {
        dst: u32,
        src: u32,
    },
    /// `array.init_data`: copy segment bytes into an array as elements.
    ArrayInitData {
        type_index: u32,
        data: u32,
    },
    /// `array.init_elem`: copy element segment references into an array.
    ArrayInitElem {
        type_index: u32,
        elem: u32,
    },
    /// `any.convert_extern`: reinterpret a nullable extern reference as a
    /// nullable `any` reference. The value representation is unchanged; the
    /// conversion is purely a type-hierarchy move.
    AnyConvertExtern,
    /// `extern.convert_any`: reinterpret a nullable `any` reference as a
    /// nullable extern reference.
    ExternConvertAny,
    /// `ref.test`: test whether a reference matches the target heap type.
    RefTest {
        nullable: bool,
        heap: crate::types::HeapType,
    },
    /// `ref.cast`: narrow a reference to the target heap type, trapping
    /// with a cast failure when the runtime type does not match.
    RefCast {
        nullable: bool,
        heap: crate::types::HeapType,
    },
    /// `br_on_cast`/`br_on_cast_fail`: test the reference on top of the
    /// stack against the target type and branch with it when the outcome
    /// matches the instruction polarity.
    BrOnCast {
        label: u32,
        rt2_nullable: bool,
        rt2_heap: crate::types::HeapType,
        fail: bool,
    },
    Drop,
    Select,
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    Mem {
        op: MemOp,
        mem: u32,
        offset: u64,
    },
    /// Atomic memory access of the threads proposal.
    AtomicMem {
        op: AtomicOp,
        mem: u32,
        offset: u64,
    },
    /// `memory.atomic.wait32`: suspend until notified or timeout.
    AtomicWait32 {
        mem: u32,
        offset: u64,
    },
    /// `memory.atomic.wait64`: suspend until notified or timeout.
    AtomicWait64 {
        mem: u32,
        offset: u64,
    },
    /// `memory.atomic.notify`: wake waiters.
    AtomicNotify {
        mem: u32,
        offset: u64,
    },
    /// `atomic.fence`: orders atomic accesses; a no-op for one agent.
    AtomicFence,
    /// Wide-arithmetic `i64.*128` and `i64.mul_wide_*` operations.
    Wide(WideOp),
    MemorySize(u32),
    MemoryGrow(u32),
    /// `memory.fill` of memory `index`.
    MemoryFill(u32),
    /// `memory.copy` from memory `src` to memory `dst`.
    MemoryCopy {
        dst: u32,
        src: u32,
    },
    /// `memory.init` from data segment `data` into memory `mem`.
    MemoryInit {
        data: u32,
        mem: u32,
    },
    /// `data.drop` empties data segment `data` and does not write memory.
    DataDrop {
        data: u32,
    },
    I32Const(u32),
    I64Const(u64),
    F32Const(u32),
    F64Const(u64),
    Unary(Width, Un),
    Binary(Width, Bin),
    Compare(Width, Cmp),
    FloatUnary(FloatWidth, FloatUn),
    FloatBinary(FloatWidth, FloatBin),
    FloatCompare(FloatWidth, FloatCmp),
    Convert(Cvt),
    Simd(SimdOp),
}
