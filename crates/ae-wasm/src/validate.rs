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
//! returns 1 for null. Fixed-width SIMD vectors are validated here.

use crate::binary::Reader;
use crate::error::Error;
use crate::memory64;
use crate::module::{
    ElemKind, ElemMode, ElemSegment, Func, FuncKind, Global, Table, parse_heap, parse_valtype,
    to_index,
};
use std::collections::BTreeSet;

use crate::op::{
    Bin, Cmp, Cvt, FloatBin, FloatCmp, FloatUn, FloatWidth, MemOp, Op, SimdBinary, SimdCmp,
    SimdConvert, SimdMemOp, SimdOp, SimdShape, SimdShift, SimdUnary, Un, Width,
};
use crate::types::{
    AbstractHeap, Composite, DefType, FieldType, FuncType, HeapType, MemType, Mutability, RefType,
    StorageType, ValType, check_valtype_heap, executable_type, null_heap_class, val_subtype,
};

/// Operatand type of one struct or array field: packed `i8`/`i16` storage is
/// exchanged as `i32` on the operand stack.
fn unpacked_storage(storage: StorageType) -> ValType {
    match storage {
        StorageType::Val(ty) => ty,
        StorageType::I8 | StorageType::I16 => ValType::I32,
    }
}

/// Top abstract heap of one heap type's hierarchy: the operand of a type
/// test or cast is the nullable top of the target's hierarchy.
fn top_of_heap(types: &[crate::types::DefType], heap: HeapType) -> AbstractHeap {
    match heap {
        HeapType::Abstract(AbstractHeap::Func | AbstractHeap::NoFunc) => AbstractHeap::Func,
        HeapType::Abstract(AbstractHeap::Extern | AbstractHeap::NoExtern) => AbstractHeap::Extern,
        HeapType::Abstract(AbstractHeap::Exn | AbstractHeap::NoExn) => AbstractHeap::Exn,
        HeapType::Abstract(_) => AbstractHeap::Any,
        // Indexed types belong to the hierarchy of their composite kind:
        // function types to func, struct and array types to any.
        HeapType::Index(index) => match types
            .get(to_index(index).unwrap_or(usize::MAX))
            .map(|def| &def.composite)
        {
            Some(crate::types::Composite::Func(_)) => AbstractHeap::Func,
            _ => AbstractHeap::Any,
        },
    }
}

/// Whether a field can be produced by `struct.new_default`: every numeric and
/// nullable reference field defaults; non-null references do not.
fn defaultable_storage(storage: StorageType) -> bool {
    match storage {
        StorageType::I8 | StorageType::I16 => true,
        StorageType::Val(ValType::Ref(ty)) => ty.nullable,
        StorageType::Val(_) => true,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Body {
    pub locals: Vec<LocalGroup>,
    pub ops: Vec<Op>,
    pub br_table: Vec<u32>,
    /// `try_table` catches. Each label depth is measured from that `try_table`.
    pub catches: Vec<Catch>,
    /// `resume`-family `on` handlers. Each label depth is measured from the
    /// resuming instruction.
    pub resume_handlers: Vec<ResumeHandler>,
}

/// One handler on a `resume`-family instruction.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ResumeHandler {
    /// `on $tag $label`. The label receives the tag's parameters and one
    /// continuation reference.
    Tag { tag: u32, label: u32 },
    /// `on $tag switch`. The resuming continuation itself is switched through.
    Switch { tag: u32 },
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
    Val(ValType),
    /// Unknown type produced by the bottom of an unreachable polymorphic stack.
    Unknown,
    /// A reference of unknown heap: `ref.as_non_null` and `br_on_null` produce
    /// a reference even when the operand was polymorphic, so the value can
    /// never satisfy a numeric operand later.
    UnknownRef,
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
    init_height: usize,
    unreachable: bool,
    op_at: usize,
    else_at: Option<u32>,
}

struct Checker<'a> {
    types: &'a [DefType],
    funcs: &'a [Func],
    memory_types: &'a [MemType],
    tables: &'a [Table],
    globals: &'a [Global],
    tags: &'a [u32],
    refs: &'a BTreeSet<u32>,
    /// Element segment reference types in index order, for `array.new_elem`
    /// and `array.init_elem` element-type matching.
    elem_refs: &'a [RefType],
    params: Vec<ValType>,
    groups: Vec<LocalGroup>,
    stack: Vec<Stk>,
    ctrls: Vec<Ctrl>,
    initialized_locals: BTreeSet<u32>,
    init_stack: Vec<u32>,
    ops: Vec<Op>,
    br_table: Vec<u32>,
    catches: Vec<Catch>,
    resume_handlers: Vec<ResumeHandler>,
}

