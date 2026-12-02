//! Control-stack validator for the implemented numeric instruction subset.
//!
//! Spec: WebAssembly 3.0 §3.2 (Types) and §3.4 (Instructions). After
//! `unreachable`, the operand stack is polymorphic down to the current
//! block height. A branch to a loop carries the loop parameters; a branch
//! to a block, if, or function carries the results. f32 and f64 are numeric
//! types. Non-trapping conversions, reinterpret, non-saturating truncating
//! float-to-int conversions, and saturating truncations are checked here.
//! `memory.fill`, `memory.copy`, and `memory.init` are checked here.
//! `data.drop` empties one segment and does not write memory. `elem.drop`
//! empties one element segment and does not write the table. `table.size`
//! returns the selected table's length. `table.init` copies element items into
//! a table of the same element type. `table.copy` copies slots within or between
//! tables of one element type, including an overlapping range, and does not grow it. Passive
//! element prefix `0x01` is stored and copied only by `table.init`. Prefix
//! `0x03` is declarative. It is not copied. `table.init` and `elem.drop`
//! reject it. Prefix `0x04` is active on table 0 when every init expression
//! is `ref.func`, nullable `ref.null`, or `global.get` of an immutable nullable funcref.
//! Prefix `0x05` is a passive segment of those expressions or of nullable externref
//! expressions. Prefix `0x06` selects an existing table of the same element type.
//! Prefix `0x07` is declarative. It is not copied. `table.init` and `elem.drop`
//! reject it. `ref.null` writes a null slot of that element type. An active element segment is dropped
//! after its instantiation copy. `table.grow` appends slots of that table's element type and
//! returns the old length. A negative delta, an overflow, a new length above
//! the declared maximum, or a failed reservation returns `-1` and writes
//! nothing. `table.fill` writes a range of that table's element type and does not grow
//! the table. Any other `0xFC` immediate is unsupported.
//! `call_indirect` targets the selected funcref table. `return_call` replaces the
//! current frame: the callee's results must match this function, and the
//! operand stack is unreachable afterward. `return_call_indirect` does the
//! same through that table. `call_ref` and `return_call_ref` call the funcref
//! on the stack. A null traps. A signature mismatch traps. `return_call_ref`
//! replaces the current frame the same way, and instructions after it do not
//! run. `table.get` and `table.set` move that table's reference.
//! `ref.null` pushes null. `ref.func` pushes a function index. `ref.is_null`
//! returns 1 for null. Vectors stay unsupported.

use crate::binary::Reader;
use crate::error::Error;
use crate::module::{
    ElemKind, ElemMode, ElemSegment, Func, FuncKind, Global, Table, parse_valtype, to_index,
};
use crate::op::{Bin, Cmp, Cvt, FloatBin, FloatCmp, FloatUn, FloatWidth, MemOp, Op, Un, Width};
use crate::types::{AbstractHeap, Composite, DefType, FuncType, HeapType, RefType, ValType};

#[derive(Clone, Debug)]
pub(crate) struct Body {
    pub locals: Vec<LocalGroup>,
    pub ops: Vec<Op>,
    pub br_table: Vec<u32>,
    /// `try_table` catches. Each label depth is measured from that `try_table`.
    pub catches: Vec<Catch>,
}

/// One handler on a `try_table`. `label` is a depth from that block.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Catch {
    /// `catch`. The label receives this tag's parameters.
    Tag { tag: u32, label: u32 },
    /// `catch_ref`. The label receives this tag's parameters and one exnref.
    Ref { tag: u32, label: u32 },
    /// `catch_all`. The label receives no values.
    All { label: u32 },
    /// `catch_all_ref`. The label receives one exnref and no payload values.
    AllRef { label: u32 },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LocalGroup {
    pub count: u32,
    pub ty: ValType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stk {
    I32,
    I64,
    F32,
    F64,
    /// Nullable funcref.
    FuncRef,
    /// Non-null funcref. This is a subtype of [`Stk::FuncRef`].
    NonNullFuncRef,
    /// Nullable exnref.
    ExnRef,
    /// Non-null exnref. This is a subtype of [`Stk::ExnRef`].
    NonNullExnRef,
    ExternRef,
    NonNullExternRef,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Func,
    Block,
    Loop,
    If,
    Try,
}

struct Ctrl {
    kind: Kind,
    params: Vec<ValType>,
    results: Vec<ValType>,
    height: usize,
    unreachable: bool,
    op_at: usize,
    else_at: Option<u32>,
}

struct Checker<'a> {
    types: &'a [DefType],
    funcs: &'a [Func],
    memories: usize,
    tables: &'a [Table],
    globals: &'a [Global],
    tags: &'a [u32],
    params: Vec<ValType>,
    groups: Vec<LocalGroup>,
    stack: Vec<Stk>,
    ctrls: Vec<Ctrl>,
    ops: Vec<Op>,
    br_table: Vec<u32>,
    catches: Vec<Catch>,
}

pub(crate) fn compile(
    types: &[DefType],
    funcs: &[Func],
    memories: usize,
    tables: &[Table],
    globals: &[Global],
    tags: &[u32],
    type_index: u32,
    reader: &mut Reader<'_>,
) -> Result<Body, Error> {
    let func = func_type(types, type_index)?;
    for ty in func.params.iter().chain(func.results.iter()) {
        require_executable(*ty)?;
    }
    let mut checker = Checker {
        types,
        funcs,
        memories,
        tables,
        globals,
        tags,
        params: func.params.clone(),
        groups: Vec::new(),
        stack: Vec::new(),
        ctrls: Vec::new(),
        ops: Vec::new(),
        br_table: Vec::new(),
        catches: Vec::new(),
    };
    checker.ctrls.push(Ctrl {
        kind: Kind::Func,
        params: Vec::new(),
        results: func.results.clone(),
        height: 0,
        unreachable: false,
        op_at: 0,
        else_at: None,
    });
    checker.parse_locals(reader)?;
    loop {
        if checker.ctrls.is_empty() {
            return Err(Error::malformed(reader.abs(), "trailing instruction"));
        }
        let offset = reader.abs();
        let opcode = reader.u8()?;
        if checker.instruction(reader, offset, opcode)? {
            break;
        }
    }
    Ok(Body {
        locals: checker.groups,
        ops: checker.ops,
        br_table: checker.br_table,
        catches: checker.catches,
    })
}

/// `memory.init` and `data.drop` data indices refer to segments in the data section.
///
/// The data count section is optional. A present count must equal the number
/// of data segments. This check runs after
/// both sections have been decoded and uses the segment vector, not the
/// declared count.
pub(crate) fn check_data_indices(funcs: &[Func], data_count: usize) -> Result<(), Error> {
    for func in funcs {
        let FuncKind::Defined(body) = &func.kind else {
            continue;
        };
        for op in &body.ops {
            let data = match op {
                Op::MemoryInit { data, .. } | Op::DataDrop { data } => data,
                _ => continue,
            };
            let Ok(index) = usize::try_from(*data) else {
                return Err(Error::invalid("data index"));
            };
            if index >= data_count {
                return Err(Error::invalid("data index"));
            }
        }
    }
    Ok(())
}

/// `table.init` and `elem.drop` element indices refer to segments in the
/// element section.
///
/// The check runs after that section has been decoded. A missing or
/// out-of-range index is invalid. The range is checked before the mode.
/// `ElemMode::Active` and `ElemMode::Passive` are valid, including an active
/// segment that instantiation will drop. `ElemMode::Declarative` is
/// `Error::invalid("passive element")`. `elem.drop` empties one segment and
/// does not write the table. `table.init` also requires the segment's element
/// type to match the table. A mismatch is `"type mismatch"` and writes nothing.
pub(crate) fn check_elem_indices(
    funcs: &[Func],
    elements: &[ElemSegment],
    tables: &[Table],
) -> Result<(), Error> {
    for func in funcs {
        let FuncKind::Defined(body) = &func.kind else {
            continue;
        };
        for op in &body.ops {
            let (elem, table) = match op {
                Op::TableInit { elem, table } => (elem, Some(*table)),
                Op::ElemDrop { elem } => (elem, None),
                _ => continue,
            };
            let Ok(index) = usize::try_from(*elem) else {
                return Err(Error::invalid("element index"));
            };
            let Some(segment) = elements.get(index) else {
                return Err(Error::invalid("element index"));
            };
            match segment.mode {
                ElemMode::Active { .. } | ElemMode::Passive => {}
                ElemMode::Declarative => return Err(Error::invalid("passive element")),
            }
            let Some(table) = table else {
                continue;
            };
            let table_ty = tables
                .get(to_index(table)?)
                .ok_or(Error::invalid("table index"))?;
            if table_ty.kind != segment.kind || (!table_ty.nullable && segment.nullable) {
                return Err(Error::invalid("type mismatch"));
            }
        }
    }
    Ok(())
}

fn func_type(types: &[DefType], index: u32) -> Result<&FuncType, Error> {
    match types.get(to_index(index)?).map(|ty| &ty.composite) {
        Some(Composite::Func(func)) => Ok(func),
        Some(_) => Err(Error::invalid("function type")),
        None => Err(Error::invalid("type index")),
    }
}

fn require_num(ty: ValType) -> Result<(), Error> {
    if ty.is_num() {
        Ok(())
    } else {
        Err(Error::unsupported("non-integer value"))
    }
}

/// A function parameter or result may be a number, a funcref, or an exnref.
fn require_executable(ty: ValType) -> Result<(), Error> {
    if ty.is_executable() {
        Ok(())
    } else {
        Err(Error::unsupported("non-integer function"))
    }
}

fn nullable_funcref() -> ValType {
    ValType::Ref(RefType {
        nullable: true,
        heap: HeapType::Abstract(AbstractHeap::Func),
    })
}

fn nonnull_funcref() -> ValType {
    ValType::Ref(RefType {
        nullable: false,
        heap: HeapType::Abstract(AbstractHeap::Func),
    })
}

fn nullable_exnref() -> ValType {
    ValType::Ref(RefType {
        nullable: true,
        heap: HeapType::Abstract(AbstractHeap::Exn),
    })
}

fn nonnull_exnref() -> ValType {
    ValType::Ref(RefType {
        nullable: false,
        heap: HeapType::Abstract(AbstractHeap::Exn),
    })
}

fn externref(nullable: bool) -> ValType {
    ValType::Ref(RefType {
        nullable,
        heap: HeapType::Abstract(AbstractHeap::Extern),
    })
}

fn stk_of(ty: ValType) -> Result<Stk, Error> {
    match ty {
        ValType::I32 => Ok(Stk::I32),
        ValType::I64 => Ok(Stk::I64),
        ValType::F32 => Ok(Stk::F32),
        ValType::F64 => Ok(Stk::F64),
        ValType::Ref(_) if ty == nullable_funcref() => Ok(Stk::FuncRef),
        ValType::Ref(_) if ty == nonnull_funcref() => Ok(Stk::NonNullFuncRef),
        ValType::Ref(_) if ty == nullable_exnref() => Ok(Stk::ExnRef),
        ValType::Ref(_) if ty == nonnull_exnref() => Ok(Stk::NonNullExnRef),
        ValType::Ref(_) if ty == externref(true) => Ok(Stk::ExternRef),
        ValType::Ref(_) if ty == externref(false) => Ok(Stk::NonNullExternRef),
        _ => Err(Error::unsupported("non-integer value")),
    }
}

fn ty_of(stk: Stk) -> Option<ValType> {
    match stk {
        Stk::I32 => Some(ValType::I32),
        Stk::I64 => Some(ValType::I64),
        Stk::F32 => Some(ValType::F32),
        Stk::F64 => Some(ValType::F64),
        Stk::FuncRef => Some(nullable_funcref()),
        Stk::NonNullFuncRef => Some(nonnull_funcref()),
        Stk::ExnRef => Some(nullable_exnref()),
        Stk::NonNullExnRef => Some(nonnull_exnref()),
        Stk::ExternRef => Some(externref(true)),
        Stk::NonNullExternRef => Some(externref(false)),
        Stk::Unknown => None,
    }
}

/// A non-null reference satisfies the nullable form of the same heap type.
fn accepts(actual: Stk, expected: Stk) -> bool {
    actual == Stk::Unknown
        || actual == expected
        || (actual == Stk::NonNullFuncRef && expected == Stk::FuncRef)
        || (actual == Stk::NonNullExnRef && expected == Stk::ExnRef)
        || (actual == Stk::NonNullExternRef && expected == Stk::ExternRef)
}