pub(crate) fn compile<'a>(
    types: &'a [DefType],
    funcs: &'a [Func],
    memory_types: &'a [MemType],
    tables: &[Table],
    globals: &[Global],
    tags: &[u32],
    refs: &BTreeSet<u32>,
    elem_refs: &[RefType],
    type_index: u32,
    reader: &mut Reader<'_>,
) -> Result<Body, Error> {
    let func = func_type(types, type_index)?;
    for ty in func.params.iter().chain(func.results.iter()) {
        require_executable(types, *ty)?;
    }
    let mut checker = Checker {
        types,
        funcs,
        memory_types,
        tables,
        globals,
        tags,
        refs,
        elem_refs,
        params: func.params.clone(),
        groups: Vec::new(),
        stack: Vec::new(),
        ctrls: Vec::new(),
        initialized_locals: BTreeSet::new(),
        init_stack: Vec::new(),
        ops: Vec::new(),
        br_table: Vec::new(),
        catches: Vec::new(),
        resume_handlers: Vec::new(),
    };
    checker.ctrls.push(Ctrl {
        kind: Kind::Func,
        params: Vec::new(),
        results: func.results.clone(),
        height: 0,
        init_height: 0,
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
        resume_handlers: checker.resume_handlers,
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
                Op::ArrayNewData { data, .. } | Op::ArrayInitData { data, .. } => data,
                _ => continue,
            };
            let Ok(index) = usize::try_from(*data) else {
                return Err(Error::invalid("data index"));
            };
            if index >= data_count {
                return Err(Error::invalid_indexed(
                    "unknown data segment",
                    u32::try_from(index).unwrap_or(u32::MAX),
                ));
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
    types: &[DefType],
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
                return Err(Error::invalid_indexed("unknown elem segment", *elem));
            };
            let Some(segment) = elements.get(index) else {
                return Err(Error::invalid_indexed("unknown elem segment", *elem));
            };
            match segment.mode {
                ElemMode::Active { .. } | ElemMode::Passive | ElemMode::Declarative => {}
            }
            let Some(table) = table else {
                continue;
            };
            let table_ty = tables
                .get(to_index(table)?)
                .ok_or(Error::invalid_indexed("unknown table", table))?;
            let segment_ty = ValType::Ref(RefType {
                nullable: segment.nullable,
                heap: segment.heap,
            });
            let table_ref_ty = ValType::Ref(RefType {
                nullable: table_ty.nullable,
                heap: table_ty.heap,
            });
            if table_ty.kind != segment.kind || !val_subtype(types, segment_ty, table_ref_ty) {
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
fn require_executable(types: &[DefType], ty: ValType) -> Result<(), Error> {
    if executable_type(types, ty) {
        Ok(())
    } else {
        Err(Error::unsupported("non-integer function"))
    }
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

fn stk_of(types: &[DefType], ty: ValType) -> Result<Stk, Error> {
    match ty {
        ValType::I32 | ValType::I64 | ValType::F32 | ValType::F64 | ValType::V128 => {
            Ok(Stk::Val(ty))
        }
        ValType::Ref(_) => {
            check_valtype_heap(types, ty)?;
            if executable_type(types, ty) {
                Ok(Stk::Val(ty))
            } else {
                Err(Error::unsupported("non-integer value"))
            }
        }
    }
}

/// Reference subtyping, with unreachable-stack unknowns accepted polymorphically.
fn accepts(types: &[DefType], actual: Stk, expected: Stk) -> bool {
    match (actual, expected) {
        (Stk::Unknown, _) | (_, Stk::Unknown) => true,
        (Stk::UnknownRef, Stk::Val(ValType::Ref(_))) => true,
        (Stk::UnknownRef, Stk::UnknownRef) => true,
        (Stk::UnknownRef, _) => false,
        (Stk::Val(_), Stk::UnknownRef) => true,
        (Stk::Val(actual), Stk::Val(expected)) => val_subtype(types, actual, expected),
    }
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
            check_valtype_heap(self.types, ty)?;
            // Locals are initialized with their type's default value. Every
            // nullable reference is defaultable, including a nullable concrete
            // function-reference type; non-null references are not defaultable.
            // Whether an indexed heap type belongs to the executable function
            // hierarchy is necessarily module-type-aware here.
            let reference = matches!(ty, ValType::Ref(_)) && executable_type(self.types, ty);
            if ty != ValType::V128 && !reference {
                require_num(ty)?;
            }
            total = total
                .checked_add(group)
                .ok_or(Error::malformed(0, "too many locals"))?;
            self.groups.push(LocalGroup { count: group, ty });
        }
        Ok(())
    }

    /// The function type index wrapped by continuation type `index`.
    fn cont_func_type(&self, index: u32) -> Result<u32, Error> {
        let ty = self
            .types
            .get(to_index(index)?)
            .ok_or(Error::invalid("unknown type"))?;
        match &ty.composite {
            Composite::Cont(func) => Ok(*func),
            _ => Err(Error::invalid("non-continuation type")),
        }
    }

    /// The function type of tag `index`.
    fn tag_type(&self, index: u32) -> Result<FuncType, Error> {
        let type_index = self
            .tags
            .get(to_index(index)?)
            .copied()
            .ok_or(Error::invalid("unknown tag"))?;
        func_type(self.types, type_index).cloned()
    }

    fn instruction(
        &mut self,
        reader: &mut Reader<'_>,
        offset: usize,
        opcode: u8,
    ) -> Result<bool, Error> {
        match opcode {
            0xE0 => {
                // cont.new $ct — pops a funcref of the wrapped type, pushes (ref $ct).
                let index = reader.u32()?;
                let func_type = self.cont_func_type(index)?;
                let param = ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(func_type),
                });
                self.pop_expect(param)?;
                self.push_val(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(index),
                }))?;
                self.ops.push(Op::ContNew(index));
                Ok(false)
            }
            0xE1 => {
                // cont.bind $ct1 $ct2
                let source = reader.u32()?;
                let target = reader.u32()?;
                let source_func = self.cont_func_type(source)?;
                let target_func = self.cont_func_type(target)?;
                let source_sig = func_type(self.types, source_func)?;
                let target_sig = func_type(self.types, target_func)?;
                if source_sig.params.len() < target_sig.params.len() {
                    return Err(Error::invalid("type mismatch in continuation arguments"));
                }
                let split = source_sig.params.len() - target_sig.params.len();
                let bound = source_sig.params[..split].to_vec();
                let rest = source_sig.params[split..].to_vec();
                // The residual source type must match the target type as a
                // function: target parameters are contravariant subtypes of
                // the residual parameters, source results covariant subtypes
                // of the target results.
                let params_match = rest.len() == target_sig.params.len()
                    && rest
                        .iter()
                        .zip(&target_sig.params)
                        .all(|(residual, target)| val_subtype(self.types, *target, *residual));
                let results_match = source_sig.results.len() == target_sig.results.len()
                    && source_sig
                        .results
                        .iter()
                        .zip(&target_sig.results)
                        .all(|(source, target)| val_subtype(self.types, *source, *target));
                if !params_match || !results_match {
                    return Err(Error::invalid("type mismatch in continuation types"));
                }
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(source),
                }))?;
                for ty in bound.iter().rev() {
                    self.pop_expect(*ty)?;
                }
                self.push_val(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(target),
                }))?;
                self.ops.push(Op::ContBind(source, target));
                Ok(false)
            }
            0xE2 => {
                // suspend $tag
                let index = reader.u32()?;
                let tag_type = self.tag_type(index)?;
                for ty in tag_type.params.iter().rev() {
                    self.pop_expect(*ty)?;
                }
                for ty in &tag_type.results {
                    self.push_val(*ty)?;
                }
                self.ops.push(Op::Suspend(index));
                Ok(false)
            }
            0xE3..=0xE5 => {
                // resume-family with a handler table.
                let cont = reader.u32()?;
                let tag = if opcode == 0xE4 {
                    Some(reader.u32()?)
                } else {
                    None
                };
                let count = reader.u32()?;
                let start = count_u32(self.resume_handlers.len())?;
                let mut raw_handlers = Vec::new();
                for _ in 0..count {
                    let kind = reader.u8()?;
                    let handler_tag = reader.u32()?;
                    match kind {
                        0x00 => {
                            let label = reader.u32()?;
                            raw_handlers.push(ResumeHandler::Tag {
                                tag: handler_tag,
                                label,
                            });
                        }
                        0x01 => {
                            raw_handlers.push(ResumeHandler::Switch { tag: handler_tag });
                        }
                        _ => return Err(Error::malformed(reader.abs(), "malformed on clause")),
                    }
                }
                let len = count_u32(raw_handlers.len())?;
                let cont_func = self.cont_func_type(cont)?;
                let sig = func_type(self.types, cont_func)?.clone();
                for handler in &raw_handlers {
                    match *handler {
                        ResumeHandler::Tag { tag, label } => {
                            let tag_sig = self.tag_type(tag)?;
                            let label_types = self.label_types(label)?;
                            let Some(ValType::Ref(cont_ref)) = label_types.last().copied() else {
                                return Err(Error::invalid("type mismatch"));
                            };
                            let HeapType::Index(cont_index) = cont_ref.heap else {
                                return Err(Error::invalid("type mismatch"));
                            };
                            let wrapped = self.cont_func_type(cont_index)?;
                            let wrapped_sig = func_type(self.types, wrapped)?;
                            // The captured continuation must map the tag's
                            // results to the resume's results.
                            if wrapped_sig.params.len() != tag_sig.results.len()
                                || wrapped_sig.results.len() != sig.results.len()
                                || !tag_sig
                                    .results
                                    .iter()
                                    .zip(&wrapped_sig.params)
                                    .all(|(sub, sup)| val_subtype(self.types, *sup, *sub))
                                || !sig
                                    .results
                                    .iter()
                                    .zip(&wrapped_sig.results)
                                    .all(|(sub, sup)| val_subtype(self.types, *sub, *sup))
                            {
                                return Err(Error::invalid("type mismatch in continuation type"));
                            }
                            // The label accepts the tag parameters plus the
                            // continuation reference.
                            if label_types.len() != tag_sig.params.len() + 1 {
                                return Err(Error::invalid("type mismatch"));
                            }
                            for (provided, expected) in tag_sig
                                .params
                                .iter()
                                .copied()
                                .chain(std::iter::once(ValType::Ref(cont_ref)))
                                .zip(label_types.iter().copied())
                            {
                                if !val_subtype(self.types, provided, expected) {
                                    return Err(Error::invalid("type mismatch"));
                                }
                            }
                        }
                        ResumeHandler::Switch { tag } => {
                            let tag_sig = self.tag_type(tag)?;
                            if !tag_sig.params.is_empty() {
                                return Err(Error::invalid("type mismatch tag type"));
                            }
                        }
                    }
                    self.resume_handlers.push(*handler);
                }
                // The continuation reference is the top operand: pop it
                // first, then the values beneath it.
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(cont),
                }))?;
                if opcode == 0xE5 {
                    self.pop_expect(ValType::Ref(RefType {
                        nullable: true,
                        heap: HeapType::Abstract(AbstractHeap::Exn),
                    }))?;
                }
                if let Some(tag) = tag {
                    let tag_sig = self.tag_type(tag)?;
                    for ty in tag_sig.params.iter().rev() {
                        self.pop_expect(*ty)?;
                    }
                }
                if opcode == 0xE3 {
                    for ty in sig.params.iter().rev() {
                        self.pop_expect(*ty)?;
                    }
                }
                for ty in &sig.results {
                    self.push_val(*ty)?;
                }
                self.ops.push(match opcode {
                    0xE3 => Op::Resume {
                        cont,
                        handler_start: start,
                        handler_len: len,
                    },
                    0xE4 => Op::ResumeThrow {
                        cont,
                        tag: tag.unwrap_or(0),
                        handler_start: start,
                        handler_len: len,
                    },
                    _ => Op::ResumeThrowRef {
                        cont,
                        handler_start: start,
                        handler_len: len,
                    },
                });
                Ok(false)
            }
            0xE6 => {
                // switch $ct $tag. The continuation type's final parameter
                // must itself be a continuation reference; the tag must have
                // empty parameters, and result types must compose.
                let cont = reader.u32()?;
                let tag = reader.u32()?;
                let cont_func = self.cont_func_type(cont)?;
                let sig = func_type(self.types, cont_func)?.clone();
                let Some(ValType::Ref(inner_ref)) = sig.params.last().copied() else {
                    return Err(Error::invalid("type mismatch"));
                };
                let HeapType::Index(inner_cont) = inner_ref.heap else {
                    return Err(Error::invalid("type mismatch"));
                };
                let inner_func = self.cont_func_type(inner_cont)?;
                let inner_sig = func_type(self.types, inner_func)?.clone();
                let tag_sig = self.tag_type(tag)?;
                if !tag_sig.params.is_empty() {
                    return Err(Error::invalid("type mismatch in switch tag"));
                }
                let results_compose = sig.results.len() == tag_sig.results.len()
                    && sig
                        .results
                        .iter()
                        .zip(&tag_sig.results)
                        .all(|(sub, sup)| val_subtype(self.types, *sub, *sup))
                    && tag_sig.results.len() == inner_sig.results.len()
                    && tag_sig
                        .results
                        .iter()
                        .zip(&inner_sig.results)
                        .all(|(sub, sup)| val_subtype(self.types, *sub, *sup));
                if !results_compose {
                    return Err(Error::invalid("type mismatch in continuation types"));
                }
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(cont),
                }))?;
                for ty in sig.params[..sig.params.len() - 1].iter().rev() {
                    self.pop_expect(*ty)?;
                }
                for ty in &inner_sig.params {
                    self.push_val(*ty)?;
                }
                self.ops.push(Op::Switch(cont, tag));
                Ok(false)
            }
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
                let (params, results) = self.block_type(reader)?;
                self.pop_expect(ValType::I32)?;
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
                self.require_local_init(index, ty)?;
                self.push_val(ty)?;
                self.ops.push(Op::LocalGet(index));
                Ok(false)
            }
            0x21 => {
                let index = reader.u32()?;
                let ty = self.local_ty(index)?;
                self.pop_expect(ty)?;
                self.set_local_init(index);
                self.ops.push(Op::LocalSet(index));
                Ok(false)
            }
            0x22 => {
                let index = reader.u32()?;
                let ty = self.local_ty(index)?;
                self.pop_expect(ty)?;
                self.set_local_init(index);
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
                self.push_val(self.memory_type(index)?.index_type())?;
                self.ops.push(Op::MemorySize(index));
                Ok(false)
            }
            0x40 => {
                let index = reader.u32()?;
                let ty = self.memory_type(index)?.index_type();
                self.pop_expect(ty)?;
                self.push_val(ty)?;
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
            0xD0 => self.ref_null(reader, offset),
            0xD1 => self.ref_is_null(),
            0xD2 => self.ref_func(reader),
            0xD3 => self.ref_eq(),
            0xD4 => self.ref_as_non_null(),
            0xD5 => self.br_on_null(reader),
            0xD6 => self.br_on_non_null(reader),
            0xFB => self.gc_prefixed(reader),
            0xFC => self.trunc_sat(reader),
            0xFD => self.simd(reader, offset),
            0xFE => self.atomic(reader),
            byte if unsupported_opcode(byte) => Err(Error::unsupported("instruction")),
            byte => Err(Error::malformed_owned(
                offset,
                format!("illegal opcode {byte:02x}"),
            )),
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
            0x63 | 0x64 | 0x68..=0x75 | 0x7B..=0x7F => {
                let ty = parse_valtype(reader)?;
                check_valtype_heap(self.types, ty)?;
                require_executable(self.types, ty)?;
                Ok((Vec::new(), vec![ty]))
            }
            _ => {
                let index = u32::try_from(reader.s33()?)
                    .map_err(|_| Error::malformed(offset, "block type"))?;
                let func = func_type(self.types, index)?;
                for ty in func.params.iter().chain(func.results.iter()) {
                    stk_of(self.types, *ty)?;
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
        let init_height = self.init_stack.len();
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
            init_height,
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
        // The reference decoder terminates every instruction block at an
        // `else` byte and then requires `end`; only an if without an else arm
        // may consume it. Everywhere else the byte is a malformed end marker.
        if ctrl.kind != Kind::If || ctrl.else_at.is_some() {
            return Err(Error::malformed(0, "END opcode expected"));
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
        let init_height = self
            .ctrls
            .last()
            .ok_or(Error::broken("control"))?
            .init_height;
        self.reset_locals(init_height);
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
            return Err(Error::invalid("type mismatch"));
        }
        let results = ctrl.results.clone();
        let height = ctrl.height;
        let init_height = ctrl.init_height;
        let kind = ctrl.kind;
        let op_at = ctrl.op_at;
        self.pop_types(&results)?;
        if self.stack.len() != height {
            return Err(Error::invalid("type mismatch"));
        }
        self.reset_locals(init_height);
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
        let default_types = self.label_types(default)?;
        let start_at = to_index(start)?;
        let labels = self
            .br_table
            .get(start_at..)
            .ok_or(Error::broken("br_table"))?
            .to_vec();
        let mut targets = Vec::with_capacity(labels.len() + 1);
        targets.push(default_types.clone());
        for label in labels {
            let types = self.label_types(label)?;
            if types.len() != default_types.len() {
                return Err(Error::invalid("type mismatch"));
            }
            targets.push(types);
        }
        self.pop_expect(ValType::I32)?;
        // One runtime label choice must not narrow the supplied values differently per
        // target. Validate each operand against every target type using reference subtyping.
        for position in 0..default_types.len() {
            let actual = self.pop_stk()?;
            for target in &targets {
                let expected = target[target.len() - 1 - position];
                if !accepts(self.types, actual, stk_of(self.types, expected)?) {
                    return Err(Error::invalid("type mismatch"));
                }
            }
        }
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
            .ok_or(Error::invalid_indexed("unknown tag", index))?;
        let params = func_type(self.types, type_index)?.params.clone();
        for ty in &params {
            require_executable(self.types, *ty)?;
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
                    let want = self.catch_label_types(label)?;
                    if !self.catch_types_match(&params, &want) {
                        return Err(Error::invalid("type mismatch"));
                    }
                    self.catches.push(Catch::Tag { tag, label });
                }
                0x01 => {
                    let tag = reader.u32()?;
                    let label = reader.u32()?;
                    let mut expected = self.tag_params(tag)?;
                    expected.push(nonnull_exnref());
                    let want = self.catch_label_types(label)?;
                    if !self.catch_types_match(&expected, &want) {
                        return Err(Error::invalid("type mismatch"));
                    }
                    self.catches.push(Catch::Ref { tag, label });
                }
                0x02 => {
                    let label = reader.u32()?;
                    if !self.catch_label_types(label)?.is_empty() {
                        return Err(Error::invalid("type mismatch"));
                    }
                    self.catches.push(Catch::All { label });
                }
                0x03 => {
                    let label = reader.u32()?;
                    let want = self.catch_label_types(label)?;
                    if !self.catch_types_match(&[nonnull_exnref()], &want) {
                        return Err(Error::invalid("type mismatch"));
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

    /// Catch-clause labels are resolved in the context outside the
    /// `try_table` itself, so the encoded depth counts one fewer frame than
    /// the control stack does at this point. Spec: check_catch runs in the
    /// pre-push context.
    fn catch_label_types(&self, depth: u32) -> Result<Vec<ValType>, Error> {
        self.label_types(depth.saturating_add(1))
    }

    fn catch_types_match(&self, pushed: &[ValType], label: &[ValType]) -> bool {
        pushed.len() == label.len()
            && pushed
                .iter()
                .zip(label.iter())
                .all(|(sub, sup)| val_subtype(self.types, *sub, *sup))
    }

    fn tag_params(&self, index: u32) -> Result<Vec<ValType>, Error> {
        let type_index = self
            .tags
            .get(to_index(index)?)
            .copied()
            .ok_or(Error::invalid_indexed("unknown tag", index))?;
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
            require_executable(self.types, *ty)?;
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
            require_executable(self.types, *ty)?;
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
            .any(|ty| !executable_type(self.types, *ty))
        {
            return Err(Error::unsupported("non-integer function"));
        }
        let params = sig.params.clone();
        let results = sig.results.clone();
        let at = self.table_index_type(table_index)?;
        self.pop_expect(at)?;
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
            .any(|ty| !executable_type(self.types, *ty))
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
            .any(|ty| !executable_type(self.types, *ty))
        {
            return Err(Error::unsupported("non-integer function"));
        }
        let params = sig.params.clone();
        let results = sig.results.clone();
        self.pop_expect(ValType::Ref(RefType {
            nullable: true,
            heap: HeapType::Index(type_index),
        }))?;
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
            .any(|ty| !executable_type(self.types, *ty))
        {
            return Err(Error::unsupported("non-integer function"));
        }
        let params = sig.params.clone();
        let results = sig.results.clone();
        self.pop_expect(ValType::Ref(RefType {
            nullable: true,
            heap: HeapType::Index(type_index),
        }))?;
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
        if ctrl.results.len() != results.len()
            || !results
                .iter()
                .zip(&ctrl.results)
                .all(|(actual, expected)| val_subtype(self.types, *actual, *expected))
        {
            return Err(Error::invalid("type mismatch"));
        }
        Ok(())
    }

    fn select_untyped(&mut self) -> Result<(), Error> {
        self.pop_expect(ValType::I32)?;
        let left = self.pop_stk()?;
        let right = self.pop_stk()?;
        let is_ref = |stk: Stk| matches!(stk, Stk::Val(ValType::Ref(_)) | Stk::UnknownRef);
        if is_ref(left) || is_ref(right) {
            return Err(Error::invalid("type mismatch"));
        }
        let result = match (left, right) {
            (Stk::Unknown, other) | (other, Stk::Unknown) => other,
            (left, right) if left == right => left,
            _ => return Err(Error::invalid("type mismatch")),
        };
        match result {
            Stk::Val(ty) => self.push_val(ty)?,
            Stk::Unknown => self.stack.push(Stk::Unknown),
            Stk::UnknownRef => return Err(Error::invalid("type mismatch")),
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
            return Err(Error::invalid("invalid result arity"));
        }
        let ty = parse_valtype(reader)?;
        stk_of(self.types, ty)?;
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
        self.pop_expect(self.memory_type(mem)?.index_type())?;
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
    fn memarg(&self, reader: &mut Reader<'_>, access: u32) -> Result<(u32, u64), Error> {
        let at = reader.abs();
        let flags = reader.u32()?;
        if flags >= 128 {
            return Err(Error::malformed(at, "malformed memop flags"));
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
        if !memory64::offset_fits(self.memory_type(mem)?.memory64, offset) {
            return Err(Error::invalid("offset out of range"));
        }
        Ok((mem, offset))
    }

    fn memory_index(&self, index: u32) -> Result<(), Error> {
        self.memory_type(index)?;
        Ok(())
    }

    /// Type of one memory in the index space. Address operand validation is
    /// keyed on its index type: `i64` for memory64 memories.
    fn memory_type(&self, index: u32) -> Result<MemType, Error> {
        self.memory_types
            .get(to_index(index)?)
            .copied()
            .ok_or(Error::invalid_indexed("unknown memory", index))
    }

    fn require_local_init(&self, index: u32, ty: ValType) -> Result<(), Error> {
        let nondefaultable = matches!(
            ty,
            ValType::Ref(RefType {
                nullable: false,
                ..
            })
        );
        let param = usize::try_from(index)
            .ok()
            .is_some_and(|index| index < self.params.len());
        if nondefaultable && !param && !self.initialized_locals.contains(&index) {
            return Err(Error::invalid("uninitialized local"));
        }
        Ok(())
    }

    fn set_local_init(&mut self, index: u32) {
        if self.initialized_locals.insert(index) {
            self.init_stack.push(index);
        }
    }

    fn reset_locals(&mut self, height: usize) {
        while self.init_stack.len() > height {
            if let Some(index) = self.init_stack.pop() {
                self.initialized_locals.remove(&index);
            }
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
        if accepts(self.types, actual, stk_of(self.types, expected)?) {
            Ok(())
        } else {
            Err(Error::invalid("type mismatch"))
        }
    }

    /// Pop one operand that must be a reference of heap type `heap` and
    /// report its nullability, preserving validation-time type precision for
    /// the hierarchy conversions.
    fn pop_nullable_ref(&mut self, heap: AbstractHeap) -> Result<bool, Error> {
        let actual = self.pop_stk()?;
        let expected = stk_of(
            self.types,
            ValType::Ref(RefType {
                nullable: true,
                heap: HeapType::Abstract(heap),
            }),
        )?;
        if !accepts(self.types, actual, expected) {
            return Err(Error::invalid("type mismatch"));
        }
        Ok(match actual {
            Stk::Val(ValType::Ref(ty)) => ty.nullable,
            // Unknown (bottom) inputs validate as the non-null bottom
            // reference, matching upstream `peek_ref`: the conversion's
            // output then satisfies any non-null result type.
            _ => false,
        })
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
        self.stack.push(stk_of(self.types, ty)?);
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

    /// Decode and validate one fixed-width SIMD instruction.
    ///
    /// Spec: WebAssembly 3.0 §3.4.6 (Vector Instructions) and §5.4.6 (Binary
    /// Vector Instructions). Every opcode is a `0xFD` prefix followed by an
    /// unsigned LEB128 opcode. Lane immediates are single bytes and their
    /// bounds are validation constraints. Relaxed-SIMD opcodes are recognized
    /// as a separate proposal and are unsupported rather than malformed.
    fn simd(&mut self, reader: &mut Reader<'_>, offset: usize) -> Result<bool, Error> {
        let sub = reader.u32()?;
        if (256..=275).contains(&sub) {
            // Relaxed SIMD. The reference interpreter resolves every relaxed
            // corner case to a deterministic behavior; aliased strict ops are
            // exactly those behaviors, and only the fused and dot-product
            // instructions need their own evaluation.
            let op = match sub {
                256 => SimdOp::Swizzle,
                257 => SimdOp::Convert(SimdConvert::TruncSatF32x4S),
                258 => SimdOp::Convert(SimdConvert::TruncSatF32x4U),
                259 => SimdOp::Convert(SimdConvert::TruncSatF64x2SZero),
                260 => SimdOp::Convert(SimdConvert::TruncSatF64x2UZero),
                261 => SimdOp::RelaxedMadd {
                    shape: SimdShape::F32x4,
                    negated: false,
                },
                262 => SimdOp::RelaxedMadd {
                    shape: SimdShape::F32x4,
                    negated: true,
                },
                263 => SimdOp::RelaxedMadd {
                    shape: SimdShape::F64x2,
                    negated: false,
                },
                264 => SimdOp::RelaxedMadd {
                    shape: SimdShape::F64x2,
                    negated: true,
                },
                265..=268 => SimdOp::Bitselect,
                269 => SimdOp::Binary {
                    shape: SimdShape::F32x4,
                    op: SimdBinary::Min,
                },
                270 => SimdOp::Binary {
                    shape: SimdShape::F32x4,
                    op: SimdBinary::Max,
                },
                271 => SimdOp::Binary {
                    shape: SimdShape::F64x2,
                    op: SimdBinary::Min,
                },
                272 => SimdOp::Binary {
                    shape: SimdShape::F64x2,
                    op: SimdBinary::Max,
                },
                273 => SimdOp::Binary {
                    shape: SimdShape::I16x8,
                    op: SimdBinary::Q15MulrSatS,
                },
                274 => SimdOp::RelaxedDotI8x16S,
                _ => SimdOp::RelaxedDotAddI8x16S,
            };
            self.validate_simd_type(op)?;
            self.ops.push(Op::Simd(op));
            return Ok(false);
        }
        if let Some(memop) = simd_mem_op(sub) {
            let (mem, memory_offset) = self.memarg(reader, memop.access_size())?;
            let op = match memop {
                SimdMemOp::LoadLane { width, .. } | SimdMemOp::StoreLane { width, .. } => {
                    let lane = reader.u8()?;
                    let lanes = u8::try_from(16 / u32::from(width))
                        .map_err(|_| Error::broken("simd lane"))?;
                    if lane >= lanes {
                        return Err(Error::invalid("lane index"));
                    }
                    match memop {
                        SimdMemOp::LoadLane { width, .. } => SimdMemOp::LoadLane { width, lane },
                        SimdMemOp::StoreLane { width, .. } => SimdMemOp::StoreLane { width, lane },
                        _ => return Err(Error::broken("simd lane")),
                    }
                }
                _ => memop,
            };
            let op = SimdOp::Mem {
                op,
                mem,
                offset: memory_offset,
            };
            self.validate_simd_type(op)?;
            self.ops.push(Op::Simd(op));
            return Ok(false);
        }
        let op = match sub {
            12 => {
                let bytes = <[u8; 16]>::try_from(reader.take(16)?)
                    .map_err(|_| Error::broken("v128 const"))?;
                SimdOp::Const(bytes)
            }
            13 => {
                let lanes =
                    <[u8; 16]>::try_from(reader.take(16)?).map_err(|_| Error::broken("shuffle"))?;
                if lanes.iter().any(|lane| *lane >= 32) {
                    return Err(Error::invalid("lane index"));
                }
                SimdOp::Shuffle(lanes)
            }
            14 => SimdOp::Swizzle,
            15 => SimdOp::Splat(SimdShape::I8x16),
            16 => SimdOp::Splat(SimdShape::I16x8),
            17 => SimdOp::Splat(SimdShape::I32x4),
            18 => SimdOp::Splat(SimdShape::I64x2),
            19 => SimdOp::Splat(SimdShape::F32x4),
            20 => SimdOp::Splat(SimdShape::F64x2),
            21..=34 => {
                let (shape, signed, replace) = match sub {
                    21 => (SimdShape::I8x16, true, false),
                    22 => (SimdShape::I8x16, false, false),
                    23 => (SimdShape::I8x16, false, true),
                    24 => (SimdShape::I16x8, true, false),
                    25 => (SimdShape::I16x8, false, false),
                    26 => (SimdShape::I16x8, false, true),
                    27 => (SimdShape::I32x4, false, false),
                    28 => (SimdShape::I32x4, false, true),
                    29 => (SimdShape::I64x2, false, false),
                    30 => (SimdShape::I64x2, false, true),
                    31 => (SimdShape::F32x4, false, false),
                    32 => (SimdShape::F32x4, false, true),
                    33 => (SimdShape::F64x2, false, false),
                    _ => (SimdShape::F64x2, false, true),
                };
                let lane = reader.u8()?;
                if u32::from(lane) >= shape.lanes() {
                    return Err(Error::invalid("lane index"));
                }
                if replace {
                    SimdOp::ReplaceLane { shape, lane }
                } else {
                    SimdOp::ExtractLane {
                        shape,
                        lane,
                        signed,
                    }
                }
            }
            0x23..=0x2c => simd_int_cmp(SimdShape::I8x16, sub - 0x23),
            0x2d..=0x36 => simd_int_cmp(SimdShape::I16x8, sub - 0x2d),
            0x37..=0x40 => simd_int_cmp(SimdShape::I32x4, sub - 0x37),
            0x41..=0x46 => simd_float_cmp(SimdShape::F32x4, sub - 0x41),
            0x47..=0x4c => simd_float_cmp(SimdShape::F64x2, sub - 0x47),
            0x4d => SimdOp::Not,
            0x4e => SimdOp::And,
            0x4f => SimdOp::AndNot,
            0x50 => SimdOp::Or,
            0x51 => SimdOp::Xor,
            0x52 => SimdOp::Bitselect,
            0x53 => SimdOp::AnyTrue,
            0x5e => SimdOp::Convert(SimdConvert::DemoteF64x2Zero),
            0x5f => SimdOp::Convert(SimdConvert::PromoteLowF32x4),
            0x60 => SimdOp::Unary {
                shape: SimdShape::I8x16,
                op: SimdUnary::Abs,
            },
            0x61 => SimdOp::Unary {
                shape: SimdShape::I8x16,
                op: SimdUnary::Neg,
            },
            0x62 => SimdOp::Unary {
                shape: SimdShape::I8x16,
                op: SimdUnary::Popcnt,
            },
            0x63 => SimdOp::AllTrue(SimdShape::I8x16),
            0x64 => SimdOp::Bitmask(SimdShape::I8x16),
            0x65 => SimdOp::Narrow {
                from_bits: 16,
                signed: true,
            },
            0x66 => SimdOp::Narrow {
                from_bits: 16,
                signed: false,
            },
            0x67 => SimdOp::Unary {
                shape: SimdShape::F32x4,
                op: SimdUnary::Ceil,
            },
            0x68 => SimdOp::Unary {
                shape: SimdShape::F32x4,
                op: SimdUnary::Floor,
            },
            0x69 => SimdOp::Unary {
                shape: SimdShape::F32x4,
                op: SimdUnary::Trunc,
            },
            0x6a => SimdOp::Unary {
                shape: SimdShape::F32x4,
                op: SimdUnary::Nearest,
            },
            0x6b => SimdOp::Shift {
                shape: SimdShape::I8x16,
                op: SimdShift::Shl,
            },
            0x6c => SimdOp::Shift {
                shape: SimdShape::I8x16,
                op: SimdShift::ShrS,
            },
            0x6d => SimdOp::Shift {
                shape: SimdShape::I8x16,
                op: SimdShift::ShrU,
            },
            0x6e => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::Add,
            },
            0x6f => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::AddSatS,
            },
            0x70 => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::AddSatU,
            },
            0x71 => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::Sub,
            },
            0x72 => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::SubSatS,
            },
            0x73 => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::SubSatU,
            },
            0x74 => SimdOp::Unary {
                shape: SimdShape::F64x2,
                op: SimdUnary::Ceil,
            },
            0x75 => SimdOp::Unary {
                shape: SimdShape::F64x2,
                op: SimdUnary::Floor,
            },
            0x76 => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::MinS,
            },
            0x77 => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::MinU,
            },
            0x78 => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::MaxS,
            },
            0x79 => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::MaxU,
            },
            0x7a => SimdOp::Unary {
                shape: SimdShape::F64x2,
                op: SimdUnary::Trunc,
            },
            0x7b => SimdOp::Binary {
                shape: SimdShape::I8x16,
                op: SimdBinary::AvgrU,
            },
            0x7c => SimdOp::ExtAddPairwise {
                from_bits: 8,
                signed: true,
            },
            0x7d => SimdOp::ExtAddPairwise {
                from_bits: 8,
                signed: false,
            },
            0x7e => SimdOp::ExtAddPairwise {
                from_bits: 16,
                signed: true,
            },
            0x7f => SimdOp::ExtAddPairwise {
                from_bits: 16,
                signed: false,
            },
            0x80 => SimdOp::Unary {
                shape: SimdShape::I16x8,
                op: SimdUnary::Abs,
            },
            0x81 => SimdOp::Unary {
                shape: SimdShape::I16x8,
                op: SimdUnary::Neg,
            },
            0x82 => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::Q15MulrSatS,
            },
            0x83 => SimdOp::AllTrue(SimdShape::I16x8),
            0x84 => SimdOp::Bitmask(SimdShape::I16x8),
            0x85 => SimdOp::Narrow {
                from_bits: 32,
                signed: true,
            },
            0x86 => SimdOp::Narrow {
                from_bits: 32,
                signed: false,
            },
            0x87 => SimdOp::Extend {
                from_bits: 8,
                high: false,
                signed: true,
            },
            0x88 => SimdOp::Extend {
                from_bits: 8,
                high: true,
                signed: true,
            },
            0x89 => SimdOp::Extend {
                from_bits: 8,
                high: false,
                signed: false,
            },
            0x8a => SimdOp::Extend {
                from_bits: 8,
                high: true,
                signed: false,
            },
            0x8b => SimdOp::Shift {
                shape: SimdShape::I16x8,
                op: SimdShift::Shl,
            },
            0x8c => SimdOp::Shift {
                shape: SimdShape::I16x8,
                op: SimdShift::ShrS,
            },
            0x8d => SimdOp::Shift {
                shape: SimdShape::I16x8,
                op: SimdShift::ShrU,
            },
            0x8e => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::Add,
            },
            0x8f => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::AddSatS,
            },
            0x90 => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::AddSatU,
            },
            0x91 => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::Sub,
            },
            0x92 => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::SubSatS,
            },
            0x93 => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::SubSatU,
            },
            0x94 => SimdOp::Unary {
                shape: SimdShape::F64x2,
                op: SimdUnary::Nearest,
            },
            0x95 => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::Mul,
            },
            0x96 => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::MinS,
            },
            0x97 => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::MinU,
            },
            0x98 => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::MaxS,
            },
            0x99 => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::MaxU,
            },
            0x9b => SimdOp::Binary {
                shape: SimdShape::I16x8,
                op: SimdBinary::AvgrU,
            },
            0x9c => SimdOp::ExtMul {
                from_bits: 8,
                high: false,
                signed: true,
            },
            0x9d => SimdOp::ExtMul {
                from_bits: 8,
                high: true,
                signed: true,
            },
            0x9e => SimdOp::ExtMul {
                from_bits: 8,
                high: false,
                signed: false,
            },
            0x9f => SimdOp::ExtMul {
                from_bits: 8,
                high: true,
                signed: false,
            },
            0xa0 => SimdOp::Unary {
                shape: SimdShape::I32x4,
                op: SimdUnary::Abs,
            },
            0xa1 => SimdOp::Unary {
                shape: SimdShape::I32x4,
                op: SimdUnary::Neg,
            },
            0xa3 => SimdOp::AllTrue(SimdShape::I32x4),
            0xa4 => SimdOp::Bitmask(SimdShape::I32x4),
            0xa7 => SimdOp::Extend {
                from_bits: 16,
                high: false,
                signed: true,
            },
            0xa8 => SimdOp::Extend {
                from_bits: 16,
                high: true,
                signed: true,
            },
            0xa9 => SimdOp::Extend {
                from_bits: 16,
                high: false,
                signed: false,
            },
            0xaa => SimdOp::Extend {
                from_bits: 16,
                high: true,
                signed: false,
            },
            0xab => SimdOp::Shift {
                shape: SimdShape::I32x4,
                op: SimdShift::Shl,
            },
            0xac => SimdOp::Shift {
                shape: SimdShape::I32x4,
                op: SimdShift::ShrS,
            },
            0xad => SimdOp::Shift {
                shape: SimdShape::I32x4,
                op: SimdShift::ShrU,
            },
            0xae => SimdOp::Binary {
                shape: SimdShape::I32x4,
                op: SimdBinary::Add,
            },
            0xb1 => SimdOp::Binary {
                shape: SimdShape::I32x4,
                op: SimdBinary::Sub,
            },
            0xb5 => SimdOp::Binary {
                shape: SimdShape::I32x4,
                op: SimdBinary::Mul,
            },
            0xb6 => SimdOp::Binary {
                shape: SimdShape::I32x4,
                op: SimdBinary::MinS,
            },
            0xb7 => SimdOp::Binary {
                shape: SimdShape::I32x4,
                op: SimdBinary::MinU,
            },
            0xb8 => SimdOp::Binary {
                shape: SimdShape::I32x4,
                op: SimdBinary::MaxS,
            },
            0xb9 => SimdOp::Binary {
                shape: SimdShape::I32x4,
                op: SimdBinary::MaxU,
            },
            0xba => SimdOp::DotI16x8S,
            0xbc => SimdOp::ExtMul {
                from_bits: 16,
                high: false,
                signed: true,
            },
            0xbd => SimdOp::ExtMul {
                from_bits: 16,
                high: true,
                signed: true,
            },
            0xbe => SimdOp::ExtMul {
                from_bits: 16,
                high: false,
                signed: false,
            },
            0xbf => SimdOp::ExtMul {
                from_bits: 16,
                high: true,
                signed: false,
            },
            0xc0 => SimdOp::Unary {
                shape: SimdShape::I64x2,
                op: SimdUnary::Abs,
            },
            0xc1 => SimdOp::Unary {
                shape: SimdShape::I64x2,
                op: SimdUnary::Neg,
            },
            0xc3 => SimdOp::AllTrue(SimdShape::I64x2),
            0xc4 => SimdOp::Bitmask(SimdShape::I64x2),
            0xc7 => SimdOp::Extend {
                from_bits: 32,
                high: false,
                signed: true,
            },
            0xc8 => SimdOp::Extend {
                from_bits: 32,
                high: true,
                signed: true,
            },
            0xc9 => SimdOp::Extend {
                from_bits: 32,
                high: false,
                signed: false,
            },
            0xca => SimdOp::Extend {
                from_bits: 32,
                high: true,
                signed: false,
            },
            0xcb => SimdOp::Shift {
                shape: SimdShape::I64x2,
                op: SimdShift::Shl,
            },
            0xcc => SimdOp::Shift {
                shape: SimdShape::I64x2,
                op: SimdShift::ShrS,
            },
            0xcd => SimdOp::Shift {
                shape: SimdShape::I64x2,
                op: SimdShift::ShrU,
            },
            0xce => SimdOp::Binary {
                shape: SimdShape::I64x2,
                op: SimdBinary::Add,
            },
            0xd1 => SimdOp::Binary {
                shape: SimdShape::I64x2,
                op: SimdBinary::Sub,
            },
            0xd5 => SimdOp::Binary {
                shape: SimdShape::I64x2,
                op: SimdBinary::Mul,
            },
            0xd6 => SimdOp::Compare {
                shape: SimdShape::I64x2,
                op: SimdCmp::Eq,
            },
            0xd7 => SimdOp::Compare {
                shape: SimdShape::I64x2,
                op: SimdCmp::Ne,
            },
            0xd8 => SimdOp::Compare {
                shape: SimdShape::I64x2,
                op: SimdCmp::LtS,
            },
            0xd9 => SimdOp::Compare {
                shape: SimdShape::I64x2,
                op: SimdCmp::GtS,
            },
            0xda => SimdOp::Compare {
                shape: SimdShape::I64x2,
                op: SimdCmp::LeS,
            },
            0xdb => SimdOp::Compare {
                shape: SimdShape::I64x2,
                op: SimdCmp::GeS,
            },
            0xdc => SimdOp::ExtMul {
                from_bits: 32,
                high: false,
                signed: true,
            },
            0xdd => SimdOp::ExtMul {
                from_bits: 32,
                high: true,
                signed: true,
            },
            0xde => SimdOp::ExtMul {
                from_bits: 32,
                high: false,
                signed: false,
            },
            0xdf => SimdOp::ExtMul {
                from_bits: 32,
                high: true,
                signed: false,
            },
            0xe0 => SimdOp::Unary {
                shape: SimdShape::F32x4,
                op: SimdUnary::Abs,
            },
            0xe1 => SimdOp::Unary {
                shape: SimdShape::F32x4,
                op: SimdUnary::Neg,
            },
            0xe3 => SimdOp::Unary {
                shape: SimdShape::F32x4,
                op: SimdUnary::Sqrt,
            },
            0xe4 => SimdOp::Binary {
                shape: SimdShape::F32x4,
                op: SimdBinary::Add,
            },
            0xe5 => SimdOp::Binary {
                shape: SimdShape::F32x4,
                op: SimdBinary::Sub,
            },
            0xe6 => SimdOp::Binary {
                shape: SimdShape::F32x4,
                op: SimdBinary::Mul,
            },
            0xe7 => SimdOp::Binary {
                shape: SimdShape::F32x4,
                op: SimdBinary::Div,
            },
            0xe8 => SimdOp::Binary {
                shape: SimdShape::F32x4,
                op: SimdBinary::Min,
            },
            0xe9 => SimdOp::Binary {
                shape: SimdShape::F32x4,
                op: SimdBinary::Max,
            },
            0xea => SimdOp::Binary {
                shape: SimdShape::F32x4,
                op: SimdBinary::PMin,
            },
            0xeb => SimdOp::Binary {
                shape: SimdShape::F32x4,
                op: SimdBinary::PMax,
            },
            0xec => SimdOp::Unary {
                shape: SimdShape::F64x2,
                op: SimdUnary::Abs,
            },
            0xed => SimdOp::Unary {
                shape: SimdShape::F64x2,
                op: SimdUnary::Neg,
            },
            0xef => SimdOp::Unary {
                shape: SimdShape::F64x2,
                op: SimdUnary::Sqrt,
            },
            0xf0 => SimdOp::Binary {
                shape: SimdShape::F64x2,
                op: SimdBinary::Add,
            },
            0xf1 => SimdOp::Binary {
                shape: SimdShape::F64x2,
                op: SimdBinary::Sub,
            },
            0xf2 => SimdOp::Binary {
                shape: SimdShape::F64x2,
                op: SimdBinary::Mul,
            },
            0xf3 => SimdOp::Binary {
                shape: SimdShape::F64x2,
                op: SimdBinary::Div,
            },
            0xf4 => SimdOp::Binary {
                shape: SimdShape::F64x2,
                op: SimdBinary::Min,
            },
            0xf5 => SimdOp::Binary {
                shape: SimdShape::F64x2,
                op: SimdBinary::Max,
            },
            0xf6 => SimdOp::Binary {
                shape: SimdShape::F64x2,
                op: SimdBinary::PMin,
            },
            0xf7 => SimdOp::Binary {
                shape: SimdShape::F64x2,
                op: SimdBinary::PMax,
            },
            0xf8 => SimdOp::Convert(SimdConvert::TruncSatF32x4S),
            0xf9 => SimdOp::Convert(SimdConvert::TruncSatF32x4U),
            0xfa => SimdOp::Convert(SimdConvert::ConvertI32x4S),
            0xfb => SimdOp::Convert(SimdConvert::ConvertI32x4U),
            0xfc => SimdOp::Convert(SimdConvert::TruncSatF64x2SZero),
            0xfd => SimdOp::Convert(SimdConvert::TruncSatF64x2UZero),
            0xfe => SimdOp::Convert(SimdConvert::ConvertLowI32x4S),
            0xff => SimdOp::Convert(SimdConvert::ConvertLowI32x4U),
            _ => return Err(Error::malformed(offset, "simd opcode")),
        };
        self.validate_simd_type(op)?;
        self.ops.push(Op::Simd(op));
        Ok(false)
    }

    /// Apply the validation type of one decoded SIMD instruction.
    fn validate_simd_type(&mut self, op: SimdOp) -> Result<(), Error> {
        match op {
            SimdOp::Mem { op, mem, .. } => {
                if op.is_store() || op.is_lane() {
                    self.pop_expect(ValType::V128)?;
                }
                self.pop_expect(self.memory_type(mem)?.index_type())?;
                if !op.is_store() {
                    self.push_val(ValType::V128)?;
                }
            }
            SimdOp::Const(_) => self.push_val(ValType::V128)?,
            SimdOp::Shuffle(_) | SimdOp::Swizzle => {
                self.pop_expect(ValType::V128)?;
                self.pop_expect(ValType::V128)?;
                self.push_val(ValType::V128)?;
            }
            SimdOp::Splat(shape) => {
                self.pop_expect(simd_scalar(shape))?;
                self.push_val(ValType::V128)?;
            }
            SimdOp::ExtractLane { shape, .. } => {
                self.pop_expect(ValType::V128)?;
                self.push_val(simd_scalar(shape))?;
            }
            SimdOp::ReplaceLane { shape, .. } => {
                self.pop_expect(simd_scalar(shape))?;
                self.pop_expect(ValType::V128)?;
                self.push_val(ValType::V128)?;
            }
            SimdOp::Compare { .. }
            | SimdOp::And
            | SimdOp::AndNot
            | SimdOp::Or
            | SimdOp::Xor
            | SimdOp::Binary { .. }
            | SimdOp::Narrow { .. }
            | SimdOp::ExtMul { .. }
            | SimdOp::DotI16x8S
            | SimdOp::RelaxedDotI8x16S => {
                self.pop_expect(ValType::V128)?;
                self.pop_expect(ValType::V128)?;
                self.push_val(ValType::V128)?;
            }
            SimdOp::Bitselect | SimdOp::RelaxedMadd { .. } | SimdOp::RelaxedDotAddI8x16S => {
                self.pop_expect(ValType::V128)?;
                self.pop_expect(ValType::V128)?;
                self.pop_expect(ValType::V128)?;
                self.push_val(ValType::V128)?;
            }
            SimdOp::Not
            | SimdOp::Unary { .. }
            | SimdOp::Extend { .. }
            | SimdOp::ExtAddPairwise { .. }
            | SimdOp::Convert(_) => {
                self.pop_expect(ValType::V128)?;
                self.push_val(ValType::V128)?;
            }
            SimdOp::Shift { .. } => {
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::V128)?;
                self.push_val(ValType::V128)?;
            }
            SimdOp::AnyTrue | SimdOp::AllTrue(_) | SimdOp::Bitmask(_) => {
                self.pop_expect(ValType::V128)?;
                self.push_val(ValType::I32)?;
            }
        }
        Ok(())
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
    /// `ref.eq`: both operands are nullable `eq` references; the result is `i32`.
    ///
    /// Spec: WebAssembly 3.0 §3.3.4 (Reference Instructions).
    fn ref_eq(&mut self) -> Result<bool, Error> {
        let eq = ValType::Ref(RefType {
            nullable: true,
            heap: HeapType::Abstract(AbstractHeap::Eq),
        });
        self.pop_expect(eq)?;
        self.pop_expect(eq)?;
        self.push_val(ValType::I32)?;
        self.ops.push(Op::RefEq);
        Ok(false)
    }

    /// Field types of the struct type at `index`, or invalid `"type mismatch"`.
    fn struct_fields(&self, index: u32) -> Result<Vec<FieldType>, Error> {
        let Some(ty) = self.types.get(to_index(index)?) else {
            return Err(Error::invalid("type mismatch"));
        };
        match &ty.composite {
            Composite::Struct(strukt) => Ok(strukt.fields.clone()),
            _ => Err(Error::invalid("type mismatch")),
        }
    }

    /// Element storage type of the array type at `index`.
    fn array_storage(&self, index: u32) -> Result<StorageType, Error> {
        Ok(self.array_storage_mut(index)?.0)
    }

    /// Element storage type and mutability of the array type at `index`.
    fn array_storage_mut(&self, index: u32) -> Result<(StorageType, bool), Error> {
        let Some(ty) = self.types.get(to_index(index)?) else {
            return Err(Error::invalid("type mismatch"));
        };
        match &ty.composite {
            Composite::Array(array) => Ok((
                array.field.storage,
                matches!(array.field.mutability, Mutability::Var),
            )),
            _ => Err(Error::invalid("type mismatch")),
        }
    }

    /// Array element type unpacked as a validation type, requiring numeric
    /// or vector storage for data-segment forms.
    fn numeric_array_storage(&self, index: u32) -> Result<StorageType, Error> {
        let storage = self.array_storage(index)?;
        if matches!(
            unpacked_storage(storage),
            ValType::I32 | ValType::I64 | ValType::F32 | ValType::F64 | ValType::V128
        ) {
            Ok(storage)
        } else {
            Err(Error::invalid("array type is not numeric or vector"))
        }
    }

    /// Element segment type compatibility for `array.new_elem`/`init_elem`:
    /// the segment reference type must be a subtype of the array element type.
    fn elem_matches_array(&self, type_index: u32, elem: u32) -> Result<StorageType, Error> {
        let storage = self.array_storage(type_index)?;
        let Some(segment) = self.elem_refs.get(to_index(elem)?) else {
            return Err(Error::invalid("type mismatch"));
        };
        let element = unpacked_storage(storage);
        let ValType::Ref(array_ref) = element else {
            return Err(Error::invalid("type mismatch"));
        };
        let seg_val = ValType::Ref(*segment);
        if val_subtype(self.types, seg_val, element) || array_ref == *segment {
            Ok(storage)
        } else {
            Err(Error::invalid("type mismatch"))
        }
    }

    /// GC-prefixed instructions. Struct allocation and field access plus the
    /// core array allocation/element forms are implemented; bulk array and
    /// cast instructions remain unsupported.
    fn gc_prefixed(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        match reader.u32()? {
            0x00 => {
                let type_index = reader.u32()?;
                let fields = self.struct_fields(type_index)?;
                let structref = ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(type_index),
                });
                for field in fields.iter().rev() {
                    self.pop_expect(unpacked_storage(field.storage))?;
                }
                self.push_val(structref)?;
                self.ops.push(Op::StructNew(type_index));
            }
            0x01 => {
                let type_index = reader.u32()?;
                let fields = self.struct_fields(type_index)?;
                if fields
                    .iter()
                    .any(|field| !defaultable_storage(field.storage))
                {
                    return Err(Error::invalid("type mismatch"));
                }
                self.push_val(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(type_index),
                }))?;
                self.ops.push(Op::StructNewDefault(type_index));
            }
            sub @ (0x06 | 0x07) => {
                let type_index = reader.u32()?;
                let storage = self.array_storage(type_index)?;
                if sub == 0x06 {
                    self.pop_expect(ValType::I32)?;
                    self.pop_expect(unpacked_storage(storage))?;
                    self.ops.push(Op::ArrayNew(type_index));
                } else {
                    if !defaultable_storage(storage) {
                        return Err(Error::invalid("type mismatch"));
                    }
                    self.pop_expect(ValType::I32)?;
                    self.ops.push(Op::ArrayNewDefault(type_index));
                }
                self.push_val(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(type_index),
                }))?;
            }
            0x08 => {
                let type_index = reader.u32()?;
                let count = reader.u32()?;
                let storage = self.array_storage(type_index)?;
                for _ in 0..count {
                    self.pop_expect(unpacked_storage(storage))?;
                }
                self.push_val(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(type_index),
                }))?;
                self.ops.push(Op::ArrayNewFixed { type_index, count });
            }
            sub @ (0x0B..=0x0D) => {
                let type_index = reader.u32()?;
                let storage = self.array_storage(type_index)?;
                let packed = !matches!(storage, StorageType::Val(_));
                if sub == 0x0B && packed {
                    return Err(Error::invalid("type mismatch"));
                }
                if sub != 0x0B && !packed {
                    return Err(Error::invalid("type mismatch"));
                }
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(type_index),
                }))?;
                self.push_val(unpacked_storage(storage))?;
                self.ops.push(Op::ArrayGet {
                    type_index,
                    sign: match sub {
                        0x0C => Some(true),
                        0x0D => Some(false),
                        _ => None,
                    },
                });
            }
            0x0E => {
                let type_index = reader.u32()?;
                let (storage, mutable) = self.array_storage_mut(type_index)?;
                if !mutable {
                    return Err(Error::invalid("immutable array"));
                }
                self.pop_expect(unpacked_storage(storage))?;
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(type_index),
                }))?;
                self.ops.push(Op::ArraySet(type_index));
            }
            0x09 => {
                let type_index = reader.u32()?;
                let data = reader.u32()?;
                let _ = self.numeric_array_storage(type_index)?;
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::I32)?;
                self.push_val(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(type_index),
                }))?;
                self.ops.push(Op::ArrayNewData { type_index, data });
            }
            0x0A => {
                let type_index = reader.u32()?;
                let elem = reader.u32()?;
                let _ = self.elem_matches_array(type_index, elem)?;
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::I32)?;
                self.push_val(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(type_index),
                }))?;
                self.ops.push(Op::ArrayNewElem { type_index, elem });
            }
            0x10 => {
                let type_index = reader.u32()?;
                let (storage, mutable) = self.array_storage_mut(type_index)?;
                if !mutable {
                    return Err(Error::invalid("immutable array"));
                }
                self.pop_expect(ValType::I32)?;
                self.pop_expect(unpacked_storage(storage))?;
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(type_index),
                }))?;
                self.ops.push(Op::ArrayFill(type_index));
            }
            0x11 => {
                let dst = reader.u32()?;
                let src = reader.u32()?;
                let (dst_storage, mutable) = self.array_storage_mut(dst)?;
                if !mutable {
                    return Err(Error::invalid("immutable array"));
                }
                let src_storage = self.array_storage(src)?;
                if !crate::types::storage_subtype_pub(self.types, src_storage, dst_storage) {
                    return Err(Error::invalid("array types do not match"));
                }
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(src),
                }))?;
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(dst),
                }))?;
                self.ops.push(Op::ArrayCopy { dst, src });
            }
            sub @ (0x12 | 0x13) => {
                let type_index = reader.u32()?;
                let segment = reader.u32()?;
                let (_storage, mutable) = self.array_storage_mut(type_index)?;
                if !mutable {
                    return Err(Error::invalid("immutable array"));
                }
                if sub == 0x12 {
                    let _ = self.numeric_array_storage(type_index)?;
                } else {
                    let _ = self.elem_matches_array(type_index, segment)?;
                }
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::I32)?;
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(type_index),
                }))?;
                self.ops.push(if sub == 0x12 {
                    Op::ArrayInitData {
                        type_index,
                        data: segment,
                    }
                } else {
                    Op::ArrayInitElem {
                        type_index,
                        elem: segment,
                    }
                });
            }
            0x0F => {
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Abstract(AbstractHeap::Array),
                }))?;
                self.push_val(ValType::I32)?;
                self.ops.push(Op::ArrayLen);
            }
            sub @ (0x02..=0x04) => {
                let type_index = reader.u32()?;
                let field_index = reader.u32()?;
                let fields = self.struct_fields(type_index)?;
                let Some(field) = fields.get(to_index(field_index)?) else {
                    return Err(Error::invalid("type mismatch"));
                };
                let packed = !matches!(field.storage, StorageType::Val(_));
                if sub == 0x02 && packed {
                    return Err(Error::invalid("type mismatch"));
                }
                if sub != 0x02 && !packed {
                    return Err(Error::invalid("type mismatch"));
                }
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(type_index),
                }))?;
                self.push_val(unpacked_storage(field.storage))?;
                self.ops.push(Op::StructGet {
                    type_index,
                    field: field_index,
                    sign: match sub {
                        0x03 => Some(true),
                        0x04 => Some(false),
                        _ => None,
                    },
                });
            }
            0x05 => {
                let type_index = reader.u32()?;
                let field_index = reader.u32()?;
                let fields = self.struct_fields(type_index)?;
                let Some(field) = fields.get(to_index(field_index)?) else {
                    return Err(Error::invalid("type mismatch"));
                };
                if !matches!(field.mutability, Mutability::Var) {
                    return Err(Error::invalid("immutable field"));
                }
                self.pop_expect(unpacked_storage(field.storage))?;
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Index(type_index),
                }))?;
                self.ops.push(Op::StructSet {
                    type_index,
                    field: field_index,
                });
            }
            sub @ (0x18 | 0x19) => {
                let flags = reader.u8()?;
                if flags & 0xFC != 0 {
                    return Err(Error::malformed(reader.abs(), "malformed br_on_cast flags"));
                }
                let label = reader.u32()?;
                let ht1 = parse_heap(reader)?;
                let ht2 = parse_heap(reader)?;
                let rt1 = RefType {
                    nullable: flags & 1 != 0,
                    heap: ht1,
                };
                let rt2 = RefType {
                    nullable: flags & 2 != 0,
                    heap: ht2,
                };
                for heap in [ht1, ht2] {
                    if crate::types::heap_subtype(
                        self.types,
                        heap,
                        HeapType::Abstract(AbstractHeap::Cont),
                    ) {
                        return Err(Error::invalid("invalid cast to continuation types"));
                    }
                }
                // The target type must be a subtype of the source type.
                let rt1_val = ValType::Ref(rt1);
                let rt2_val = ValType::Ref(rt2);
                if !val_subtype(self.types, rt2_val, rt1_val) {
                    return Err(Error::invalid("type mismatch"));
                }
                // The label must be a reference target whose last type
                // accepts the narrowed or difference reference type.
                let types = self.label_types(label)?;
                let Some(last) = types.last() else {
                    return Err(Error::invalid("type mismatch"));
                };
                let diff = RefType {
                    nullable: if rt2.nullable { false } else { rt1.nullable },
                    heap: rt1.heap,
                };
                let branched = if sub == 0x18 {
                    rt2_val
                } else {
                    ValType::Ref(diff)
                };
                if !val_subtype(self.types, branched, *last) {
                    return Err(Error::invalid("type mismatch"));
                }
                // Input: the label prefix followed by the source reference;
                // output: the prefix followed by the fallthrough type.
                self.pop_expect(rt1_val)?;
                let prefix = types[..types.len() - 1].to_vec();
                self.pop_types(&prefix)?;
                self.push_types(&prefix)?;
                self.push_val(if sub == 0x18 {
                    ValType::Ref(diff)
                } else {
                    rt2_val
                })?;
                self.ops.push(Op::BrOnCast {
                    label,
                    rt2_nullable: rt2.nullable,
                    rt2_heap: rt2.heap,
                    fail: sub == 0x19,
                });
            }
            sub @ (0x14..=0x17) => {
                let heap = parse_heap(reader)?;
                if let HeapType::Index(index) = heap {
                    if to_index(index)? >= self.types.len() {
                        return Err(Error::invalid("type mismatch"));
                    }
                }
                if crate::types::heap_subtype(
                    self.types,
                    heap,
                    HeapType::Abstract(AbstractHeap::Cont),
                ) {
                    return Err(Error::invalid("invalid cast to continuation types"));
                }
                let nullable = matches!(sub, 0x15 | 0x17);
                let top = top_of_heap(self.types, heap);
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Abstract(top),
                }))?;
                if sub <= 0x15 {
                    self.push_val(ValType::I32)?;
                    self.ops.push(Op::RefTest { nullable, heap });
                } else {
                    self.push_val(ValType::Ref(RefType { nullable, heap }))?;
                    self.ops.push(Op::RefCast { nullable, heap });
                }
            }
            sub @ (0x1A | 0x1B) => {
                // `any.convert_extern` internalizes extern into `any`;
                // `extern.convert_any` externalizes `any` into extern. The
                // nullability of the operand is preserved in both directions.
                let (from, to) = if sub == 0x1A {
                    (AbstractHeap::Extern, AbstractHeap::Any)
                } else {
                    (AbstractHeap::Any, AbstractHeap::Extern)
                };
                let nullable = self.pop_nullable_ref(from)?;
                self.push_val(ValType::Ref(RefType {
                    nullable,
                    heap: HeapType::Abstract(to),
                }))?;
                self.ops.push(if sub == 0x1A {
                    Op::AnyConvertExtern
                } else {
                    Op::ExternConvertAny
                });
            }
            0x1C => {
                self.pop_expect(ValType::I32)?;
                self.push_val(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Abstract(AbstractHeap::I31),
                }))?;
                self.ops.push(Op::RefI31);
            }
            sub @ (0x1D | 0x1E) => {
                self.pop_expect(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Abstract(AbstractHeap::I31),
                }))?;
                self.push_val(ValType::I32)?;
                self.ops.push(Op::I31Get {
                    signed: sub == 0x1D,
                });
            }
            _ => return Err(Error::unsupported("instruction")),
        }
        Ok(false)
    }

    /// Wide-arithmetic operations: `add128`/`sub128` take four `i64`
    /// operands and `mul_wide_*` take two; all produce a `lo, hi` pair.
    fn wide(&mut self, op: crate::op::WideOp) -> Result<bool, Error> {
        use crate::op::WideOp;
        let operands = match op {
            WideOp::Add128 | WideOp::Sub128 => 4,
            WideOp::MulWideS | WideOp::MulWideU => 2,
        };
        for _ in 0..operands {
            self.pop_expect(ValType::I64)?;
        }
        self.push_val(ValType::I64)?;
        self.push_val(ValType::I64)?;
        self.ops.push(Op::Wide(op));
        Ok(false)
    }

    /// Threads proposal atomic memory instructions (`0xFE` prefix). Atomic
    /// alignment must equal the access size exactly, and wait/notify carry
    /// their result count on the stack.
    /// Spec: WebAssembly threads proposal (atomic instructions).
    fn atomic(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        use crate::op::{AtomicAccess, AtomicOp, RmwKind};
        let sub = reader.u32()?;
        if sub == 0x03 {
            if reader.u8()? != 0x00 {
                return Err(Error::malformed(reader.abs(), "zero flag expected"));
            }
            self.ops.push(Op::AtomicFence);
            return Ok(false);
        }
        let op = match sub {
            0x00 => None,
            0x01 => None,
            0x02 => None,
            0x10 => Some(AtomicOp::Load(AtomicAccess::I32)),
            0x11 => Some(AtomicOp::Load(AtomicAccess::I64)),
            0x12 => Some(AtomicOp::Load(AtomicAccess::I32x8)),
            0x13 => Some(AtomicOp::Load(AtomicAccess::I32x16)),
            0x14 => Some(AtomicOp::Load(AtomicAccess::I64x8)),
            0x15 => Some(AtomicOp::Load(AtomicAccess::I64x16)),
            0x16 => Some(AtomicOp::Load(AtomicAccess::I64x32)),
            0x17 => Some(AtomicOp::Store(AtomicAccess::I32)),
            0x18 => Some(AtomicOp::Store(AtomicAccess::I64)),
            0x19 => Some(AtomicOp::Store(AtomicAccess::I32x8)),
            0x1A => Some(AtomicOp::Store(AtomicAccess::I32x16)),
            0x1B => Some(AtomicOp::Store(AtomicAccess::I64x8)),
            0x1C => Some(AtomicOp::Store(AtomicAccess::I64x16)),
            0x1D => Some(AtomicOp::Store(AtomicAccess::I64x32)),
            0x1E => Some(AtomicOp::Rmw(RmwKind::Add, AtomicAccess::I32)),
            0x1F => Some(AtomicOp::Rmw(RmwKind::Add, AtomicAccess::I64)),
            0x20 => Some(AtomicOp::Rmw(RmwKind::Add, AtomicAccess::I32x8)),
            0x21 => Some(AtomicOp::Rmw(RmwKind::Add, AtomicAccess::I32x16)),
            0x22 => Some(AtomicOp::Rmw(RmwKind::Add, AtomicAccess::I64x8)),
            0x23 => Some(AtomicOp::Rmw(RmwKind::Add, AtomicAccess::I64x16)),
            0x24 => Some(AtomicOp::Rmw(RmwKind::Add, AtomicAccess::I64x32)),
            0x25 => Some(AtomicOp::Rmw(RmwKind::Sub, AtomicAccess::I32)),
            0x26 => Some(AtomicOp::Rmw(RmwKind::Sub, AtomicAccess::I64)),
            0x27 => Some(AtomicOp::Rmw(RmwKind::Sub, AtomicAccess::I32x8)),
            0x28 => Some(AtomicOp::Rmw(RmwKind::Sub, AtomicAccess::I32x16)),
            0x29 => Some(AtomicOp::Rmw(RmwKind::Sub, AtomicAccess::I64x8)),
            0x2A => Some(AtomicOp::Rmw(RmwKind::Sub, AtomicAccess::I64x16)),
            0x2B => Some(AtomicOp::Rmw(RmwKind::Sub, AtomicAccess::I64x32)),
            0x2C => Some(AtomicOp::Rmw(RmwKind::And, AtomicAccess::I32)),
            0x2D => Some(AtomicOp::Rmw(RmwKind::And, AtomicAccess::I64)),
            0x2E => Some(AtomicOp::Rmw(RmwKind::And, AtomicAccess::I32x8)),
            0x2F => Some(AtomicOp::Rmw(RmwKind::And, AtomicAccess::I32x16)),
            0x30 => Some(AtomicOp::Rmw(RmwKind::And, AtomicAccess::I64x8)),
            0x31 => Some(AtomicOp::Rmw(RmwKind::And, AtomicAccess::I64x16)),
            0x32 => Some(AtomicOp::Rmw(RmwKind::And, AtomicAccess::I64x32)),
            0x33 => Some(AtomicOp::Rmw(RmwKind::Or, AtomicAccess::I32)),
            0x34 => Some(AtomicOp::Rmw(RmwKind::Or, AtomicAccess::I64)),
            0x35 => Some(AtomicOp::Rmw(RmwKind::Or, AtomicAccess::I32x8)),
            0x36 => Some(AtomicOp::Rmw(RmwKind::Or, AtomicAccess::I32x16)),
            0x37 => Some(AtomicOp::Rmw(RmwKind::Or, AtomicAccess::I64x8)),
            0x38 => Some(AtomicOp::Rmw(RmwKind::Or, AtomicAccess::I64x16)),
            0x39 => Some(AtomicOp::Rmw(RmwKind::Or, AtomicAccess::I64x32)),
            0x3A => Some(AtomicOp::Rmw(RmwKind::Xor, AtomicAccess::I32)),
            0x3B => Some(AtomicOp::Rmw(RmwKind::Xor, AtomicAccess::I64)),
            0x3C => Some(AtomicOp::Rmw(RmwKind::Xor, AtomicAccess::I32x8)),
            0x3D => Some(AtomicOp::Rmw(RmwKind::Xor, AtomicAccess::I32x16)),
            0x3E => Some(AtomicOp::Rmw(RmwKind::Xor, AtomicAccess::I64x8)),
            0x3F => Some(AtomicOp::Rmw(RmwKind::Xor, AtomicAccess::I64x16)),
            0x40 => Some(AtomicOp::Rmw(RmwKind::Xor, AtomicAccess::I64x32)),
            0x41 => Some(AtomicOp::Rmw(RmwKind::Xchg, AtomicAccess::I32)),
            0x42 => Some(AtomicOp::Rmw(RmwKind::Xchg, AtomicAccess::I64)),
            0x43 => Some(AtomicOp::Rmw(RmwKind::Xchg, AtomicAccess::I32x8)),
            0x44 => Some(AtomicOp::Rmw(RmwKind::Xchg, AtomicAccess::I32x16)),
            0x45 => Some(AtomicOp::Rmw(RmwKind::Xchg, AtomicAccess::I64x8)),
            0x46 => Some(AtomicOp::Rmw(RmwKind::Xchg, AtomicAccess::I64x16)),
            0x47 => Some(AtomicOp::Rmw(RmwKind::Xchg, AtomicAccess::I64x32)),
            0x48 => Some(AtomicOp::Cmpxchg(AtomicAccess::I32)),
            0x49 => Some(AtomicOp::Cmpxchg(AtomicAccess::I64)),
            0x4A => Some(AtomicOp::Cmpxchg(AtomicAccess::I32x8)),
            0x4B => Some(AtomicOp::Cmpxchg(AtomicAccess::I32x16)),
            0x4C => Some(AtomicOp::Cmpxchg(AtomicAccess::I64x8)),
            0x4D => Some(AtomicOp::Cmpxchg(AtomicAccess::I64x16)),
            0x4E => Some(AtomicOp::Cmpxchg(AtomicAccess::I64x32)),
            _ => return Err(Error::malformed(reader.abs(), "illegal opcode")),
        };
        let width = |access: AtomicAccess| match access.val_type() {
            crate::op::Width::I32 => ValType::I32,
            crate::op::Width::I64 => ValType::I64,
        };
        match (sub, op) {
            (0x00, None) => {
                let (mem, offset) = self.atomic_memarg(reader, 4)?;
                self.pop_expect(ValType::I32)?;
                self.pop_expect(self.memory_type(mem)?.index_type())?;
                self.push_val(ValType::I32)?;
                self.ops.push(Op::AtomicNotify { mem, offset });
            }
            (0x01, None) => {
                let (mem, offset) = self.atomic_memarg(reader, 4)?;
                self.pop_expect(ValType::I64)?;
                self.pop_expect(ValType::I32)?;
                self.pop_expect(self.memory_type(mem)?.index_type())?;
                self.push_val(ValType::I32)?;
                self.ops.push(Op::AtomicWait32 { mem, offset });
            }
            (0x02, None) => {
                let (mem, offset) = self.atomic_memarg(reader, 8)?;
                self.pop_expect(ValType::I64)?;
                self.pop_expect(ValType::I64)?;
                self.pop_expect(self.memory_type(mem)?.index_type())?;
                self.push_val(ValType::I32)?;
                self.ops.push(Op::AtomicWait64 { mem, offset });
            }
            (_, Some(op)) => {
                let access = op.access();
                let (mem, offset) = self.atomic_memarg(reader, access.access_size())?;
                let ty = width(access);
                match op {
                    AtomicOp::Load(_) => {
                        self.pop_expect(self.memory_type(mem)?.index_type())?;
                        self.push_val(ty)?;
                    }
                    AtomicOp::Store(_) => {
                        self.pop_expect(ty)?;
                        self.pop_expect(self.memory_type(mem)?.index_type())?;
                    }
                    AtomicOp::Rmw(_, _) => {
                        self.pop_expect(ty)?;
                        self.pop_expect(self.memory_type(mem)?.index_type())?;
                        self.push_val(ty)?;
                    }
                    AtomicOp::Cmpxchg(_) => {
                        self.pop_expect(ty)?;
                        self.pop_expect(ty)?;
                        self.pop_expect(self.memory_type(mem)?.index_type())?;
                        self.push_val(ty)?;
                    }
                }
                self.ops.push(Op::AtomicMem { op, mem, offset });
            }
            _ => return Err(Error::broken("atomic decode")),
        }
        Ok(false)
    }

    /// Decode an atomic memory argument. Atomic alignment must equal the
    /// access size exactly, unlike plain accesses which only bound it.
    fn atomic_memarg(&self, reader: &mut Reader<'_>, access: u32) -> Result<(u32, u64), Error> {
        let at = reader.abs();
        let flags = reader.u32()?;
        if flags >= 128 {
            return Err(Error::malformed(at, "malformed memop flags"));
        }
        let (align, mem) = if flags >= 64 {
            (flags - 64, reader.u32()?)
        } else {
            (flags, 0)
        };
        let offset = reader.u64()?;
        self.memory_index(mem)?;
        if 1u64.checked_shl(align).unwrap_or(0) != u64::from(access) {
            return Err(Error::invalid("atomic alignment"));
        }
        if !memory64::offset_fits(self.memory_type(mem)?.memory64, offset) {
            return Err(Error::invalid("offset out of range"));
        }
        Ok((mem, offset))
    }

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
            0x13 => self.wide(crate::op::WideOp::Add128),
            0x14 => self.wide(crate::op::WideOp::Sub128),
            0x15 => self.wide(crate::op::WideOp::MulWideS),
            0x16 => self.wide(crate::op::WideOp::MulWideU),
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
        let at = self.table_index_type(table)?;
        // Upstream types table.init as `[at i32 i32]`: the destination
        // index uses the table index type; segment offset and length are
        // always i32.
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(at)?;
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
            .ok_or(Error::invalid_indexed("unknown table", dst))?;
        let src_table = self
            .tables
            .get(to_index(src)?)
            .ok_or(Error::invalid_indexed("unknown table", src))?;
        let src_ty = ValType::Ref(RefType {
            nullable: src_table.nullable,
            heap: src_table.heap,
        });
        let dst_ty = ValType::Ref(RefType {
            nullable: dst_table.nullable,
            heap: dst_table.heap,
        });
        if dst_table.kind != src_table.kind || !val_subtype(self.types, src_ty, dst_ty) {
            return Err(Error::invalid("type mismatch"));
        }
        let dst_at = self.table_index_type(dst)?;
        let src_at = self.table_index_type(src)?;
        // The length operand uses the narrower of the two index types.
        let len_ty = if dst_at == ValType::I64 && src_at == ValType::I64 {
            ValType::I64
        } else {
            ValType::I32
        };
        self.pop_expect(len_ty)?;
        self.pop_expect(src_at)?;
        self.pop_expect(dst_at)?;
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
        let at = self.table_index_type(index)?;
        self.pop_expect(at)?;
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
        let at = self.table_index_type(index)?;
        self.pop_expect(ty)?;
        self.pop_expect(at)?;
        self.ops.push(Op::TableSet(index));
        Ok(false)
    }

    /// Spec: WebAssembly 3.0 §3.3.4 (Reference Instructions).
    /// Push a null of the decoded reference heap.
    fn ref_null(&mut self, reader: &mut Reader<'_>, offset: usize) -> Result<bool, Error> {
        let value = reader.s33()?;
        let heap = if value >= 0 {
            let index = u32::try_from(value).map_err(|_| Error::malformed(offset, "heap type"))?;
            if self.types.get(to_index(index)?).is_none() {
                return Err(Error::invalid("unknown type"));
            }
            HeapType::Index(index)
        } else {
            let heap = match value {
                -12 => AbstractHeap::NoExn,
                -13 => AbstractHeap::NoFunc,
                -14 => AbstractHeap::NoExtern,
                -15 => AbstractHeap::None,
                -16 => AbstractHeap::Func,
                -17 => AbstractHeap::Extern,
                -18 => AbstractHeap::Any,
                -19 => AbstractHeap::Eq,
                -20 => AbstractHeap::I31,
                -21 => AbstractHeap::Struct,
                -22 => AbstractHeap::Array,
                -23 => AbstractHeap::Exn,
                _ => return Err(Error::malformed(offset, "heap type")),
            };
            HeapType::Abstract(heap)
        };
        let ty = ValType::Ref(RefType {
            nullable: true,
            heap,
        });
        let op = match heap {
            HeapType::Abstract(AbstractHeap::Extern) => Op::RefNullExtern,
            HeapType::Abstract(AbstractHeap::Exn) => Op::RefNullExn,
            HeapType::Abstract(AbstractHeap::Func) => Op::RefNull,
            HeapType::Index(index)
                if matches!(
                    self.types.get(to_index(index)?).map(|ty| &ty.composite),
                    Some(Composite::Func(_))
                ) =>
            {
                Op::RefNull
            }
            _ => Op::RefNullTyped(null_heap_class(self.types, heap)),
        };
        self.push_val(ty)?;
        self.ops.push(op);
        Ok(false)
    }

    /// Pop a value from a supported reference heap.
    fn pop_ref(&mut self) -> Result<Stk, Error> {
        let actual = self.pop_stk()?;
        match actual {
            Stk::Unknown => Ok(actual),
            Stk::Val(ValType::Ref(_)) => Ok(actual),
            _ => Err(Error::invalid("type mismatch")),
        }
    }

    fn nonnull(ty: ValType) -> Result<ValType, Error> {
        match ty {
            ValType::Ref(RefType { nullable: _, heap }) => Ok(ValType::Ref(RefType {
                nullable: false,
                heap,
            })),
            _ => Err(Error::invalid("type mismatch")),
        }
    }

    /// Push the non-null form of `actual`. A polymorphic operand is still
    /// known to be a reference afterward.
    fn push_nonnull(&mut self, actual: Stk) -> Result<(), Error> {
        match actual {
            Stk::Unknown | Stk::UnknownRef => self.stack.push(Stk::UnknownRef),
            Stk::Val(ty) => {
                let ty = Self::nonnull(ty)?;
                self.push_val(ty)?;
            }
        }
        Ok(())
    }

    /// The label's last type must accept the non-null narrowing of the operand.
    fn same_nonnull(&self, actual: Stk, expected: ValType) -> bool {
        let Ok(expected) = stk_of(self.types, expected) else {
            return false;
        };
        match (actual, expected) {
            (
                Stk::Unknown,
                Stk::Val(ValType::Ref(RefType {
                    nullable: false, ..
                })),
            ) => true,
            (Stk::Val(actual), Stk::Val(expected)) => {
                let Ok(narrowed) = Self::nonnull(actual) else {
                    return false;
                };
                val_subtype(self.types, narrowed, expected)
            }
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
        if !self.refs.contains(&index) {
            return Err(Error::invalid("undeclared function reference"));
        }
        let type_index = self
            .funcs
            .get(to_index(index)?)
            .ok_or(Error::invalid("function index"))?
            .type_index;
        self.push_val(ValType::Ref(RefType {
            nullable: false,
            heap: HeapType::Index(type_index),
        }))?;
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
        let at = self.table_index_type(index)?;
        self.pop_expect(at)?;
        self.pop_expect(ty)?;
        self.push_val(at)?;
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
        let at = self.table_index_type(index)?;
        self.pop_expect(at)?;
        self.pop_expect(ty)?;
        self.pop_expect(at)?;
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
        let at = self.table_index_type(table_index)?;
        self.push_types(&[at])?;
        self.ops.push(Op::TableSize(table_index));
        Ok(false)
    }

    /// Element type of table `index`, or `"table index"` when it is missing.
    fn elem_kind(&self, index: u32) -> Result<ElemKind, Error> {
        self.tables
            .get(to_index(index)?)
            .map(|table| table.kind)
            .ok_or(Error::invalid_indexed("unknown table", index))
    }

    /// Reference type stored by table `index`, including nullability.
    /// Index type of one table's operands: `i64` for memory64-style tables.
    fn table_index_type(&self, index: u32) -> Result<ValType, Error> {
        let table = self
            .tables
            .get(to_index(index)?)
            .ok_or(Error::invalid_indexed("unknown table", index))?;
        Ok(if table.table64 {
            ValType::I64
        } else {
            ValType::I32
        })
    }

    fn table_val(&self, index: u32) -> Result<ValType, Error> {
        let table = self
            .tables
            .get(to_index(index)?)
            .ok_or(Error::invalid_indexed("unknown table", index))?;
        Ok(ValType::Ref(RefType {
            nullable: table.nullable,
            heap: table.heap,
        }))
    }

    /// `memory.init`: data index, then memory index. Stack is `n`, `src`, `dest`.
    ///
    /// The data index is checked after the data section is decoded.
    fn memory_init(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let data = reader.u32()?;
        let mem = reader.u32()?;
        let at = self.memory_type(mem)?.index_type();
        // Upstream types memory.init as `[at i32 i32]`: the destination
        // address uses the memory index type; segment offset and length
        // are always i32.
        self.pop_expect(ValType::I32)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(at)?;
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
        let at = self.memory_type(index)?.index_type();
        self.pop_expect(at)?;
        self.pop_expect(ValType::I32)?;
        self.pop_expect(at)?;
        self.ops.push(Op::MemoryFill(index));
        Ok(false)
    }

    /// `memory.copy`: destination memory, then source memory. Stack is `n`, `src`, `dest`.
    fn memory_copy(&mut self, reader: &mut Reader<'_>) -> Result<bool, Error> {
        let dst = reader.u32()?;
        let src = reader.u32()?;
        let dst_ty = self.memory_type(dst)?;
        let src_ty = self.memory_type(src)?;
        // The length operand uses the narrower of the two index types.
        let len_ty = if dst_ty.memory64 && src_ty.memory64 {
            ValType::I64
        } else {
            ValType::I32
        };
        self.pop_expect(len_ty)?;
        self.pop_expect(src_ty.index_type())?;
        self.pop_expect(dst_ty.index_type())?;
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

fn simd_mem_op(sub: u32) -> Option<SimdMemOp> {
    Some(match sub {
        0 => SimdMemOp::Load,
        1 => SimdMemOp::Load8x8S,
        2 => SimdMemOp::Load8x8U,
        3 => SimdMemOp::Load16x4S,
        4 => SimdMemOp::Load16x4U,
        5 => SimdMemOp::Load32x2S,
        6 => SimdMemOp::Load32x2U,
        7 => SimdMemOp::Load8Splat,
        8 => SimdMemOp::Load16Splat,
        9 => SimdMemOp::Load32Splat,
        10 => SimdMemOp::Load64Splat,
        11 => SimdMemOp::Store,
        84 => SimdMemOp::LoadLane { width: 1, lane: 0 },
        85 => SimdMemOp::LoadLane { width: 2, lane: 0 },
        86 => SimdMemOp::LoadLane { width: 4, lane: 0 },
        87 => SimdMemOp::LoadLane { width: 8, lane: 0 },
        88 => SimdMemOp::StoreLane { width: 1, lane: 0 },
        89 => SimdMemOp::StoreLane { width: 2, lane: 0 },
        90 => SimdMemOp::StoreLane { width: 4, lane: 0 },
        91 => SimdMemOp::StoreLane { width: 8, lane: 0 },
        92 => SimdMemOp::Load32Zero,
        93 => SimdMemOp::Load64Zero,
        _ => return None,
    })
}

fn simd_int_cmp(shape: SimdShape, index: u32) -> SimdOp {
    let op = match index {
        0 => SimdCmp::Eq,
        1 => SimdCmp::Ne,
        2 => SimdCmp::LtS,
        3 => SimdCmp::LtU,
        4 => SimdCmp::GtS,
        5 => SimdCmp::GtU,
        6 => SimdCmp::LeS,
        7 => SimdCmp::LeU,
        8 => SimdCmp::GeS,
        _ => SimdCmp::GeU,
    };
    SimdOp::Compare { shape, op }
}

fn simd_float_cmp(shape: SimdShape, index: u32) -> SimdOp {
    let op = match index {
        0 => SimdCmp::Eq,
        1 => SimdCmp::Ne,
        2 => SimdCmp::Lt,
        3 => SimdCmp::Gt,
        4 => SimdCmp::Le,
        _ => SimdCmp::Ge,
    };
    SimdOp::Compare { shape, op }
}

fn simd_scalar(shape: SimdShape) -> ValType {
    match shape {
        SimdShape::I8x16 | SimdShape::I16x8 | SimdShape::I32x4 => ValType::I32,
        SimdShape::I64x2 => ValType::I64,
        SimdShape::F32x4 => ValType::F32,
        SimdShape::F64x2 => ValType::F64,
    }
}

fn unsupported_opcode(opcode: u8) -> bool {
    let _ = opcode;
    false
}