impl Checker<'_> {
    fn parse_locals(&mut self, reader: &mut Reader<'_>) -> Result<(), Error> {
        let count = reader.vec_len()?;
        self.groups
            .try_reserve(count)
            .map_err(|_| Error::resource("locals"))?;
        let mut total = u32::try_from(self.params.len()).map_err(|_| Error::resource("locals"))?;
        for _ in 0..count {
            let group = reader.u32()?;
            let ty = parse_valtype(reader)?;
            if ty != nullable_funcref() && ty != nullable_exnref() && !ty.is_nullable_externref() {
                require_num(ty)?;
            }
            total = total
                .checked_add(group)
                .ok_or(Error::resource("too many locals"))?;
            self.groups.push(LocalGroup { count: group, ty });
        }
        Ok(())
    }

    fn instruction(
        &mut self,
        reader: &mut Reader<'_>,
        offset: usize,
        opcode: u8,
    ) -> Result<bool, Error> {
        match opcode {
            0x00 => {
                self.ops.push(Op::Unreachable);
                self.mark_unreachable()?;
                Ok(false)
            }
            0x01 => {
                self.ops.push(Op::Nop);
                Ok(false)
            }
            0x02 => {
                let (params, results) = self.block_type(reader)?;
                self.push_block(Kind::Block, params, results)?;
                Ok(false)
            }
            0x03 => {
                let (params, results) = self.block_type(reader)?;
                self.push_block(Kind::Loop, params, results)?;
                Ok(false)
            }
            0x04 => {
                self.pop_expect(ValType::I32)?;
                let (params, results) = self.block_type(reader)?;
                self.push_block(Kind::If, params, results)?;
                Ok(false)
            }
            0x05 => self.finish_else(),
            0x08 => self.throw(reader),
            0x0A => self.throw_ref(),
            0x0B => self.finish_end(),
            0x0C => {
                let label = reader.u32()?;
                self.branch(label, false)?;
                self.ops.push(Op::Br(label));
                Ok(false)
            }
            0x0D => {
                let label = reader.u32()?;
                self.pop_expect(ValType::I32)?;
                let types = self.label_types(label)?;
                self.pop_types(&types)?;
                self.push_types(&types)?;
                self.ops.push(Op::BrIf(label));
                Ok(false)
            }
            0x0E => self.br_table(reader),
            0x0F => {
                let depth = u32::try_from(self.ctrls.len().saturating_sub(1))
                    .map_err(|_| Error::resource("label"))?;
                self.branch(depth, false)?;
                self.ops.push(Op::Return);
                Ok(false)
            }
            0x10 => {
                let index = reader.u32()?;
                self.call(index)?;
                Ok(false)
            }
            0x11 => {
                let type_index = reader.u32()?;
                let table_index = reader.u32()?;
                self.call_indirect(type_index, table_index)?;
                Ok(false)
            }
            0x12 => {
                let index = reader.u32()?;
                self.return_call(index)?;
                Ok(false)
            }
            0x13 => {
                let type_index = reader.u32()?;
                let table_index = reader.u32()?;
                self.return_call_indirect(type_index, table_index)?;
                Ok(false)
            }
            0x14 => {
                let type_index = reader.u32()?;
                self.call_ref(type_index)?;
                Ok(false)
            }
            0x15 => {
                let type_index = reader.u32()?;
                self.return_call_ref(type_index)?;
                Ok(false)
            }
            0x1A => {
                self.pop_any()?;
                self.ops.push(Op::Drop);
                Ok(false)
            }
            0x1B => {
                self.select_untyped()?;
                Ok(false)
            }
            0x1C => {
                self.select_typed(reader)?;
                Ok(false)
            }
            0x1F => self.try_table(reader),
            0x20 => {
                let index = reader.u32()?;
                let ty = self.local_ty(index)?;
                self.push_val(ty)?;
                self.ops.push(Op::LocalGet(index));
                Ok(false)
            }
            0x21 => {
                let index = reader.u32()?;
                let ty = self.local_ty(index)?;
                self.pop_expect(ty)?;
                self.ops.push(Op::LocalSet(index));
                Ok(false)
            }
            0x22 => {
                let index = reader.u32()?;
                let ty = self.local_ty(index)?;
                self.pop_expect(ty)?;
                self.push_val(ty)?;
                self.ops.push(Op::LocalTee(index));
                Ok(false)
            }
            0x23 => {
                let index = reader.u32()?;
                let ty = self.global_ty(index)?;
                self.push_val(ty)?;
                self.ops.push(Op::GlobalGet(index));
                Ok(false)
            }
            0x24 => {
                let index = reader.u32()?;
                let global = self
                    .globals
                    .get(to_index(index)?)
                    .ok_or(Error::invalid("global index"))?;
                if !global.ty.mutable {
                    return Err(Error::invalid("immutable global"));
                }
                self.pop_expect(global.ty.ty)?;
                self.ops.push(Op::GlobalSet(index));
                Ok(false)
            }
            0x25 => self.table_get(reader),
            0x26 => self.table_set(reader),
            0x28..=0x3E => self.memory(reader, opcode),
            0x3F => {
                let index = reader.u32()?;
                self.memory_index(index)?;
                self.push_val(ValType::I32)?;
                self.ops.push(Op::MemorySize(index));
                Ok(false)
            }
            0x40 => {
                let index = reader.u32()?;
                self.memory_index(index)?;
                self.pop_expect(ValType::I32)?;
                self.push_val(ValType::I32)?;
                self.ops.push(Op::MemoryGrow(index));
                Ok(false)
            }
            0x41 => {
                let value = reader.s32()?;
                self.push_val(ValType::I32)?;
                self.ops
                    .push(Op::I32Const(u32::from_ne_bytes(value.to_ne_bytes())));
                Ok(false)
            }
            0x42 => {
                let value = reader.s64()?;
                self.push_val(ValType::I64)?;
                self.ops
                    .push(Op::I64Const(u64::from_ne_bytes(value.to_ne_bytes())));
                Ok(false)
            }
            0x43 => {
                let bits = reader.f32_bits()?;
                self.push_val(ValType::F32)?;
                self.ops.push(Op::F32Const(bits));
                Ok(false)
            }
            0x44 => {
                let bits = reader.f64_bits()?;
                self.push_val(ValType::F64)?;
                self.ops.push(Op::F64Const(bits));
                Ok(false)
            }
            0x45 => self.un(Width::I32, Un::Eqz),
            0x46 => self.cmp(Width::I32, Cmp::Eq),
            0x47 => self.cmp(Width::I32, Cmp::Ne),
            0x48 => self.cmp(Width::I32, Cmp::LtS),
            0x49 => self.cmp(Width::I32, Cmp::LtU),
            0x4A => self.cmp(Width::I32, Cmp::GtS),
            0x4B => self.cmp(Width::I32, Cmp::GtU),
            0x4C => self.cmp(Width::I32, Cmp::LeS),
            0x4D => self.cmp(Width::I32, Cmp::LeU),
            0x4E => self.cmp(Width::I32, Cmp::GeS),
            0x4F => self.cmp(Width::I32, Cmp::GeU),
            0x50 => self.un(Width::I64, Un::Eqz),
            0x51 => self.cmp(Width::I64, Cmp::Eq),
            0x52 => self.cmp(Width::I64, Cmp::Ne),
            0x53 => self.cmp(Width::I64, Cmp::LtS),
            0x54 => self.cmp(Width::I64, Cmp::LtU),
            0x55 => self.cmp(Width::I64, Cmp::GtS),
            0x56 => self.cmp(Width::I64, Cmp::GtU),
            0x57 => self.cmp(Width::I64, Cmp::LeS),
            0x58 => self.cmp(Width::I64, Cmp::LeU),
            0x59 => self.cmp(Width::I64, Cmp::GeS),
            0x5A => self.cmp(Width::I64, Cmp::GeU),
            0x5B => self.fcmp(FloatWidth::F32, FloatCmp::Eq),
            0x5C => self.fcmp(FloatWidth::F32, FloatCmp::Ne),
            0x5D => self.fcmp(FloatWidth::F32, FloatCmp::Lt),
            0x5E => self.fcmp(FloatWidth::F32, FloatCmp::Gt),
            0x5F => self.fcmp(FloatWidth::F32, FloatCmp::Le),
            0x60 => self.fcmp(FloatWidth::F32, FloatCmp::Ge),
            0x61 => self.fcmp(FloatWidth::F64, FloatCmp::Eq),
            0x62 => self.fcmp(FloatWidth::F64, FloatCmp::Ne),
            0x63 => self.fcmp(FloatWidth::F64, FloatCmp::Lt),
            0x64 => self.fcmp(FloatWidth::F64, FloatCmp::Gt),
            0x65 => self.fcmp(FloatWidth::F64, FloatCmp::Le),
            0x66 => self.fcmp(FloatWidth::F64, FloatCmp::Ge),
            0x67 => self.un(Width::I32, Un::Clz),
            0x68 => self.un(Width::I32, Un::Ctz),
            0x69 => self.un(Width::I32, Un::Popcnt),
            0x6A => self.bin(Width::I32, Bin::Add),
            0x6B => self.bin(Width::I32, Bin::Sub),
            0x6C => self.bin(Width::I32, Bin::Mul),
            0x6D => self.bin(Width::I32, Bin::DivS),
            0x6E => self.bin(Width::I32, Bin::DivU),
            0x6F => self.bin(Width::I32, Bin::RemS),
            0x70 => self.bin(Width::I32, Bin::RemU),
            0x71 => self.bin(Width::I32, Bin::And),
            0x72 => self.bin(Width::I32, Bin::Or),
            0x73 => self.bin(Width::I32, Bin::Xor),
            0x74 => self.bin(Width::I32, Bin::Shl),
            0x75 => self.bin(Width::I32, Bin::ShrS),
            0x76 => self.bin(Width::I32, Bin::ShrU),
            0x77 => self.bin(Width::I32, Bin::Rotl),
            0x78 => self.bin(Width::I32, Bin::Rotr),
            0x79 => self.un(Width::I64, Un::Clz),
            0x7A => self.un(Width::I64, Un::Ctz),
            0x7B => self.un(Width::I64, Un::Popcnt),
            0x7C => self.bin(Width::I64, Bin::Add),
            0x7D => self.bin(Width::I64, Bin::Sub),
            0x7E => self.bin(Width::I64, Bin::Mul),
            0x7F => self.bin(Width::I64, Bin::DivS),
            0x80 => self.bin(Width::I64, Bin::DivU),
            0x81 => self.bin(Width::I64, Bin::RemS),
            0x82 => self.bin(Width::I64, Bin::RemU),
            0x83 => self.bin(Width::I64, Bin::And),
            0x84 => self.bin(Width::I64, Bin::Or),
            0x85 => self.bin(Width::I64, Bin::Xor),
            0x86 => self.bin(Width::I64, Bin::Shl),
            0x87 => self.bin(Width::I64, Bin::ShrS),
            0x88 => self.bin(Width::I64, Bin::ShrU),
            0x89 => self.bin(Width::I64, Bin::Rotl),
            0x8A => self.bin(Width::I64, Bin::Rotr),
            0x8B => self.f_un(FloatWidth::F32, FloatUn::Abs),
            0x8C => self.f_un(FloatWidth::F32, FloatUn::Neg),
            0x8D => self.f_un(FloatWidth::F32, FloatUn::Ceil),
            0x8E => self.f_un(FloatWidth::F32, FloatUn::Floor),
            0x8F => self.f_un(FloatWidth::F32, FloatUn::Trunc),
            0x90 => self.f_un(FloatWidth::F32, FloatUn::Nearest),
            0x91 => self.f_un(FloatWidth::F32, FloatUn::Sqrt),
            0x92 => self.fbin(FloatWidth::F32, FloatBin::Add),
            0x93 => self.fbin(FloatWidth::F32, FloatBin::Sub),
            0x94 => self.fbin(FloatWidth::F32, FloatBin::Mul),
            0x95 => self.fbin(FloatWidth::F32, FloatBin::Div),
            0x96 => self.fbin(FloatWidth::F32, FloatBin::Min),
            0x97 => self.fbin(FloatWidth::F32, FloatBin::Max),
            0x98 => self.fbin(FloatWidth::F32, FloatBin::CopySign),
            0x99 => self.f_un(FloatWidth::F64, FloatUn::Abs),
            0x9A => self.f_un(FloatWidth::F64, FloatUn::Neg),
            0x9B => self.f_un(FloatWidth::F64, FloatUn::Ceil),
            0x9C => self.f_un(FloatWidth::F64, FloatUn::Floor),
            0x9D => self.f_un(FloatWidth::F64, FloatUn::Trunc),
            0x9E => self.f_un(FloatWidth::F64, FloatUn::Nearest),
            0x9F => self.f_un(FloatWidth::F64, FloatUn::Sqrt),
            0xA0 => self.fbin(FloatWidth::F64, FloatBin::Add),
            0xA1 => self.fbin(FloatWidth::F64, FloatBin::Sub),
            0xA2 => self.fbin(FloatWidth::F64, FloatBin::Mul),
            0xA3 => self.fbin(FloatWidth::F64, FloatBin::Div),
            0xA4 => self.fbin(FloatWidth::F64, FloatBin::Min),
            0xA5 => self.fbin(FloatWidth::F64, FloatBin::Max),
            0xA6 => self.fbin(FloatWidth::F64, FloatBin::CopySign),
            0xA7 => self.cvt(Cvt::WrapI64),
            0xA8 => self.cvt(Cvt::I32TruncF32S),
            0xA9 => self.cvt(Cvt::I32TruncF32U),
            0xAA => self.cvt(Cvt::I32TruncF64S),
            0xAB => self.cvt(Cvt::I32TruncF64U),
            0xAC => self.cvt(Cvt::ExtendI32S),
            0xAD => self.cvt(Cvt::ExtendI32U),
            0xAE => self.cvt(Cvt::I64TruncF32S),
            0xAF => self.cvt(Cvt::I64TruncF32U),
            0xB0 => self.cvt(Cvt::I64TruncF64S),
            0xB1 => self.cvt(Cvt::I64TruncF64U),
            0xB2 => self.cvt(Cvt::F32ConvertI32S),
            0xB3 => self.cvt(Cvt::F32ConvertI32U),
            0xB4 => self.cvt(Cvt::F32ConvertI64S),
            0xB5 => self.cvt(Cvt::F32ConvertI64U),
            0xB6 => self.cvt(Cvt::F32DemoteF64),
            0xB7 => self.cvt(Cvt::F64ConvertI32S),
            0xB8 => self.cvt(Cvt::F64ConvertI32U),
            0xB9 => self.cvt(Cvt::F64ConvertI64S),
            0xBA => self.cvt(Cvt::F64ConvertI64U),
            0xBB => self.cvt(Cvt::F64PromoteF32),
            0xBC => self.cvt(Cvt::I32ReinterpretF32),
            0xBD => self.cvt(Cvt::I64ReinterpretF64),
            0xBE => self.cvt(Cvt::F32ReinterpretI32),
            0xBF => self.cvt(Cvt::F64ReinterpretI64),
            0xC0 => self.cvt(Cvt::I32Extend8S),
            0xC1 => self.cvt(Cvt::I32Extend16S),
            0xC2 => self.cvt(Cvt::I64Extend8S),
            0xC3 => self.cvt(Cvt::I64Extend16S),
            0xC4 => self.cvt(Cvt::I64Extend32S),
            0xD0 => self.ref_null(reader),
            0xD1 => self.ref_is_null(),
            0xD2 => self.ref_func(reader),
            0xD4 => self.ref_as_non_null(),
            0xD5 => self.br_on_null(reader),
            0xD6 => self.br_on_non_null(reader),
            0xFC => self.trunc_sat(reader),
            byte if unsupported_opcode(byte) => Err(Error::unsupported("instruction")),
            _ => Err(Error::malformed(offset, "opcode")),
        }
    }

    /// Spec: WebAssembly 3.0 §5.4.2 (Control Instructions, block types).
    fn block_type(&self, reader: &mut Reader<'_>) -> Result<(Vec<ValType>, Vec<ValType>), Error> {
        let offset = reader.abs();
        match reader.peek()? {
            0x40 => {
                reader.u8()?;
                Ok((Vec::new(), Vec::new()))
            }
            0x63 | 0x64 | 0x69..=0x74 | 0x7B..=0x7F => {
                let ty = parse_valtype(reader)?;
                require_executable(ty)?;
                Ok((Vec::new(), vec![ty]))
            }
            _ => {
                let index = u32::try_from(reader.s33()?)
                    .map_err(|_| Error::malformed(offset, "block type"))?;
                let func = func_type(self.types, index)?;
                for ty in func.params.iter().chain(func.results.iter()) {
                    stk_of(*ty)?;
                }
                Ok((func.params.clone(), func.results.clone()))
            }
        }
    }

    fn push_block(
        &mut self,
        kind: Kind,
        params: Vec<ValType>,
        results: Vec<ValType>,
    ) -> Result<(), Error> {
        self.pop_types(&params)?;
        let height = self.stack.len();
        let op_at = self.ops.len();
        let param_count = count_u32(params.len())?;
        let result_count = count_u32(results.len())?;
        let op = match kind {
            Kind::Block => Op::Block {
                params: param_count,
                results: result_count,
                end: 0,
            },
            Kind::Loop => Op::Loop {
                params: param_count,
                results: result_count,
                end: 0,
            },
            Kind::If => Op::If {
                params: param_count,
                results: result_count,
                else_at: 0,
                end: 0,
                has_else: false,
            },
            Kind::Try => Op::TryTable {
                params: param_count,
                results: result_count,
                end: 0,
                catch_start: 0,
                catch_len: 0,
            },
            Kind::Func => return Err(Error::broken("block")),
        };
        self.ops.push(op);
        self.ctrls.push(Ctrl {
            kind,
            params: params.clone(),
            results,
            height,
            unreachable: false,
            op_at,
            else_at: None,
        });
        self.push_types(&params)?;
        Ok(())
    }

    fn finish_else(&mut self) -> Result<bool, Error> {
        let Some(ctrl) = self.ctrls.last() else {
            return Err(Error::broken("control"));
        };
        if ctrl.kind != Kind::If || ctrl.else_at.is_some() {
            return Err(Error::invalid("else"));
        }
        let results = ctrl.results.clone();
        let params = ctrl.params.clone();
        let height = ctrl.height;
        let op_at = ctrl.op_at;
        self.pop_types(&results)?;
        if self.stack.len() != height {
            return Err(Error::invalid("type mismatch"));
        }
        let else_at = count_u32(self.ops.len())?;
        self.ops.push(Op::Else);
        match self.ops.get_mut(op_at) {
            Some(Op::If {
                else_at: slot,
                has_else,
                ..
            }) => {
                *slot = else_at;
                *has_else = true;
            }
            _ => return Err(Error::broken("if")),
        }
        let ctrl = self.ctrls.last_mut().ok_or(Error::broken("control"))?;
        ctrl.else_at = Some(else_at);
        ctrl.unreachable = false;
        self.stack.truncate(height);
        self.push_types(&params)?;
        Ok(false)
    }

    fn finish_end(&mut self) -> Result<bool, Error> {
        let Some(ctrl) = self.ctrls.last() else {
            return Err(Error::broken("control"));
        };
        if ctrl.kind == Kind::If && ctrl.else_at.is_none() && ctrl.params != ctrl.results {
            return Err(Error::invalid("if without else"));
        }
        let results = ctrl.results.clone();
        let height = ctrl.height;
        let kind = ctrl.kind;
        let op_at = ctrl.op_at;
        self.pop_types(&results)?;
        if self.stack.len() != height {
            return Err(Error::invalid("type mismatch"));
        }
        self.ctrls.pop();
        let end = count_u32(self.ops.len())?;
        self.ops.push(Op::End);
        if kind == Kind::Func {
            return Ok(true);
        }
        match self.ops.get_mut(op_at) {
            Some(
                Op::Block { end: slot, .. }
                | Op::Loop { end: slot, .. }
                | Op::If { end: slot, .. }
                | Op::TryTable { end: slot, .. },
            ) => *slot = end,
            _ => return Err(Error::broken("block")),
        }
        self.push_types(&results)?;
        Ok(false)
    }

    fn branch(&mut self, label: u32, keep: bool) -> Result<(), Error> {
        let types = self.label_types(label)?;
        self.pop_types(&types)?;
        if keep {
            self.push_types(&types)?;
        } else {
            self.mark_unreachable()?;
        }
        Ok(())
    }

    fn br_table(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let count = reader.vec_len()?;
        let start = count_u32(self.br_table.len())?;
        self.br_table
            .try_reserve(count)
            .map_err(|_| Error::resource("br_table"))?;
        for _ in 0..count {
            self.br_table.push(reader.u32()?);
        }
        let default = reader.u32()?;
        let expected = self.label_types(default)?;
        let start_at = to_index(start)?;
        let labels = self
            .br_table
            .get(start_at..)
            .ok_or(Error::broken("br_table"))?
            .to_vec();
        for label in labels {
            if self.label_types(label)? != expected {
                return Err(Error::invalid("br_table type"));
            }
        }
        self.pop_expect(ValType::I32)?;
        self.pop_types(&expected)?;
        self.mark_unreachable()?;
        let len = count_u32(count)?;
        self.ops.push(Op::BrTable {
            start,
            len,
            default,
        });
        Ok(false)
    }

    /// `throw`. Pops the tag parameters and makes the stack unreachable.
    ///
    /// A `try_table` catch handles the tag at execution. Instructions after
    /// `throw` are validated and do not run.
    fn throw(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let index = reader.u32()?;
        let type_index = self
            .tags
            .get(to_index(index)?)
            .copied()
            .ok_or(Error::invalid("tag index"))?;
        let params = func_type(self.types, type_index)?.params.clone();
        for ty in &params {
            require_executable(*ty)?;
        }
        self.pop_types(&params)?;
        self.ops.push(Op::Throw(index));
        self.mark_unreachable()?;
        Ok(false)
    }

    /// `throw_ref`. Pops one exnref and makes the stack unreachable.
    ///
    /// A `try_table` catch handles the exception at execution. A null exnref
    /// traps there. Instructions after `throw_ref` are validated and do
    /// not run.
    fn throw_ref(&mut self) -> Result<bool, Error> {
        self.pop_expect(nullable_exnref())?;
        self.ops.push(Op::ThrowRef);
        self.mark_unreachable()?;
        Ok(false)
    }

    /// `try_table`. Opens a block, then reads its handlers.
    ///
    /// Label 0 is this block. A `catch` label's types must equal the tag's
    /// parameters. A `catch_ref` label's types must equal those parameters
    /// plus one non-null exnref. A `catch_all` label's types must be empty.
    /// A `catch_all_ref` label's types must be one non-null exnref.
    fn try_table(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let (params, results) = self.block_type(reader)?;
        self.push_block(Kind::Try, params, results)?;
        let count = reader.vec_len()?;
        let start = count_u32(self.catches.len())?;
        self.catches
            .try_reserve(count)
            .map_err(|_| Error::resource("catch"))?;
        for _ in 0..count {
            let offset = reader.abs();
            match reader.u8()? {
                0x00 => {
                    let tag = reader.u32()?;
                    let label = reader.u32()?;
                    let params = self.tag_params(tag)?;
                    if self.label_types(label)? != params {
                        return Err(Error::invalid("catch type"));
                    }
                    self.catches.push(Catch::Tag { tag, label });
                }
                0x01 => {
                    let tag = reader.u32()?;
                    let label = reader.u32()?;
                    let mut expected = self.tag_params(tag)?;
                    expected.push(nonnull_exnref());
                    if self.label_types(label)? != expected {
                        return Err(Error::invalid("catch type"));
                    }
                    self.catches.push(Catch::Ref { tag, label });
                }
                0x02 => {
                    let label = reader.u32()?;
                    if !self.label_types(label)?.is_empty() {
                        return Err(Error::invalid("catch type"));
                    }
                    self.catches.push(Catch::All { label });
                }
                0x03 => {
                    let label = reader.u32()?;
                    if self.label_types(label)?.as_slice() != [nonnull_exnref()] {
                        return Err(Error::invalid("catch type"));
                    }
                    self.catches.push(Catch::AllRef { label });
                }
                _ => return Err(Error::malformed(offset, "catch")),
            }
        }
        let len = count_u32(count)?;
        let op_at = self.ctrls.last().ok_or(Error::broken("try_table"))?.op_at;
        match self.ops.get_mut(op_at) {
            Some(Op::TryTable {
                catch_start,
                catch_len,
                ..
            }) => {
                *catch_start = start;
                *catch_len = len;
            }
            _ => return Err(Error::broken("try_table")),
        }
        Ok(false)
    }

    fn tag_params(&self, index: u32) -> Result<Vec<ValType>, Error> {
        let type_index = self
            .tags
            .get(to_index(index)?)
            .copied()
            .ok_or(Error::invalid("tag index"))?;
        Ok(func_type(self.types, type_index)?.params.clone())
    }

    fn call(&mut self, index: u32) -> Result<(), Error> {
        let type_index = self
            .funcs
            .get(to_index(index)?)
            .ok_or(Error::invalid("function index"))?
            .type_index;
        let sig = func_type(self.types, type_index)?;
        let params = sig.params.clone();
        let results = sig.results.clone();
        for ty in params.iter().chain(results.iter()) {
            require_executable(*ty)?;
        }
        self.pop_types(&params)?;
        self.push_types(&results)?;
        self.ops.push(Op::Call(index));
        Ok(())
    }

    fn return_call(&mut self, index: u32) -> Result<(), Error> {
        let type_index = self
            .funcs
            .get(to_index(index)?)
            .ok_or(Error::invalid("function index"))?
            .type_index;
        let sig = func_type(self.types, type_index)?;
        for ty in sig.params.iter().chain(sig.results.iter()) {
            require_executable(*ty)?;
        }
        let params = sig.params.clone();
        let results = sig.results.clone();
        self.pop_types(&params)?;
        self.same_func_results(&results)?;
        self.mark_unreachable()?;
        self.ops.push(Op::ReturnCall(index));
        Ok(())
    }

    fn call_indirect(&mut self, type_index: u32, table_index: u32) -> Result<(), Error> {
        if self.elem_kind(table_index)? != ElemKind::Func {
            return Err(Error::invalid("type mismatch"));
        }
        let sig = func_type(self.types, type_index)?;
        if sig
            .params
            .iter()
            .chain(sig.results.iter())
            .any(|ty| !ty.is_executable())
        {
            return Err(Error::unsupported("non-integer function"));
        }
        let params = sig.params.clone();
        let results = sig.results.clone();
        self.pop_expect(ValType::I32)?;
        self.pop_types(&params)?;
        self.push_types(&results)?;
        self.ops.push(Op::CallIndirect {
            type_index,
            table_index,
        });
        Ok(())
    }

    fn return_call_indirect(&mut self, type_index: u32, table_index: u32) -> Result<(), Error> {
        if self.elem_kind(table_index)? != ElemKind::Func {
            return Err(Error::invalid("type mismatch"));
        }
        let sig = func_type(self.types, type_index)?;
        if sig
            .params
            .iter()
            .chain(sig.results.iter())
            .any(|ty| !ty.is_executable())
        {
            return Err(Error::unsupported("non-integer function"));
        }
        let params = sig.params.clone();
        let results = sig.results.clone();
        self.pop_expect(ValType::I32)?;
        self.pop_types(&params)?;
        self.same_func_results(&results)?;
        self.mark_unreachable()?;
        self.ops.push(Op::ReturnCallIndirect {
            type_index,
            table_index,
        });
        Ok(())
    }

    /// `call_ref`. Pops a nullable funcref, then the parameters, and pushes the results.
    ///
    /// There is no table index. The signature must use executable value types.
    fn call_ref(&mut self, type_index: u32) -> Result<(), Error> {
        let sig = func_type(self.types, type_index)?;
        if sig
            .params
            .iter()
            .chain(sig.results.iter())
            .any(|ty| !ty.is_executable())
        {
            return Err(Error::unsupported("non-integer function"));
        }
        let params = sig.params.clone();
        let results = sig.results.clone();
        self.pop_expect(nullable_funcref())?;
        self.pop_types(&params)?;
        self.push_types(&results)?;
        self.ops.push(Op::CallRef { type_index });
        Ok(())
    }

    /// `return_call_ref`. Pops a nullable funcref, then the parameters.
    ///
    /// The results must match this function. The stack is unreachable afterward,
    /// so instructions after the tail call do not run. There is no table index.
    fn return_call_ref(&mut self, type_index: u32) -> Result<(), Error> {
        let sig = func_type(self.types, type_index)?;
        if sig
            .params
            .iter()
            .chain(sig.results.iter())
            .any(|ty| !ty.is_executable())
        {
            return Err(Error::unsupported("non-integer function"));
        }
        let params = sig.params.clone();
        let results = sig.results.clone();
        self.pop_expect(nullable_funcref())?;
        self.pop_types(&params)?;
        self.same_func_results(&results)?;
        self.mark_unreachable()?;
        self.ops.push(Op::ReturnCallRef { type_index });
        Ok(())
    }

    fn same_func_results(&self, results: &[ValType]) -> Result<(), Error> {
        let Some(ctrl) = self.ctrls.first() else {
            return Err(Error::broken("control"));
        };
        if ctrl.kind != Kind::Func {
            return Err(Error::broken("control"));
        }
        if ctrl.results != results {
            return Err(Error::invalid("type mismatch"));
        }
        Ok(())
    }

    fn select_untyped(&mut self) -> Result<(), Error> {
        self.pop_expect(ValType::I32)?;
        let left = self.pop_stk()?;
        let right = self.pop_stk()?;
        if matches!(
            left,
            Stk::FuncRef
                | Stk::NonNullFuncRef
                | Stk::ExnRef
                | Stk::NonNullExnRef
                | Stk::ExternRef
                | Stk::NonNullExternRef
        ) || matches!(
            right,
            Stk::FuncRef
                | Stk::NonNullFuncRef
                | Stk::ExnRef
                | Stk::NonNullExnRef
                | Stk::ExternRef
                | Stk::NonNullExternRef
        ) {
            return Err(Error::invalid("type mismatch"));
        }
        let result = match (left, right) {
            (Stk::Unknown, other) | (other, Stk::Unknown) => other,
            (left, right) if left == right => left,
            _ => return Err(Error::invalid("type mismatch")),
        };
        match ty_of(result) {
            Some(ty) => self.push_val(ty)?,
            None => self.stack.push(Stk::Unknown),
        }
        self.ops.push(Op::Select);
        Ok(())
    }

    /// `select` with one result type.
    ///
    /// The type may be a number, a funcref, or an exnref. Untyped `select`
    /// still rejects a reference. Any other non-numeric type is rejected.
    fn select_typed(&mut self, reader: &mut Reader<'_>) -> Result<(), Error> {
        let count = reader.vec_len()?;
        if count != 1 {
            return Err(Error::invalid("select type"));
        }
        let ty = parse_valtype(reader)?;
        stk_of(ty)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ty)?;
        self.pop_expect(ty)?;
        self.push_val(ty)?;
        self.ops.push(Op::Select);
        Ok(())
    }

    fn memory(&mut self, reader: &mut Reader<'_>, opcode: u8) -> Result<bool, Error> {
        let op = mem_op(opcode).ok_or(Error::unsupported("instruction"))?;
        let (mem, offset) = self.memarg(reader, op.access_size())?;
        let ty = mem_val(op);
        if op.is_store() {
            self.pop_expect(ty)?;
        }
        self.pop_expect(ValType::I32)?;
        if !op.is_store() {
            self.push_val(ty)?;
        }
        self.ops.push(Op::Mem { op, mem, offset });
        Ok(false)
    }

    /// Decode a load/store memory argument.
    ///
    /// Spec: WebAssembly 3.0 §5.4.5 (Memory Instructions). Bit 6 of the
    /// flags value is the multi-memory flag: values below `0x40` encode no
    /// memory index and use memory 0; values `0x40..0x7F` encode an explicit
    /// `memidx` before the offset. Values at or above `0x80` have no binary
    /// grammar production and are malformed.
    fn memarg(&self, reader: &mut Reader<'_>, access: u32) -> Result<(u32, u32), Error> {
        let at = reader.abs();
        let flags = reader.u32()?;
        if flags >= 128 {
            return Err(Error::malformed(at, "memory immediate"));
        }
        let (align, mem) = if flags >= 64 {
            (flags - 64, reader.u32()?)
        } else {
            (flags, 0)
        };
        let offset = reader.u64()?;
        self.memory_index(mem)?;
        if !alignment_ok(align, access) {
            return Err(Error::invalid("alignment"));
        }
        if offset > u64::from(u32::MAX) {
            return Err(Error::invalid("memory offset"));
        }
        let offset = u32::try_from(offset).map_err(|_| Error::invalid("memory offset"))?;
        Ok((mem, offset))
    }

    fn memory_index(&self, index: u32) -> Result<(), Error> {
        if to_index(index)? < self.memories {
            Ok(())
        } else {
            Err(Error::invalid("memory index"))
        }
    }

    fn local_ty(&self, index: u32) -> Result<ValType, Error> {
        let mut remaining = index;
        let param_count =
            u32::try_from(self.params.len()).map_err(|_| Error::invalid("local index"))?;
        if remaining < param_count {
            return self
                .params
                .get(to_index(remaining)?)
                .copied()
                .ok_or(Error::invalid("local index"));
        }
        remaining -= param_count;
        for group in &self.groups {
            if group.count == 0 {
                continue;
            }
            if remaining < group.count {
                return Ok(group.ty);
            }
            remaining -= group.count;
        }
        Err(Error::invalid("local index"))
    }

    fn global_ty(&self, index: u32) -> Result<ValType, Error> {
        self.globals
            .get(to_index(index)?)
            .map(|global| global.ty.ty)
            .ok_or(Error::invalid("global index"))
    }

    fn label_types(&self, depth: u32) -> Result<Vec<ValType>, Error> {
        let index = self.ctrl_index(depth)?;
        let ctrl = self.ctrls.get(index).ok_or(Error::broken("control"))?;
        if ctrl.kind == Kind::Loop {
            Ok(ctrl.params.clone())
        } else {
            Ok(ctrl.results.clone())
        }
    }

    fn ctrl_index(&self, depth: u32) -> Result<usize, Error> {
        let depth = to_index(depth).map_err(|_| Error::invalid("unknown label"))?;
        self.ctrls
            .len()
            .checked_sub(depth)
            .and_then(|len| len.checked_sub(1))
            .ok_or(Error::invalid("unknown label"))
    }

    fn pop_expect(&mut self, expected: ValType) -> Result<(), Error> {
        let actual = self.pop_stk()?;
        if accepts(actual, stk_of(expected)?) {
            Ok(())
        } else {
            Err(Error::invalid("type mismatch"))
        }
    }

    fn pop_stk(&mut self) -> Result<Stk, Error> {
        let (height, unreachable) = {
            let ctrl = self.ctrls.last().ok_or(Error::broken("control"))?;
            (ctrl.height, ctrl.unreachable)
        };
        if self.stack.len() == height {
            if unreachable {
                return Ok(Stk::Unknown);
            }
            return Err(Error::invalid("type mismatch"));
        }
        self.stack.pop().ok_or(Error::invalid("type mismatch"))
    }

    fn pop_any(&mut self) -> Result<(), Error> {
        let _ = self.pop_stk()?;
        Ok(())
    }

    fn pop_types(&mut self, types: &[ValType]) -> Result<(), Error> {
        for ty in types.iter().rev() {
            self.pop_expect(*ty)?;
        }
        Ok(())
    }

    fn push_val(&mut self, ty: ValType) -> Result<(), Error> {
        self.stack.push(stk_of(ty)?);
        Ok(())
    }

    fn push_types(&mut self, types: &[ValType]) -> Result<(), Error> {
        for ty in types {
            self.push_val(*ty)?;
        }
        Ok(())
    }

    fn mark_unreachable(&mut self) -> Result<(), Error> {
        let height = self.ctrls.last().ok_or(Error::broken("control"))?.height;
        self.stack.truncate(height);
        self.ctrls
            .last_mut()
            .ok_or(Error::broken("control"))?
            .unreachable = true;
        Ok(())
    }

    fn bin(&mut self, width: Width, op: Bin) -> Result<bool, Error> {
        let ty = width_ty(width);
        self.pop_expect(ty)?;
        self.pop_expect(ty)?;
        self.push_val(ty)?;
        self.ops.push(Op::Binary(width, op));
        Ok(false)
    }

    fn cmp(&mut self, width: Width, op: Cmp) -> Result<bool, Error> {
        let ty = width_ty(width);
        self.pop_expect(ty)?;
        self.pop_expect(ty)?;
        self.push_val(ValType::I32)?;
        self.ops.push(Op::Compare(width, op));
        Ok(false)
    }

    fn un(&mut self, width: Width, op: Un) -> Result<bool, Error> {
        let ty = width_ty(width);
        self.pop_expect(ty)?;
        let result = if op == Un::Eqz { ValType::I32 } else { ty };
        self.push_val(result)?;
        self.ops.push(Op::Unary(width, op));
        Ok(false)
    }

    fn fbin(&mut self, width: FloatWidth, op: FloatBin) -> Result<bool, Error> {
        let ty = float_ty(width);
        self.pop_expect(ty)?;
        self.pop_expect(ty)?;
        self.push_val(ty)?;
        self.ops.push(Op::FloatBinary(width, op));
        Ok(false)
    }

    fn f_un(&mut self, width: FloatWidth, op: FloatUn) -> Result<bool, Error> {
        let ty = float_ty(width);
        self.pop_expect(ty)?;
        self.push_val(ty)?;
        self.ops.push(Op::FloatUnary(width, op));
        Ok(false)
    }

    fn fcmp(&mut self, width: FloatWidth, op: FloatCmp) -> Result<bool, Error> {
        let ty = float_ty(width);
        self.pop_expect(ty)?;
        self.pop_expect(ty)?;
        self.push_val(ValType::I32)?;
        self.ops.push(Op::FloatCompare(width, op));
        Ok(false)
    }

    fn cvt(&mut self, op: Cvt) -> Result<bool, Error> {
        let (from, to) = match op {
            Cvt::WrapI64 => (ValType::I64, ValType::I32),
            Cvt::ExtendI32S | Cvt::ExtendI32U => (ValType::I32, ValType::I64),
            Cvt::I32Extend8S | Cvt::I32Extend16S => (ValType::I32, ValType::I32),
            Cvt::I64Extend8S | Cvt::I64Extend16S | Cvt::I64Extend32S => {
                (ValType::I64, ValType::I64)
            }
            Cvt::F32ConvertI32S | Cvt::F32ConvertI32U | Cvt::F32ReinterpretI32 => {
                (ValType::I32, ValType::F32)
            }
            Cvt::F32ConvertI64S | Cvt::F32ConvertI64U => (ValType::I64, ValType::F32),
            Cvt::F32DemoteF64 => (ValType::F64, ValType::F32),
            Cvt::F64ConvertI32S | Cvt::F64ConvertI32U => (ValType::I32, ValType::F64),
            Cvt::F64ConvertI64S | Cvt::F64ConvertI64U | Cvt::F64ReinterpretI64 => {
                (ValType::I64, ValType::F64)
            }
            Cvt::F64PromoteF32 => (ValType::F32, ValType::F64),
            Cvt::I32ReinterpretF32 => (ValType::F32, ValType::I32),
            Cvt::I64ReinterpretF64 => (ValType::F64, ValType::I64),
            Cvt::I32TruncF32S | Cvt::I32TruncF32U | Cvt::I32TruncSatF32S | Cvt::I32TruncSatF32U => {
                (ValType::F32, ValType::I32)
            }
            Cvt::I32TruncF64S | Cvt::I32TruncF64U | Cvt::I32TruncSatF64S | Cvt::I32TruncSatF64U => {
                (ValType::F64, ValType::I32)
            }
            Cvt::I64TruncF32S | Cvt::I64TruncF32U | Cvt::I64TruncSatF32S | Cvt::I64TruncSatF32U => {
                (ValType::F32, ValType::I64)
            }
            Cvt::I64TruncF64S | Cvt::I64TruncF64U | Cvt::I64TruncSatF64S | Cvt::I64TruncSatF64U => {
                (ValType::F64, ValType::I64)
            }
        };
        self.pop_expect(from)?;
        self.push_val(to)?;
        self.ops.push(Op::Convert(op));
        Ok(false)
    }

    /// Spec: WebAssembly 3.0 `trunc_sat_s` and `trunc_sat_u` (`0xFC` `0x00`–`0x07`),
    /// `memory.init` (`0x08`), `data.drop` (`0x09`), `memory.copy` (`0x0A`),
    /// `memory.fill` (`0x0B`), `table.init` (`0x0C`), `elem.drop` (`0x0D`),
    /// `table.copy` (`0x0E`), `table.grow` (`0x0F`), `table.size` (`0x10`),
    /// and `table.fill` (`0x11`). `table.size` returns the selected table's
    /// length and does not pop the stack. `table.grow` appends slots of that
    /// table's element type and returns the old length. A negative delta, an
    /// overflow, a new length above the declared maximum, or a failed
    /// reservation returns `-1` and writes nothing. `table.fill` writes a range
    /// of that element type and does not grow the table. `table.init` pops three
    /// `i32`s and pushes nothing.
    /// `table.copy` copies slots within or between tables, including an overlapping
    /// range, and does not grow it. It pops three `i32`s and pushes nothing.
    /// `elem.drop` empties one segment and does not write the table. It does
    /// not pop the type stack. Passive element prefix `0x01` is stored and
    /// copied only by `table.init`. Prefix `0x03` is declarative. It is not
    /// copied. `table.init` and `elem.drop` reject it. Prefix `0x04` is active
    /// on table 0. Each init expression is `ref.func`, nullable `ref.null`, or `global.get` of an immutable nullable funcref.
    /// Prefix `0x05` is a passive segment of those expressions or of nullable
    /// externref expressions. Prefix `0x06` selects an existing table of the
    /// same element type. Prefix
    /// `0x07` is declarative. It is not copied. `table.init` and `elem.drop`
    /// reject it. `ref.null` writes a null slot. An element offset `ref.null`
    /// stays unsupported. An active element segment is dropped after its
    /// instantiation copy. `data.drop` empties one segment and does not write
    /// memory. Any other immediate stays unsupported. A missing immediate, or
    /// a missing `table.size`, `table.init`, `elem.drop`, `table.copy`,
    /// `table.grow`, or `table.fill` index, is malformed.
    fn trunc_sat(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        match reader.u32()? {
            0x00 => self.cvt(Cvt::I32TruncSatF32S),
            0x01 => self.cvt(Cvt::I32TruncSatF32U),
            0x02 => self.cvt(Cvt::I32TruncSatF64S),
            0x03 => self.cvt(Cvt::I32TruncSatF64U),
            0x04 => self.cvt(Cvt::I64TruncSatF32S),
            0x05 => self.cvt(Cvt::I64TruncSatF32U),
            0x06 => self.cvt(Cvt::I64TruncSatF64S),
            0x07 => self.cvt(Cvt::I64TruncSatF64U),
            0x08 => self.memory_init(reader),
            0x09 => self.data_drop(reader),
            0x0A => self.memory_copy(reader),
            0x0B => self.memory_fill(reader),
            0x0C => self.table_init(reader),
            0x0D => self.elem_drop(reader),
            0x0E => self.table_copy(reader),
            0x0F => self.table_grow(reader),
            0x10 => self.table_size(reader),
            0x11 => self.table_fill(reader),
            _ => Err(Error::unsupported("instruction")),
        }
    }

    /// `table.init`: element index, then table index. Stack is `n`, `src`, `dest`.
    ///
    /// Spec: WebAssembly 3.0 §3.3.6 (`table.init`).
    /// The table must exist. The element index is checked after its section is decoded.
    /// An in-range active or passive segment is valid. A declarative segment is
    /// rejected there. Nothing is pushed.
    fn table_init(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let elem = reader.u32()?;
        let table = reader.u32()?;
        self.elem_kind(table)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.ops.push(Op::TableInit { elem, table });
        Ok(false)
    }

    /// `elem.drop`: one element index. The type stack is unchanged and the table is not written.
    ///
    /// The element index is checked after the element section is decoded. An
    /// in-range active or passive segment is valid. A declarative segment is
    /// rejected there. Nothing is pushed.
    fn elem_drop(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let elem = reader.u32()?;
        self.ops.push(Op::ElemDrop { elem });
        Ok(false)
    }

    /// `table.copy`: destination table, then source table. Stack is `n`, `src`, `dest`.
    ///
    /// Spec: WebAssembly 3.0 §3.3.6 (`table.copy`).
    /// Both tables must exist. The source reference type must match the
    /// destination: a non-null table may copy into the nullable table of the
    /// same heap, and a nullable table does not match a non-null table. A
    /// funcref table and an externref table are `"type mismatch"` and write
    /// nothing. The copy may overlap within one table and does not grow either
    /// table. Nothing is pushed.
    fn table_copy(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let dst = reader.u32()?;
        let src = reader.u32()?;
        let dst_table = self
            .tables
            .get(to_index(dst)?)
            .ok_or(Error::invalid("table index"))?;
        let src_table = self
            .tables
            .get(to_index(src)?)
            .ok_or(Error::invalid("table index"))?;
        if dst_table.kind != src_table.kind || (!dst_table.nullable && src_table.nullable) {
            return Err(Error::invalid("type mismatch"));
        }
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.ops.push(Op::TableCopy { dst, src });
        Ok(false)
    }

    /// `table.get` of the selected table. Pops an `i32` and pushes its element type.
    ///
    /// The index must name an existing table. The result is that table's element
    /// type: nullable or non-null funcref, or nullable or non-null externref.
    /// A missing table is `"table index"`. A null slot pushes null at run time
    /// and does not trap. The table is not grown.
    fn table_get(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let index = reader.u32()?;
        let ty = self.table_val(index)?;
        self.pop_expect(ValType::I32)?;
        self.push_val(ty)?;
        self.ops.push(Op::TableGet(index));
        Ok(false)
    }

    /// `table.set` of the selected table. Pops that table's element type, then an `i32`.
    ///
    /// The index must name an existing table.
    /// An index outside the table traps at run time and does not write. The
    /// table length does not change.
    fn table_set(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let index = reader.u32()?;
        let ty = self.table_val(index)?;
        self.pop_expect(ty)?;
        self.pop_expect(ValType::I32)?;
        self.ops.push(Op::TableSet(index));
        Ok(false)
    }

    /// Spec: WebAssembly 3.0 §3.3.4 (Reference Instructions).
    /// Push a null of the decoded reference heap.
    fn ref_null(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let (ty, op) = match reader.s33()? {
            -16 => (nullable_funcref(), Op::RefNull),
            -17 => (externref(true), Op::RefNullExtern),
            -23 => (nullable_exnref(), Op::RefNullExn),
            _ => return Err(Error::unsupported("reference type")),
        };
        self.push_val(ty)?;
        self.ops.push(op);
        Ok(false)
    }

    /// Pop a value from a supported reference heap.
    fn pop_ref(&mut self) -> Result<Stk, Error> {
        let actual = self.pop_stk()?;
        if matches!(
            actual,
            Stk::FuncRef
                | Stk::NonNullFuncRef
                | Stk::ExnRef
                | Stk::NonNullExnRef
                | Stk::ExternRef
                | Stk::NonNullExternRef
                | Stk::Unknown
        ) {
            Ok(actual)
        } else {
            Err(Error::invalid("type mismatch"))
        }
    }

    /// Push the non-null form of `actual`. Unknown stays unknown.
    fn push_nonnull(&mut self, actual: Stk) -> Result<(), Error> {
        let stk = match actual {
            Stk::FuncRef | Stk::NonNullFuncRef => Stk::NonNullFuncRef,
            Stk::ExnRef | Stk::NonNullExnRef => Stk::NonNullExnRef,
            Stk::ExternRef | Stk::NonNullExternRef => Stk::NonNullExternRef,
            Stk::Unknown => Stk::Unknown,
            _ => return Err(Error::invalid("type mismatch")),
        };
        match ty_of(stk) {
            Some(ty) => self.push_val(ty)?,
            None => self.stack.push(stk),
        }
        Ok(())
    }

    /// The label's last type is the non-null form of the popped heap.
    fn same_nonnull(&self, actual: Stk, expected: ValType) -> bool {
        let Ok(expected) = stk_of(expected) else {
            return false;
        };
        match actual {
            Stk::Unknown => matches!(
                expected,
                Stk::NonNullFuncRef | Stk::NonNullExnRef | Stk::NonNullExternRef
            ),
            Stk::FuncRef | Stk::NonNullFuncRef => expected == Stk::NonNullFuncRef,
            Stk::ExnRef | Stk::NonNullExnRef => expected == Stk::NonNullExnRef,
            Stk::ExternRef | Stk::NonNullExternRef => expected == Stk::NonNullExternRef,
            _ => false,
        }
    }

    /// `ref.is_null` pushes `i32` 1 for a null reference.
    fn ref_is_null(&mut self) -> Result<bool, Error> {
        self.pop_ref()?;
        self.push_val(ValType::I32)?;
        self.ops.push(Op::RefIsNull);
        Ok(false)
    }

    /// `ref.as_non_null`. Pops a funcref or exnref and pushes its non-null form.
    ///
    /// A null traps at run time and pushes nothing. The result heap matches
    /// the operand. A funcref does not satisfy an exnref operand.
    fn ref_as_non_null(&mut self) -> Result<bool, Error> {
        let actual = self.pop_ref()?;
        self.push_nonnull(actual)?;
        self.ops.push(Op::RefAsNonNull);
        Ok(false)
    }

    /// `br_on_null`. Pops a funcref or exnref, then checks the label.
    ///
    /// A null branches. The reference is consumed and is not a branch value.
    /// A non-null reference of the same heap is pushed and both paths stay
    /// reachable.
    fn br_on_null(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let label = reader.u32()?;
        let actual = self.pop_ref()?;
        let types = self.label_types(label)?;
        self.pop_types(&types)?;
        self.push_types(&types)?;
        self.push_nonnull(actual)?;
        self.ops.push(Op::BrOnNull(label));
        Ok(false)
    }

    /// `br_on_non_null`. Pops a funcref or exnref, then checks the label.
    ///
    /// The label type must end in the non-null form of that same heap. That
    /// reference is the last branch value. A null leaves the values under it
    /// and continues. Both paths stay reachable. A funcref label does not
    /// accept an exnref, and an exnref label does not accept a funcref.
    fn br_on_non_null(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let label = reader.u32()?;
        let actual = self.pop_ref()?;
        let mut types = self.label_types(label)?;
        let Some(expected) = types.pop() else {
            return Err(Error::invalid("type mismatch"));
        };
        if !self.same_nonnull(actual, expected) {
            return Err(Error::invalid("type mismatch"));
        }
        self.pop_types(&types)?;
        self.push_types(&types)?;
        self.ops.push(Op::BrOnNonNull(label));
        Ok(false)
    }

    /// `ref.func`. The index must be inside the function section.
    ///
    /// The result is a nullable funcref. This is a function-body instruction.
    fn ref_func(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let index = reader.u32()?;
        if to_index(index)? >= self.funcs.len() {
            return Err(Error::invalid("function index"));
        }
        self.push_val(nullable_funcref())?;
        self.ops.push(Op::RefFunc(index));
        Ok(false)
    }

    /// `table.grow`: one table index. Pops the `i32` delta, then the element value.
    ///
    /// The index must name an existing table. The filler matches that table,
    /// including nullability. A null does not match a non-null table.
    /// A missing table is `"table index"`. The result is
    /// the old length. A negative delta, an overflow, a new length above the
    /// declared maximum, or a failed reservation returns `-1`.
    fn table_grow(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let index = reader.u32()?;
        let ty = self.table_val(index)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ty)?;
        self.push_val(ValType::I32)?;
        self.ops.push(Op::TableGrow(index));
        Ok(false)
    }

    /// `table.fill`: one table index. Pops the length, the element value, then the destination.
    ///
    /// The index must name an existing table. The filler matches that table.
    /// Nothing is pushed. The table is not grown. A range outside the current
    /// table traps at run time and writes nothing.
    fn table_fill(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let index = reader.u32()?;
        let ty = self.table_val(index)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ty)?;
        self.pop_expect(ValType::I32)?;
        self.ops.push(Op::TableFill(index));
        Ok(false)
    }

    /// `table.size`: one table index. The operand stack gains one `i32`.
    ///
    /// The index must name an existing funcref or externref table.
    /// The returned length is the current length of that table.
    fn table_size(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let table_index = reader.u32()?;
        self.elem_kind(table_index)?;
        self.push_types(&[ValType::I32])?;
        self.ops.push(Op::TableSize(table_index));
        Ok(false)
    }

    /// Element type of table `index`, or `"table index"` when it is missing.
    fn elem_kind(&self, index: u32) -> Result<ElemKind, Error> {
        self.tables
            .get(to_index(index)?)
            .map(|table| table.kind)
            .ok_or(Error::invalid("table index"))
    }

    /// Reference type stored by table `index`, including nullability.
    fn table_val(&self, index: u32) -> Result<ValType, Error> {
        let table = self
            .tables
            .get(to_index(index)?)
            .ok_or(Error::invalid("table index"))?;
        Ok(match table.kind {
            ElemKind::Func if table.nullable => nullable_funcref(),
            ElemKind::Func => nonnull_funcref(),
            ElemKind::Extern => externref(table.nullable),
        })
    }

    /// `memory.init`: data index, then memory index. Stack is `n`, `src`, `dest`.
    ///
    /// The data index is checked after the data section is decoded.
    fn memory_init(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let data = reader.u32()?;
        let mem = reader.u32()?;
        self.memory_index(mem)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.ops.push(Op::MemoryInit { data, mem });
        Ok(false)
    }

    /// `data.drop`: one data index. The type stack is unchanged and memory is not written.
    ///
    /// The data index is checked after the data section is decoded. An in-range
    /// active segment is valid.
    fn data_drop(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let data = reader.u32()?;
        self.ops.push(Op::DataDrop { data });
        Ok(false)
    }

    /// `memory.fill`: one memory index, then `n`, `value`, and `dest` on the stack.
    fn memory_fill(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let index = reader.u32()?;
        self.memory_index(index)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.ops.push(Op::MemoryFill(index));
        Ok(false)
    }

    /// `memory.copy`: destination memory, then source memory. Stack is `n`, `src`, `dest`.
    fn memory_copy(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let dst = reader.u32()?;
        let src = reader.u32()?;
        self.memory_index(dst)?;
        self.memory_index(src)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.ops.push(Op::MemoryCopy { dst, src });
        Ok(false)
    }
}

fn width_ty(width: Width) -> ValType {
    match width {
        Width::I32 => ValType::I32,
        Width::I64 => ValType::I64,
    }
}

fn float_ty(width: FloatWidth) -> ValType {
    match width {
        FloatWidth::F32 => ValType::F32,
        FloatWidth::F64 => ValType::F64,
    }
}

fn count_u32(len: usize) -> Result<u32, Error> {
    u32::try_from(len).map_err(|_| Error::resource("function length"))
}

fn alignment_ok(align: u32, size: u32) -> bool {
    if align >= 32 {
        return false;
    }
    let unit = 1u32 << align;
    unit <= size
}

fn mem_val(op: MemOp) -> ValType {
    match op {
        MemOp::I64Load
        | MemOp::I64Load8S
        | MemOp::I64Load8U
        | MemOp::I64Load16S
        | MemOp::I64Load16U
        | MemOp::I64Load32S
        | MemOp::I64Load32U
        | MemOp::I64Store
        | MemOp::I64Store8
        | MemOp::I64Store16
        | MemOp::I64Store32 => ValType::I64,
        MemOp::F32Load | MemOp::F32Store => ValType::F32,
        MemOp::F64Load | MemOp::F64Store => ValType::F64,
        MemOp::I32Load
        | MemOp::I32Load8S
        | MemOp::I32Load8U
        | MemOp::I32Load16S
        | MemOp::I32Load16U
        | MemOp::I32Store
        | MemOp::I32Store8
        | MemOp::I32Store16 => ValType::I32,
    }
}

fn mem_op(opcode: u8) -> Option<MemOp> {
    Some(match opcode {
        0x28 => MemOp::I32Load,
        0x29 => MemOp::I64Load,
        0x2A => MemOp::F32Load,
        0x2B => MemOp::F64Load,
        0x2C => MemOp::I32Load8S,
        0x2D => MemOp::I32Load8U,
        0x2E => MemOp::I32Load16S,
        0x2F => MemOp::I32Load16U,
        0x30 => MemOp::I64Load8S,
        0x31 => MemOp::I64Load8U,
        0x32 => MemOp::I64Load16S,
        0x33 => MemOp::I64Load16U,
        0x34 => MemOp::I64Load32S,
        0x35 => MemOp::I64Load32U,
        0x36 => MemOp::I32Store,
        0x37 => MemOp::I64Store,
        0x38 => MemOp::F32Store,
        0x39 => MemOp::F64Store,
        0x3A => MemOp::I32Store8,
        0x3B => MemOp::I32Store16,
        0x3C => MemOp::I64Store8,
        0x3D => MemOp::I64Store16,
        0x3E => MemOp::I64Store32,
        _ => return None,
    })
}

fn unsupported_opcode(opcode: u8) -> bool {
    matches!(opcode, 0xD3 | 0xFB | 0xFD)
}
