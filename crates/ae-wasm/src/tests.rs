//! Interpreter, validator, and struct-allocation checks.
//!
//! These are hand-written modules. They are not the WebAssembly spec suite or WPT.

use ae_gc::GcConfig;
use ae_gc::cage::CAGE_CHUNK_SIZE;

use crate::{Engine, Error, ImportValue, Instance, Module, StructInit, Trap, Value};

fn test_engine() -> Result<Engine, Error> {
    Engine::with_config(GcConfig {
        reserved_bytes: 16 * CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: CAGE_CHUNK_SIZE,
        tenure_age: 2,
    })
}

fn leb(mut value: u32) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let low = value & 0x7F;
        value >>= 7;
        let Ok(mut byte) = u8::try_from(low) else {
            break;
        };
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
    out
}

fn leb64(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let low = value & 0x7F;
        value >>= 7;
        let mut byte = u8::try_from(low).unwrap_or(0);
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
    out
}

fn sleb32(mut value: i32) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut byte = u8::try_from(value & 0x7F).unwrap_or(0);
        value >>= 7;
        let done = (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0);
        if !done {
            byte |= 0x80;
        }
        out.push(byte);
        if done {
            break;
        }
    }
    out
}

fn push_i32_const(body: &mut Vec<u8>, value: i32) {
    body.push(0x41);
    body.extend(sleb32(value));
}

fn test_body(build: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut body = vec![0x00];
    build(&mut body);
    body.push(0x0B);
    body
}

fn push_memarg(body: &mut Vec<u8>, memory: Option<u32>, align: u32, offset: u64) {
    let flags = memory.map_or(align, |_| align + 0x40);
    body.extend(leb(flags));
    if let Some(memory) = memory {
        body.extend(leb(memory));
    }
    body.extend(leb64(offset));
}

fn push_load_store(body: &mut Vec<u8>, opcode: u8, memory: Option<u32>, align: u32, offset: u64) {
    body.push(opcode);
    push_memarg(body, memory, align, offset);
}

fn push_memory_fill(body: &mut Vec<u8>, memory: u32, dest: i32, value: i32, len: i32) {
    push_i32_const(body, dest);
    push_i32_const(body, value);
    push_i32_const(body, len);
    body.extend([0xFC, 0x0B]);
    body.extend(leb(memory));
}

fn push_memory_copy(body: &mut Vec<u8>, dst: u32, src: u32, dest: i32, source: i32, len: i32) {
    push_i32_const(body, dest);
    push_i32_const(body, source);
    push_i32_const(body, len);
    body.extend([0xFC, 0x0A]);
    body.extend(leb(dst));
    body.extend(leb(src));
}

fn push_memory_init(body: &mut Vec<u8>, memory: u32, data: u32, dest: i32, source: i32, len: i32) {
    push_i32_const(body, dest);
    push_i32_const(body, source);
    push_i32_const(body, len);
    body.extend([0xFC, 0x08]);
    body.extend(leb(data));
    body.extend(leb(memory));
}

fn section(id: u8, payload: &[u8]) -> Result<Vec<u8>, Error> {
    let len = u32::try_from(payload.len()).map_err(|_| Error::resource("section"))?;
    let mut out = vec![id];
    out.extend(leb(len));
    out.extend_from_slice(payload);
    Ok(out)
}

fn module_bytes(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    for part in parts {
        out.extend(part);
    }
    out
}

fn func_section(type_indices: &[u8]) -> Result<Vec<u8>, Error> {
    let mut payload =
        leb(u32::try_from(type_indices.len()).map_err(|_| Error::resource("function"))?);
    payload.extend_from_slice(type_indices);
    section(3, &payload)
}

fn exports(items: &[(&str, u8, u8)]) -> Result<Vec<u8>, Error> {
    let mut payload = leb(u32::try_from(items.len()).map_err(|_| Error::resource("export"))?);
    for (name, kind, index) in items {
        let len = u8::try_from(name.len()).map_err(|_| Error::resource("export"))?;
        payload.push(len);
        payload.extend(name.as_bytes());
        payload.push(*kind);
        payload.push(*index);
    }
    section(7, &payload)
}

fn code(bodies: &[&[u8]]) -> Result<Vec<u8>, Error> {
    let mut payload = leb(u32::try_from(bodies.len()).map_err(|_| Error::resource("code"))?);
    for body in bodies {
        let len = u32::try_from(body.len()).map_err(|_| Error::resource("code"))?;
        payload.extend(leb(len));
        payload.extend_from_slice(body);
    }
    section(0x0A, &payload)
}

fn single(type_payload: &[u8], name: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
    Ok(module_bytes(&[
        section(1, type_payload)?,
        func_section(&[0])?,
        exports(&[(name, 0, 0)])?,
        code(&[body])?,
    ]))
}

fn instantiate(bytes: &[u8]) -> Result<Instance, Error> {
    let module = Module::parse(bytes)?;
    Instance::instantiate(&module, Vec::new())
}

fn invoke(bytes: &[u8], name: &str, args: &[Value]) -> Result<Vec<Value>, Error> {
    instantiate(bytes)?.invoke(name, args)
}

fn i32(value: i32) -> Value {
    Value::I32(u32::from_ne_bytes(value.to_ne_bytes()))
}

fn i64(value: i64) -> Value {
    Value::I64(u64::from_ne_bytes(value.to_ne_bytes()))
}

fn push_f32(body: &mut Vec<u8>, value: f32) {
    body.push(0x43);
    body.extend(value.to_le_bytes());
}

fn push_f64(body: &mut Vec<u8>, value: f64) {
    body.push(0x44);
    body.extend(value.to_le_bytes());
}

fn run_f64(opcode: u8, values: &[f64]) -> Result<u64, Error> {
    let mut body = vec![0x00];
    for value in values {
        push_f64(&mut body, *value);
    }
    body.extend([opcode, 0x0B]);
    let module = single(&[1, 0x60, 0, 1, 0x7C], "run", &body)?;
    only_f64_bits(invoke(&module, "run", &[])?)
}

fn only_i32(values: Vec<Value>) -> Result<u32, Error> {
    match values.as_slice() {
        [Value::I32(bits)] => Ok(*bits),
        _ => Err(Error::invalid("result")),
    }
}

fn only_i64(values: Vec<Value>) -> Result<u64, Error> {
    match values.as_slice() {
        [Value::I64(bits)] => Ok(*bits),
        _ => Err(Error::invalid("result")),
    }
}

fn run_body(result: u8, body: &[u8]) -> Result<Vec<Value>, Error> {
    let module = single(&[1, 0x60, 0, 1, result], "run", body)?;
    invoke(&module, "run", &[])
}

fn only_f32_bits(values: Vec<Value>) -> Result<u32, Error> {
    match values.as_slice() {
        [Value::F32(bits)] => Ok(*bits),
        _ => Err(Error::invalid("result")),
    }
}

fn only_f64_bits(values: Vec<Value>) -> Result<u64, Error> {
    match values.as_slice() {
        [Value::F64(bits)] => Ok(*bits),
        _ => Err(Error::invalid("result")),
    }
}

fn expect_trap(result: Result<Vec<Value>, Error>, trap: Trap) -> Result<(), Error> {
    match result {
        Err(Error::Trap(actual)) if actual == trap => Ok(()),
        Err(err) => Err(err),
        Ok(_) => Err(Error::invalid("expected trap")),
    }
}

fn trunc_f32_i32(opcode: u8, value: f32) -> Result<u32, Error> {
    let mut body = vec![0x00];
    push_f32(&mut body, value);
    body.extend([opcode, 0x0B]);
    only_i32(run_body(0x7F, &body)?)
}

fn trunc_f64_i32(opcode: u8, value: f64) -> Result<u32, Error> {
    let mut body = vec![0x00];
    push_f64(&mut body, value);
    body.extend([opcode, 0x0B]);
    only_i32(run_body(0x7F, &body)?)
}

fn trunc_f32_i64(opcode: u8, value: f32) -> Result<u64, Error> {
    let mut body = vec![0x00];
    push_f32(&mut body, value);
    body.extend([opcode, 0x0B]);
    only_i64(run_body(0x7E, &body)?)
}

fn trunc_f64_i64(opcode: u8, value: f64) -> Result<u64, Error> {
    let mut body = vec![0x00];
    push_f64(&mut body, value);
    body.extend([opcode, 0x0B]);
    only_i64(run_body(0x7E, &body)?)
}

fn trap_trunc_f32(opcode: u8, result: u8, value: f32) -> Result<(), Error> {
    let mut body = vec![0x00];
    push_f32(&mut body, value);
    body.extend([opcode, 0x0B]);
    let expected = if value.is_nan() {
        Trap::InvalidConversionToInteger
    } else {
        Trap::IntegerOverflow
    };
    expect_trap(run_body(result, &body), expected)
}

fn trap_trunc_f64(opcode: u8, result: u8, value: f64) -> Result<(), Error> {
    let mut body = vec![0x00];
    push_f64(&mut body, value);
    body.extend([opcode, 0x0B]);
    let expected = if value.is_nan() {
        Trap::InvalidConversionToInteger
    } else {
        Trap::IntegerOverflow
    };
    expect_trap(run_body(result, &body), expected)
}

fn trunc_sat_f32_i32(sub: u8, value: f32) -> Result<u32, Error> {
    let mut body = vec![0x00];
    push_f32(&mut body, value);
    body.extend([0xFC, sub, 0x0B]);
    only_i32(run_body(0x7F, &body)?)
}

fn trunc_sat_f64_i32(sub: u8, value: f64) -> Result<u32, Error> {
    let mut body = vec![0x00];
    push_f64(&mut body, value);
    body.extend([0xFC, sub, 0x0B]);
    only_i32(run_body(0x7F, &body)?)
}

fn trunc_sat_f32_i64(sub: u8, value: f32) -> Result<u64, Error> {
    let mut body = vec![0x00];
    push_f32(&mut body, value);
    body.extend([0xFC, sub, 0x0B]);
    only_i64(run_body(0x7E, &body)?)
}

fn trunc_sat_f64_i64(sub: u8, value: f64) -> Result<u64, Error> {
    let mut body = vec![0x00];
    push_f64(&mut body, value);
    body.extend([0xFC, sub, 0x0B]);
    only_i64(run_body(0x7E, &body)?)
}

fn bits_i32(value: i32) -> u32 {
    u32::from_ne_bytes(value.to_ne_bytes())
}

fn bits_i64(value: i64) -> u64 {
    u64::from_ne_bytes(value.to_ne_bytes())
}

/// `(import "env" "host" (func (param i32) (result i32)))`
/// `(func (export "run") (result i32) (call 0 (i32.add (i32.const 20) (i32.const 22))))`
const HOST_ADD: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0a, 0x02, 0x60, 0x01, 0x7f, 0x01, 0x7f,
    0x60, 0x00, 0x01, 0x7f, 0x02, 0x0c, 0x01, 0x03, 0x65, 0x6e, 0x76, 0x04, 0x68, 0x6f, 0x73, 0x74,
    0x00, 0x00, 0x03, 0x02, 0x01, 0x01, 0x07, 0x07, 0x01, 0x03, 0x72, 0x75, 0x6e, 0x00, 0x01, 0x0a,
    0x0b, 0x01, 0x09, 0x00, 0x41, 0x14, 0x41, 0x16, 0x6a, 0x10, 0x00, 0x0b,
];

#[test]
fn host_add_computes_42_and_returns_43() -> Result<(), Error> {
    let module = Module::parse(HOST_ADD)?;
    let mut instance = Instance::instantiate(
        &module,
        vec![ImportValue::Func(Box::new(|args| {
            let [Value::I32(bits)] = args else {
                return Err(Trap::HostSignature);
            };
            Ok(vec![Value::I32(bits.wrapping_add(1))])
        }))],
    )?;
    assert_eq!(instance.invoke("run", &[])?, vec![Value::I32(43)]);
    Ok(())
}

#[test]
fn host_sees_call_arguments_in_order() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(
            1,
            &[
                0x02, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f, 0x60, 0x00, 0x01, 0x7f,
            ],
        )?,
        section(
            2,
            &[
                0x01, 0x03, b'e', b'n', b'v', 0x04, b'h', b'o', b's', b't', 0x00, 0x00,
            ],
        )?,
        func_section(&[1])?,
        exports(&[("run", 0, 1)])?,
        code(&[&[0x00, 0x41, 0x14, 0x41, 0x16, 0x10, 0x00, 0x0b]])?,
    ]);
    let module = Module::parse(&bytes)?;
    let mut instance = Instance::instantiate(
        &module,
        vec![ImportValue::Func(Box::new(|args| {
            let [Value::I32(first), Value::I32(_)] = args else {
                return Err(Trap::HostSignature);
            };
            Ok(vec![Value::I32(*first)])
        }))],
    )?;
    assert_eq!(instance.invoke("run", &[])?, vec![Value::I32(20)]);
    Ok(())
}

#[test]
fn call_indirect_runs_defined_functions() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f])?,
        func_section(&[0, 0, 1])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        exports(&[("run", 0, 2)])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 2, 0, 1])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x41, 0x09, 0x0b],
            &[0x00, 0x20, 0x00, 0x11, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("run", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(instance.invoke("run", &[i32(1)])?)?, 9);
    expect_trap(instance.invoke("run", &[i32(2)]), Trap::OutOfBoundsTable)?;
    expect_trap(instance.invoke("run", &[i32(-1)]), Trap::OutOfBoundsTable)?;
    Ok(())
}

#[test]
fn call_indirect_matches_type_shape_not_index() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 1, 0x7f])?,
        func_section(&[1, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 1)])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0])?,
        code(&[
            &[0x00, 0x41, 0x05, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    assert_eq!(only_i32(invoke(&bytes, "run", &[])?)?, 5);
    Ok(())
}

#[test]
fn call_indirect_uninitialized_element_traps() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f])?,
        func_section(&[0, 1])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        exports(&[("run", 0, 1)])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x20, 0x00, 0x11, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("run", &[i32(0)])?)?, 7);
    expect_trap(
        instance.invoke("run", &[i32(1)]),
        Trap::UninitializedElement,
    )?;
    Ok(())
}

#[test]
fn call_indirect_type_mismatch_does_not_call() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f])?,
        func_section(&[1, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 1)])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0])?,
        code(&[
            &[0x00, 0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    expect_trap(invoke(&bytes, "run", &[]), Trap::IndirectCallTypeMismatch)?;
    Ok(())
}

#[test]
fn call_indirect_runs_imported_host() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7f])?,
        section(
            2,
            &[
                0x01, 0x03, b'e', b'n', b'v', 0x04, b'h', b'o', b's', b't', 0x00, 0x00,
            ],
        )?,
        func_section(&[1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 1)])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0])?,
        code(&[&[0x00, 0x41, 0x2a, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b]])?,
    ]);
    let module = Module::parse(&bytes)?;
    let mut instance = Instance::instantiate(
        &module,
        vec![ImportValue::Func(Box::new(|args| {
            let [Value::I32(bits)] = args else {
                return Err(Trap::HostSignature);
            };
            Ok(vec![Value::I32(bits.wrapping_add(1))])
        }))],
    )?;
    assert_eq!(instance.invoke("run", &[])?, vec![Value::I32(43)]);
    Ok(())
}

#[test]
fn element_offset_out_of_bounds_traps() -> Result<(), Error> {
    let over = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x00, 0x41, 0x01, 0x0b, 1, 0])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        instantiate(&over),
        Err(Error::Trap(Trap::OutOfBoundsTable))
    ));
    // i32.const -1 is the bit pattern 2^32-1, not slot 0.
    let negative = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x00, 0x41, 0x7f, 0x0b, 1, 0])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        instantiate(&negative),
        Err(Error::Trap(Trap::OutOfBoundsTable))
    ));
    let exact = module_bytes(&[
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x00, 0x41, 0x01, 0x0b, 0])?,
    ]);
    assert!(instantiate(&exact).is_ok());
    Ok(())
}

#[test]
fn element_offset_reads_imported_global() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(
            2,
            &[0x01, 0x03, b'e', b'n', b'v', 0x01, b'g', 0x03, 0x7f, 0x00],
        )?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 1)])?,
        section(9, &[1, 0x00, 0x23, 0x00, 0x0b, 1, 0])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    let module = Module::parse(&bytes)?;
    let mut instance = Instance::instantiate(&module, vec![ImportValue::Global(Value::I32(0))])?;
    assert_eq!(only_i32(instance.invoke("run", &[])?)?, 7);
    assert!(matches!(
        Instance::instantiate(&module, vec![ImportValue::Global(Value::I32(1))]),
        Err(Error::Trap(Trap::OutOfBoundsTable))
    ));
    Ok(())
}

#[test]
fn table_of_100_000_funcrefs_instantiates() -> Result<(), Error> {
    let mut limits = vec![1, 0x70, 0x00];
    limits.extend(leb(100_000));
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f])?,
        func_section(&[1])?,
        section(4, &limits)?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x20, 0x00, 0x11, 0x00, 0x00, 0x0b]])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    expect_trap(
        instance.invoke("run", &[Value::I32(65_536)]),
        Trap::UninitializedElement,
    )?;
    expect_trap(
        instance.invoke("run", &[Value::I32(99_999)]),
        Trap::UninitializedElement,
    )?;
    expect_trap(
        instance.invoke("run", &[Value::I32(100_000)]),
        Trap::OutOfBoundsTable,
    )?;
    Ok(())
}

#[test]
fn table_size_returns_the_declared_length() -> Result<(), Error> {
    let one = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xFC, 0x10, 0x00, 0x0B]])?,
    ]);
    assert_eq!(only_i32(invoke(&one, "run", &[])?)?, 1);

    let zero = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xFC, 0x10, 0x00, 0x0B]])?,
    ]);
    assert_eq!(only_i32(invoke(&zero, "run", &[])?)?, 0);

    let with_elem = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        exports(&[("run", 0, 0)])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0])?,
        code(&[&[0x00, 0xFC, 0x10, 0x00, 0x0B]])?,
    ]);
    assert_eq!(only_i32(invoke(&with_elem, "run", &[])?)?, 2);

    let mut limits = vec![1, 0x70, 0x00];
    limits.extend(leb(100_000));
    let big = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &limits)?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xFC, 0x10, 0x00, 0x0B]])?,
    ]);
    assert_eq!(only_i32(invoke(&big, "run", &[])?)?, 100_000);

    let wrong_table = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xFC, 0x10, 0x01, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&wrong_table),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));

    let no_table = single(
        &[1, 0x60, 0, 1, 0x7f],
        "run",
        &[0x00, 0xFC, 0x10, 0x00, 0x0B],
    )?;
    assert!(matches!(
        Module::parse(&no_table),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));

    let missing = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x10])?;
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Malformed { .. })
    ));

    let table_init = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0C])?;
    assert!(matches!(
        Module::parse(&table_init),
        Err(Error::Malformed { .. })
    ));
    Ok(())
}

#[test]
fn table_init_copies_passive_element() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let size: &[u8] = &[0x00, 0xFC, 0x10, 0x00, 0x0b];
    let call: &[u8] = &[0x00, 0x20, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let init: &[u8] = &[
        0x00, 0x41, 0x01, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let zero_end: &[u8] = &[
        0x00, 0x41, 0x02, 0x41, 0x01, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let oob_dest: &[u8] = &[
        0x00, 0x41, 0x02, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let oob_src: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x7f, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let zero_past_dest: &[u8] = &[
        0x00, 0x41, 0x03, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let zero_past_src: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x02, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let module = module_bytes(&[
        section(
            1,
            &[3, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 0],
        )?,
        func_section(&[0, 0, 1, 2, 2, 2, 2, 2, 2])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        exports(&[
            ("size", 0, 1),
            ("call", 0, 2),
            ("init", 0, 3),
            ("zero_end", 0, 4),
            ("oob_dest", 0, 5),
            ("oob_src", 0, 6),
            ("zero_past_dest", 0, 7),
            ("zero_past_src", 0, 8),
        ])?,
        section(9, &[1, 0x01, 0x00, 1, 0])?,
        code(&[
            seven,
            size,
            call,
            init,
            zero_end,
            oob_dest,
            oob_src,
            zero_past_dest,
            zero_past_src,
        ])?,
    ]);
    let mut instance = instantiate(&module)?;
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);
    expect_trap(
        instance.invoke("call", &[i32(0)]),
        Trap::UninitializedElement,
    )?;
    expect_trap(
        instance.invoke("call", &[i32(1)]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("call", &[i32(1)])?)?, 7);
    expect_trap(
        instance.invoke("call", &[i32(0)]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("call", &[i32(1)])?)?, 7);
    assert_eq!(instance.invoke("zero_end", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);
    expect_trap(
        instance.invoke("zero_past_dest", &[]),
        Trap::OutOfBoundsTable,
    )?;
    expect_trap(
        instance.invoke("zero_past_src", &[]),
        Trap::OutOfBoundsTable,
    )?;
    expect_trap(instance.invoke("oob_dest", &[]), Trap::OutOfBoundsTable)?;
    expect_trap(
        instance.invoke("call", &[i32(0)]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(instance.invoke("call", &[i32(1)])?)?, 7);
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);
    expect_trap(instance.invoke("oob_src", &[]), Trap::OutOfBoundsTable)?;
    expect_trap(
        instance.invoke("call", &[i32(0)]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(instance.invoke("call", &[i32(1)])?)?, 7);
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);

    let active_call: &[u8] = &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let active_init: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let active_zero: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let active = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 1, 1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1), ("init", 0, 2), ("zero", 0, 3)])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0])?,
        code(&[seven, active_call, active_init, active_zero])?,
    ]);
    let parsed = Module::parse(&active)?;
    let mut first = Instance::instantiate(&parsed, Vec::new())?;
    let mut second = Instance::instantiate(&parsed, Vec::new())?;
    assert_eq!(only_i32(first.invoke("call", &[])?)?, 7);
    assert_eq!(only_i32(second.invoke("call", &[])?)?, 7);
    expect_trap(first.invoke("init", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(first.invoke("call", &[])?)?, 7);
    assert_eq!(second.invoke("zero", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(second.invoke("call", &[])?)?, 7);

    let only_passive = module_bytes(&[section(9, &[1, 0x01, 0x00, 0])?]);
    assert!(instantiate(&only_passive).is_ok());

    let prefix = module_bytes(&[section(4, &[1, 0x70, 0x00, 1])?, section(9, &[1, 0x02])?]);
    assert!(matches!(
        Module::parse(&prefix),
        Err(Error::Malformed { .. })
    ));
    let kind = module_bytes(&[section(9, &[1, 0x01, 0x01])?]);
    assert!(matches!(
        Module::parse(&kind),
        Err(Error::Malformed {
            detail: "element kind",
            ..
        })
    ));
    let bad_func = module_bytes(&[section(9, &[1, 0x01, 0x00, 1, 0])?]);
    assert!(matches!(
        Module::parse(&bad_func),
        Err(Error::Invalid {
            detail: "function index"
        })
    ));
    let past = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        section(9, &[1, 0x01, 0x00, 0])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x01, 0x00, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&past),
        Err(Error::Invalid {
            detail: "element index"
        })
    ));
    let missing_elem = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&missing_elem),
        Err(Error::Invalid {
            detail: "element index"
        })
    ));
    let bad_table = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        section(9, &[1, 0x01, 0x00, 0])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x01, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_table),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));
    let short_stack = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        section(9, &[1, 0x01, 0x00, 0])?,
        code(&[&[0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&short_stack),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let missing_imm = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0C, 0x00])?;
    assert!(matches!(
        Module::parse(&missing_imm),
        Err(Error::Malformed { .. })
    ));
    let elem_drop = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0D])?;
    assert!(matches!(
        Module::parse(&elem_drop),
        Err(Error::Malformed { .. })
    ));
    let table_copy = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0E])?;
    assert!(matches!(
        Module::parse(&table_copy),
        Err(Error::Malformed { .. })
    ));
    let table_grow = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0F])?;
    assert!(matches!(
        Module::parse(&table_grow),
        Err(Error::Malformed { .. })
    ));
    Ok(())
}

#[test]
fn active_element_prefix_02_initializes_table_0() -> Result<(), Error> {
    // No start section. table.init of the dropped segment: n=1 traps, n=0 does not.
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let call: &[u8] = &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let init: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let zero: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 1, 1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1), ("init", 0, 2), ("zero", 0, 3)])?,
        section(9, &[1, 0x02, 0x00, 0x41, 0x00, 0x0b, 0x00, 1, 0])?,
        code(&[seven, call, init, zero])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    expect_trap(instance.invoke("init", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    assert_eq!(instance.invoke("zero", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);

    let rejected = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x02, 0x01, 0x41, 0x00, 0x0b, 0x00, 1, 0])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&rejected),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));

    let no_table = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(9, &[1, 0x02, 0x00, 0x41, 0x00, 0x0b, 0x00, 1, 0])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&no_table),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));

    let kind = module_bytes(&[
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x02, 0x00, 0x41, 0x00, 0x0b, 0x01])?,
    ]);
    assert!(matches!(
        Module::parse(&kind),
        Err(Error::Malformed {
            detail: "element kind",
            ..
        })
    ));
    Ok(())
}

#[test]
fn declarative_element_prefix_03_is_not_copied() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1)])?,
        section(9, &[1, 0x03, 0x00, 1, 0])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    expect_trap(instance.invoke("call", &[]), Trap::UninitializedElement)?;

    let init = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x03, 0x00, 1, 0])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&init),
        Err(Error::Invalid {
            detail: "passive element"
        })
    ));

    let dropped = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(9, &[1, 0x03, 0x00, 1, 0])?,
        code(&[&[0x00, 0xFC, 0x0D, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&dropped),
        Err(Error::Invalid {
            detail: "passive element"
        })
    ));

    let kind = module_bytes(&[section(9, &[1, 0x03, 0x01])?]);
    assert!(matches!(
        Module::parse(&kind),
        Err(Error::Malformed {
            detail: "element kind",
            ..
        })
    ));

    let empty = module_bytes(&[section(9, &[1, 0x03, 0x00, 0])?]);
    assert!(Module::parse(&empty).is_ok());
    assert!(instantiate(&empty).is_ok());

    let past = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x03, 0x00, 0])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x01, 0x00, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&past),
        Err(Error::Invalid {
            detail: "element index"
        })
    ));
    Ok(())
}

#[test]
fn active_element_prefix_04_copies_ref_func() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let call: &[u8] = &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let init: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1), ("init", 0, 2)])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0xD2, 0x00, 0x0b])?,
        code(&[seven, call, init])?,
    ]);
    assert!(Module::parse(&bytes).is_ok());
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    expect_trap(instance.invoke("init", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);

    let null_ref = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0xD0, 0x70, 0x0b])?,
        code(&[seven])?,
    ]);
    assert!(Module::parse(&null_ref).is_ok());
    assert!(instantiate(&null_ref).is_ok());

    let const_expr = module_bytes(&[
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0x41, 0x00, 0x0b])?,
    ]);
    assert!(matches!(
        Module::parse(&const_expr),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));

    let past = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0xD2, 0x01, 0x0b])?,
        code(&[seven])?,
    ]);
    assert!(matches!(
        Module::parse(&past),
        Err(Error::Invalid {
            detail: "function index"
        })
    ));

    let no_table = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0xD2, 0x00, 0x0b])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&no_table),
        Err(Error::Invalid {
            detail: "element table"
        })
    ));

    let missing_end = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0xD2, 0x00, 0x01])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&missing_end),
        Err(Error::Invalid {
            detail: "constant expression"
        })
    ));

    let extended = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(
            9,
            &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0xD2, 0x00, 0xD2, 0x00, 0x0b],
        )?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&extended),
        Err(Error::Unsupported {
            detail: "extended constant expression"
        })
    ));

    let in_body = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xD2, 0x00, 0x0b])?;
    assert!(matches!(
        Module::parse(&in_body),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));

    let prefix = module_bytes(&[section(4, &[1, 0x70, 0x00, 1])?, section(9, &[1, 0x05])?]);
    assert!(matches!(
        Module::parse(&prefix),
        Err(Error::Malformed { .. })
    ));
    Ok(())
}

#[test]
fn passive_element_prefix_05_copies_ref_func() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let call: &[u8] = &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let init_n0: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let init: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 1, 1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1), ("init_n0", 0, 2), ("init", 0, 3)])?,
        section(9, &[1, 0x05, 0x70, 1, 0xD2, 0x00, 0x0b])?,
        code(&[seven, call, init_n0, init])?,
    ]);
    assert!(Module::parse(&bytes).is_ok());
    let mut instance = instantiate(&bytes)?;
    expect_trap(instance.invoke("call", &[]), Trap::UninitializedElement)?;
    assert_eq!(instance.invoke("init_n0", &[])?, Vec::<Value>::new());
    expect_trap(instance.invoke("call", &[]), Trap::UninitializedElement)?;
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);

    let externref = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x05, 0x6F, 1, 0xD2, 0x00, 0x0b])?,
        code(&[seven])?,
    ]);
    assert!(matches!(
        Module::parse(&externref),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));

    let elemkind = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x05, 0x00])?,
        code(&[seven])?,
    ]);
    assert!(matches!(
        Module::parse(&elemkind),
        Err(Error::Unsupported {
            detail: "element type"
        })
    ));

    let null_ref = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x05, 0x70, 1, 0xD0, 0x70, 0x0b])?,
        code(&[seven])?,
    ]);
    assert!(Module::parse(&null_ref).is_ok());
    assert!(instantiate(&null_ref).is_ok());

    let no_table = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(9, &[1, 0x05, 0x70, 1, 0xD2, 0x00, 0x0b])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(Module::parse(&no_table).is_ok());

    let prefix_06 = module_bytes(&[section(4, &[1, 0x70, 0x00, 1])?, section(9, &[1, 0x06])?]);
    assert!(matches!(
        Module::parse(&prefix_06),
        Err(Error::Malformed { .. })
    ));
    let prefix_07 = module_bytes(&[section(4, &[1, 0x70, 0x00, 1])?, section(9, &[1, 0x07])?]);
    assert!(matches!(
        Module::parse(&prefix_07),
        Err(Error::Malformed { .. })
    ));
    Ok(())
}

#[test]
fn active_element_prefix_06_copies_ref_func() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let call: &[u8] = &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let init: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1), ("init", 0, 2)])?,
        section(
            9,
            &[1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x70, 1, 0xD2, 0x00, 0x0b],
        )?,
        code(&[seven, call, init])?,
    ]);
    assert!(Module::parse(&bytes).is_ok());
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    expect_trap(instance.invoke("init", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);

    let table_one = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(
            9,
            &[1, 0x06, 0x01, 0x41, 0x00, 0x0b, 0x70, 1, 0xD2, 0x00, 0x0b],
        )?,
        code(&[seven])?,
    ]);
    assert!(matches!(
        Module::parse(&table_one),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));

    let no_table = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(
            9,
            &[1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x70, 1, 0xD2, 0x00, 0x0b],
        )?,
        code(&[seven])?,
    ]);
    assert!(matches!(
        Module::parse(&no_table),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));

    let externref = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(
            9,
            &[1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x6F, 1, 0xD2, 0x00, 0x0b],
        )?,
        code(&[seven])?,
    ]);
    assert!(matches!(
        Module::parse(&externref),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));

    let null_ref = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(
            9,
            &[1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x70, 1, 0xD0, 0x70, 0x0b],
        )?,
        code(&[seven])?,
    ]);
    assert!(Module::parse(&null_ref).is_ok());
    assert!(instantiate(&null_ref).is_ok());

    let prefix_07 = module_bytes(&[section(4, &[1, 0x70, 0x00, 1])?, section(9, &[1, 0x07])?]);
    assert!(matches!(
        Module::parse(&prefix_07),
        Err(Error::Malformed { .. })
    ));
    Ok(())
}

#[test]
fn declarative_element_prefix_07_is_not_copied() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1)])?,
        section(9, &[1, 0x07, 0x70, 1, 0xD2, 0x00, 0x0b])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    expect_trap(instance.invoke("call", &[]), Trap::UninitializedElement)?;

    let init = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x07, 0x70, 1, 0xD2, 0x00, 0x0b])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&init),
        Err(Error::Invalid {
            detail: "passive element"
        })
    ));

    let dropped = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(9, &[1, 0x07, 0x70, 1, 0xD2, 0x00, 0x0b])?,
        code(&[&[0x00, 0xFC, 0x0D, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&dropped),
        Err(Error::Invalid {
            detail: "passive element"
        })
    ));

    let externref = module_bytes(&[section(9, &[1, 0x07, 0x6F])?]);
    assert!(matches!(
        Module::parse(&externref),
        Err(Error::Malformed { .. })
    ));

    let elemkind = module_bytes(&[section(9, &[1, 0x07, 0x00])?]);
    assert!(matches!(
        Module::parse(&elemkind),
        Err(Error::Unsupported {
            detail: "element type"
        })
    ));

    let null_ref = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(9, &[1, 0x07, 0x70, 1, 0xD0, 0x70, 0x0B])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(Module::parse(&null_ref).is_ok());
    assert!(instantiate(&null_ref).is_ok());

    let past_func = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(9, &[1, 0x07, 0x70, 1, 0xD2, 0x01, 0x0b])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&past_func),
        Err(Error::Invalid {
            detail: "function index"
        })
    ));

    let empty = module_bytes(&[section(9, &[1, 0x07, 0x70, 0])?]);
    assert!(Module::parse(&empty).is_ok());
    assert!(instantiate(&empty).is_ok());

    let past = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x07, 0x70, 0])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x01, 0x00, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&past),
        Err(Error::Invalid {
            detail: "element index"
        })
    ));
    Ok(())
}

#[test]
fn element_item_ref_null_writes_a_null_slot() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let call0: &[u8] = &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let call1: &[u8] = &[0x00, 0x41, 0x01, 0x11, 0x00, 0x00, 0x0b];
    let isnull0: &[u8] = &[0x00, 0x41, 0x00, 0x25, 0x00, 0xD1, 0x0b];
    let isnull1: &[u8] = &[0x00, 0x41, 0x01, 0x25, 0x00, 0xD1, 0x0b];
    let size: &[u8] = &[0x00, 0xFC, 0x10, 0x00, 0x0b];
    let init: &[u8] = &[
        0x00, 0x41, 0x01, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let active = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 0, 0, 0, 0, 1])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        exports(&[
            ("call0", 0, 1),
            ("call1", 0, 2),
            ("isnull0", 0, 3),
            ("isnull1", 0, 4),
            ("size", 0, 5),
            ("init", 0, 6),
        ])?,
        section(
            9,
            &[
                2, 0x05, 0x70, 1, 0xD0, 0x70, 0x0b, 0x04, 0x41, 0x00, 0x0b, 2, 0xD0, 0x70, 0x0b,
                0xD2, 0x00, 0x0b,
            ],
        )?,
        code(&[seven, call0, call1, isnull0, isnull1, size, init])?,
    ]);
    let mut instance = instantiate(&active)?;
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);
    assert_eq!(only_i32(instance.invoke("isnull0", &[])?)?, 1);
    expect_trap(instance.invoke("call0", &[]), Trap::UninitializedElement)?;
    assert_eq!(only_i32(instance.invoke("call1", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("isnull1", &[])?)?, 0);
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);
    assert_eq!(only_i32(instance.invoke("isnull0", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("isnull1", &[])?)?, 1);
    expect_trap(instance.invoke("call1", &[]), Trap::UninitializedElement)?;
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());

    let indexed = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        exports(&[("call0", 0, 1), ("call1", 0, 2), ("isnull0", 0, 3)])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x70, 2, 0xD0, 0x70, 0x0b, 0xD2, 0x00, 0x0b,
            ],
        )?,
        code(&[seven, call0, call1, isnull0])?,
    ]);
    let mut indexed_instance = instantiate(&indexed)?;
    assert_eq!(only_i32(indexed_instance.invoke("isnull0", &[])?)?, 1);
    expect_trap(
        indexed_instance.invoke("call0", &[]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(indexed_instance.invoke("call1", &[])?)?, 7);

    let declarative = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1)])?,
        section(9, &[1, 0x07, 0x70, 2, 0xD2, 0x00, 0x0b, 0xD0, 0x70, 0x0b])?,
        code(&[seven, call0])?,
    ]);
    let mut declarative_instance = instantiate(&declarative)?;
    expect_trap(
        declarative_instance.invoke("call", &[]),
        Trap::UninitializedElement,
    )?;
    let init_declarative = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x07, 0x70, 1, 0xD0, 0x70, 0x0b])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&init_declarative),
        Err(Error::Invalid {
            detail: "passive element"
        })
    ));

    let offset_04 = module_bytes(&[
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x04, 0xD0, 0x70, 0x0b, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&offset_04),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let offset_00 = module_bytes(&[
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x00, 0xD0, 0x70, 0x0b, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&offset_00),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let offset_06 = module_bytes(&[
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x06, 0x00, 0xD0, 0x70, 0x0b, 0x70, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&offset_06),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let wrong_heap = module_bytes(&[
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0xD0, 0x6F, 0x0b])?,
    ]);
    assert!(matches!(
        Module::parse(&wrong_heap),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    Ok(())
}

#[test]
fn element_item_global_get_writes_the_funcref() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let nine: &[u8] = &[0x00, 0x41, 0x09, 0x0b];
    let call0: &[u8] = &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let call1: &[u8] = &[0x00, 0x41, 0x01, 0x11, 0x00, 0x00, 0x0b];
    let call2: &[u8] = &[0x00, 0x41, 0x02, 0x11, 0x00, 0x00, 0x0b];
    let isnull2: &[u8] = &[0x00, 0x41, 0x02, 0x25, 0x00, 0xD1, 0x0b];
    let read: &[u8] = &[0x00, 0x23, 0x02, 0x0b];
    let active = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0, 0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 3])?,
        section(
            6,
            &[
                3, 0x70, 0x00, 0xD2, 0x00, 0x0b, 0x70, 0x00, 0xD0, 0x70, 0x0b, 0x7f, 0x00, 0x41,
                0x04, 0x0b,
            ],
        )?,
        exports(&[
            ("call0", 0, 2),
            ("call1", 0, 3),
            ("call2", 0, 4),
            ("isnull", 0, 5),
            ("read", 0, 6),
        ])?,
        section(
            9,
            &[
                1, 0x04, 0x41, 0x00, 0x0b, 3, 0x23, 0x00, 0x0b, 0xD2, 0x01, 0x0b, 0x23, 0x01, 0x0b,
            ],
        )?,
        code(&[seven, nine, call0, call1, call2, isnull2, read])?,
    ]);
    let mut instance = instantiate(&active)?;
    assert_eq!(only_i32(instance.invoke("call0", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("call1", &[])?)?, 9);
    assert_eq!(only_i32(instance.invoke("isnull", &[])?)?, 1);
    expect_trap(instance.invoke("call2", &[]), Trap::UninitializedElement)?;
    assert_eq!(only_i32(instance.invoke("read", &[])?)?, 4);

    let isnull0: &[u8] = &[0x00, 0x41, 0x00, 0x25, 0x00, 0xD1, 0x0b];
    let init_func: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x41, 0x01, 0x0b,
    ];
    let init_null: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x01, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x41, 0x01, 0x0b,
    ];
    let passive = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        section(
            6,
            &[
                2, 0x70, 0x00, 0xD2, 0x00, 0x0b, 0x70, 0x00, 0xD0, 0x70, 0x0b,
            ],
        )?,
        exports(&[
            ("call0", 0, 1),
            ("isnull", 0, 2),
            ("initf", 0, 3),
            ("initn", 0, 4),
        ])?,
        section(9, &[1, 0x05, 0x70, 2, 0x23, 0x00, 0x0b, 0x23, 0x01, 0x0b])?,
        code(&[seven, call0, isnull0, init_func, init_null])?,
    ]);
    let mut passive_instance = instantiate(&passive)?;
    expect_trap(
        passive_instance.invoke("call0", &[]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(passive_instance.invoke("isnull", &[])?)?, 1);
    assert_eq!(only_i32(passive_instance.invoke("initf", &[])?)?, 1);
    assert_eq!(only_i32(passive_instance.invoke("call0", &[])?)?, 7);
    assert_eq!(only_i32(passive_instance.invoke("initn", &[])?)?, 1);
    expect_trap(
        passive_instance.invoke("call0", &[]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(passive_instance.invoke("initf", &[])?)?, 1);
    assert_eq!(only_i32(passive_instance.invoke("call0", &[])?)?, 7);

    let indexed = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        section(
            6,
            &[
                2, 0x70, 0x00, 0xD2, 0x00, 0x0b, 0x70, 0x00, 0xD0, 0x70, 0x0b,
            ],
        )?,
        exports(&[("call0", 0, 1), ("isnull", 0, 2)])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x70, 2, 0x23, 0x00, 0x0b, 0x23, 0x01, 0x0b,
            ],
        )?,
        code(&[seven, call0, &[0x00, 0x41, 0x01, 0x25, 0x00, 0xD1, 0x0b]])?,
    ]);
    let mut indexed_instance = instantiate(&indexed)?;
    assert_eq!(only_i32(indexed_instance.invoke("call0", &[])?)?, 7);
    assert_eq!(only_i32(indexed_instance.invoke("isnull", &[])?)?, 1);

    let declarative = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(6, &[1, 0x70, 0x00, 0xD2, 0x00, 0x0b])?,
        exports(&[("call", 0, 1)])?,
        section(9, &[1, 0x07, 0x70, 1, 0x23, 0x00, 0x0b])?,
        code(&[seven, call0])?,
    ]);
    let mut declarative_instance = instantiate(&declarative)?;
    expect_trap(
        declarative_instance.invoke("call", &[]),
        Trap::UninitializedElement,
    )?;
    let init_declarative = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(6, &[1, 0x70, 0x00, 0xD0, 0x70, 0x0b])?,
        section(9, &[1, 0x07, 0x70, 1, 0x23, 0x00, 0x0b])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&init_declarative),
        Err(Error::Invalid {
            detail: "passive element"
        })
    ));

    let mutable = module_bytes(&[
        section(6, &[1, 0x70, 0x01, 0xD0, 0x70, 0x0B])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0x23, 0x00, 0x0b])?,
    ]);
    assert!(matches!(
        Module::parse(&mutable),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let numeric = module_bytes(&[
        section(6, &[1, 0x7f, 0x00, 0x41, 0x00, 0x0b])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0x23, 0x00, 0x0b])?,
    ]);
    assert!(matches!(
        Module::parse(&numeric),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let nonnull = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x64, 0x70, 0x00, 0xD2, 0x00, 0x0B])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0x23, 0x00, 0x0b])?,
    ]);
    assert!(matches!(
        Module::parse(&nonnull),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let missing = module_bytes(&[section(9, &[1, 0x05, 0x70, 1, 0x23, 0x00, 0x0b])?]);
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let funcref_offset = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(6, &[1, 0x70, 0x00, 0xD2, 0x00, 0x0b])?,
        section(9, &[1, 0x04, 0x23, 0x00, 0x0b, 1, 0xD2, 0x00, 0x0b])?,
    ]);
    assert!(matches!(
        Module::parse(&funcref_offset),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));

    let imported = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(2, &[0x01, 0x01, b'e', 0x01, b'g', 0x03, 0x70, 0x00])?,
        func_section(&[0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1), ("isnull", 0, 2)])?,
        section(9, &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0x23, 0x00, 0x0b])?,
        code(&[seven, call0, isnull0])?,
    ]);
    let module = Module::parse(&imported)?;
    let mut live =
        Instance::instantiate(&module, vec![ImportValue::Global(Value::FuncRef(Some(0)))])?;
    assert_eq!(only_i32(live.invoke("call", &[])?)?, 7);
    let mut empty =
        Instance::instantiate(&module, vec![ImportValue::Global(Value::FuncRef(None))])?;
    assert_eq!(only_i32(empty.invoke("isnull", &[])?)?, 1);
    expect_trap(empty.invoke("call", &[]), Trap::UninitializedElement)?;
    Ok(())
}

#[test]
fn nonnull_element_segment_copies_a_function() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let nine: &[u8] = &[0x00, 0x41, 0x09, 0x0b];
    let call0: &[u8] = &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let call1: &[u8] = &[0x00, 0x41, 0x01, 0x11, 0x00, 0x00, 0x0b];
    let init_both: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x02, 0xFC, 0x0C, 0x00, 0x00, 0x41, 0x01, 0x0b,
    ];
    let passive = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        section(6, &[1, 0x64, 0x70, 0x00, 0xD2, 0x01, 0x0b])?,
        exports(&[("call0", 0, 2), ("call1", 0, 3), ("init", 0, 4)])?,
        section(
            9,
            &[1, 0x05, 0x64, 0x70, 2, 0xD2, 0x00, 0x0b, 0x23, 0x00, 0x0b],
        )?,
        code(&[seven, nine, call0, call1, init_both])?,
    ]);
    let mut passive_instance = instantiate(&passive)?;
    expect_trap(
        passive_instance.invoke("call0", &[]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(passive_instance.invoke("init", &[])?)?, 1);
    assert_eq!(only_i32(passive_instance.invoke("call0", &[])?)?, 7);
    assert_eq!(only_i32(passive_instance.invoke("call1", &[])?)?, 9);
    assert_eq!(only_i32(passive_instance.invoke("init", &[])?)?, 1);
    assert_eq!(only_i32(passive_instance.invoke("call0", &[])?)?, 7);
    assert_eq!(only_i32(passive_instance.invoke("call1", &[])?)?, 9);

    let active = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(6, &[1, 0x64, 0x70, 0x00, 0xD2, 0x01, 0x0b])?,
        exports(&[("call", 0, 2)])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x64, 0x70, 1, 0x23, 0x00, 0x0b,
            ],
        )?,
        code(&[seven, nine, call0])?,
    ]);
    let mut active_instance = instantiate(&active)?;
    assert_eq!(only_i32(active_instance.invoke("call", &[])?)?, 9);

    let declarative = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(6, &[1, 0x64, 0x70, 0x00, 0xD2, 0x00, 0x0b])?,
        exports(&[("call", 0, 1)])?,
        section(9, &[1, 0x07, 0x64, 0x70, 1, 0x23, 0x00, 0x0b])?,
        code(&[seven, call0])?,
    ]);
    let mut declarative_instance = instantiate(&declarative)?;
    expect_trap(
        declarative_instance.invoke("call", &[]),
        Trap::UninitializedElement,
    )?;
    let init_declarative = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(6, &[1, 0x64, 0x70, 0x00, 0xD2, 0x00, 0x0b])?,
        section(9, &[1, 0x07, 0x64, 0x70, 1, 0xD2, 0x00, 0x0b])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&init_declarative),
        Err(Error::Invalid {
            detail: "passive element"
        })
    ));

    let null_item = module_bytes(&[section(9, &[1, 0x05, 0x64, 0x70, 1, 0xD0, 0x70, 0x0b])?]);
    assert!(matches!(
        Module::parse(&null_item),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let from_nullable = module_bytes(&[
        section(6, &[1, 0x70, 0x00, 0xD0, 0x70, 0x0b])?,
        section(9, &[1, 0x05, 0x64, 0x70, 1, 0x23, 0x00, 0x0b])?,
    ]);
    assert!(matches!(
        Module::parse(&from_nullable),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let into_nullable = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x64, 0x70, 0x00, 0xD2, 0x00, 0x0b])?,
        section(9, &[1, 0x05, 0x70, 1, 0x23, 0x00, 0x0b])?,
    ]);
    assert!(matches!(
        Module::parse(&into_nullable),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let mutable = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x64, 0x70, 0x01, 0xD2, 0x00, 0x0b])?,
        section(9, &[1, 0x05, 0x64, 0x70, 1, 0x23, 0x00, 0x0b])?,
    ]);
    assert!(matches!(
        Module::parse(&mutable),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    // `(ref extern)` is a real element type. Eq stays unsupported.
    let wrong_heap = module_bytes(&[section(9, &[1, 0x05, 0x64, 0x6D])?]);
    assert!(matches!(
        Module::parse(&wrong_heap),
        Err(Error::Unsupported {
            detail: "element type"
        })
    ));
    let externref = module_bytes(&[section(9, &[1, 0x05, 0x6F])?]);
    assert!(matches!(
        Module::parse(&externref),
        Err(Error::Malformed { .. })
    ));

    let imported = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(2, &[0x01, 0x01, b'e', 0x01, b'g', 0x03, 0x64, 0x70, 0x00])?,
        func_section(&[0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1), ("init", 0, 2)])?,
        section(9, &[1, 0x05, 0x64, 0x70, 1, 0x23, 0x00, 0x0b])?,
        code(&[
            seven,
            call0,
            &[
                0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x41, 0x01, 0x0b,
            ],
        ])?,
    ]);
    let module = Module::parse(&imported)?;
    let mut live =
        Instance::instantiate(&module, vec![ImportValue::Global(Value::FuncRef(Some(0)))])?;
    assert_eq!(only_i32(live.invoke("init", &[])?)?, 1);
    assert_eq!(only_i32(live.invoke("call", &[])?)?, 7);
    assert!(matches!(
        Instance::instantiate(&module, vec![ImportValue::Global(Value::FuncRef(None))]),
        Err(Error::Link {
            detail: "global import"
        })
    ));
    Ok(())
}

#[test]
fn elem_drop_empties_the_segment() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let size: &[u8] = &[0x00, 0xFC, 0x10, 0x00, 0x0b];
    let call: &[u8] = &[0x00, 0x20, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let init: &[u8] = &[
        0x00, 0x41, 0x01, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let drop_seg: &[u8] = &[0x00, 0xFC, 0x0D, 0x00, 0x0b];
    let init_n0: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let module = module_bytes(&[
        section(
            1,
            &[3, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 0],
        )?,
        func_section(&[0, 0, 1, 2, 2, 2, 2])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        exports(&[
            ("size", 0, 1),
            ("call", 0, 2),
            ("init", 0, 3),
            ("drop_seg", 0, 4),
            ("init_n1", 0, 5),
            ("init_n0", 0, 6),
        ])?,
        section(9, &[1, 0x01, 0x00, 1, 0])?,
        code(&[seven, size, call, init, drop_seg, init, init_n0])?,
    ]);
    let mut instance = instantiate(&module)?;
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("call", &[i32(1)])?)?, 7);
    assert_eq!(instance.invoke("drop_seg", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("call", &[i32(1)])?)?, 7);
    expect_trap(
        instance.invoke("call", &[i32(0)]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);
    assert_eq!(instance.invoke("drop_seg", &[])?, Vec::<Value>::new());
    expect_trap(instance.invoke("init_n1", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(instance.invoke("call", &[i32(1)])?)?, 7);
    assert_eq!(instance.invoke("init_n0", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("call", &[i32(1)])?)?, 7);
    expect_trap(
        instance.invoke("call", &[i32(0)]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);

    let active_call: &[u8] = &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let active_init: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let active = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 1, 1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("call", 0, 1), ("drop_seg", 0, 2), ("init", 0, 3)])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0])?,
        code(&[seven, active_call, drop_seg, active_init])?,
    ]);
    let mut instance = instantiate(&active)?;
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    assert_eq!(instance.invoke("drop_seg", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    expect_trap(instance.invoke("init", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);

    let past = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        section(9, &[1, 0x01, 0x00, 0])?,
        code(&[&[0x00, 0xFC, 0x0D, 0x01, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&past),
        Err(Error::Invalid {
            detail: "element index"
        })
    ));
    let missing = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0D])?;
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Malformed { .. })
    ));
    let table_copy = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0E])?;
    assert!(matches!(
        Module::parse(&table_copy),
        Err(Error::Malformed { .. })
    ));
    Ok(())
}

#[test]
fn table_copy_moves_slots_including_overlap() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let nine: &[u8] = &[0x00, 0x41, 0x09, 0x0b];
    let call: &[u8] = &[0x00, 0x20, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let size: &[u8] = &[0x00, 0xFC, 0x10, 0x00, 0x0b];
    let copy: &[u8] = &[
        0x00, 0x41, 0x02, 0x41, 0x00, 0x41, 0x02, 0xFC, 0x0E, 0x00, 0x00, 0x0b,
    ];
    let overlap: &[u8] = &[
        0x00, 0x41, 0x01, 0x41, 0x00, 0x41, 0x02, 0xFC, 0x0E, 0x00, 0x00, 0x0b,
    ];
    let forward: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x01, 0x41, 0x02, 0xFC, 0x0E, 0x00, 0x00, 0x0b,
    ];
    let zero_end: &[u8] = &[
        0x00, 0x41, 0x04, 0x41, 0x04, 0x41, 0x00, 0xFC, 0x0E, 0x00, 0x00, 0x0b,
    ];
    let zero_past_dest: &[u8] = &[
        0x00, 0x41, 0x05, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0E, 0x00, 0x00, 0x0b,
    ];
    let zero_past_src: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x05, 0x41, 0x00, 0xFC, 0x0E, 0x00, 0x00, 0x0b,
    ];
    let oob_dest: &[u8] = &[
        0x00, 0x41, 0x04, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0E, 0x00, 0x00, 0x0b,
    ];
    let oob_src: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x7f, 0x41, 0x01, 0xFC, 0x0E, 0x00, 0x00, 0x0b,
    ];
    let module = module_bytes(&[
        section(
            1,
            &[3, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 0],
        )?,
        func_section(&[0, 0, 1, 0, 2, 2, 2, 2, 2, 2, 2, 2])?,
        section(4, &[1, 0x70, 0x00, 4])?,
        exports(&[
            ("call", 0, 2),
            ("size", 0, 3),
            ("copy", 0, 4),
            ("overlap", 0, 5),
            ("forward", 0, 6),
            ("zero_end", 0, 7),
            ("zero_past_dest", 0, 8),
            ("zero_past_src", 0, 9),
            ("oob_dest", 0, 10),
            ("oob_src", 0, 11),
        ])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 2, 0, 1])?,
        code(&[
            seven,
            nine,
            call,
            size,
            copy,
            overlap,
            forward,
            zero_end,
            zero_past_dest,
            zero_past_src,
            oob_dest,
            oob_src,
        ])?,
    ]);

    let mut copied = instantiate(&module)?;
    assert_eq!(only_i32(copied.invoke("call", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(copied.invoke("call", &[i32(1)])?)?, 9);
    expect_trap(copied.invoke("call", &[i32(2)]), Trap::UninitializedElement)?;
    expect_trap(copied.invoke("call", &[i32(3)]), Trap::UninitializedElement)?;
    assert_eq!(only_i32(copied.invoke("size", &[])?)?, 4);
    assert_eq!(copied.invoke("copy", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(copied.invoke("call", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(copied.invoke("call", &[i32(1)])?)?, 9);
    assert_eq!(only_i32(copied.invoke("call", &[i32(2)])?)?, 7);
    assert_eq!(only_i32(copied.invoke("call", &[i32(3)])?)?, 9);
    assert_eq!(only_i32(copied.invoke("size", &[])?)?, 4);

    let mut overlapped = instantiate(&module)?;
    assert_eq!(only_i32(overlapped.invoke("call", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(overlapped.invoke("call", &[i32(1)])?)?, 9);
    assert_eq!(overlapped.invoke("overlap", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(overlapped.invoke("call", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(overlapped.invoke("call", &[i32(1)])?)?, 7);
    // A forward copy would return 7 from index 2.
    let at_two = only_i32(overlapped.invoke("call", &[i32(2)])?)?;
    assert_ne!(at_two, 7);
    assert_eq!(at_two, 9);
    expect_trap(
        overlapped.invoke("call", &[i32(3)]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(overlapped.invoke("size", &[])?)?, 4);

    let mut downward = instantiate(&module)?;
    assert_eq!(downward.invoke("forward", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(downward.invoke("call", &[i32(0)])?)?, 9);
    expect_trap(
        downward.invoke("call", &[i32(1)]),
        Trap::UninitializedElement,
    )?;
    expect_trap(
        downward.invoke("call", &[i32(2)]),
        Trap::UninitializedElement,
    )?;
    assert_eq!(only_i32(downward.invoke("size", &[])?)?, 4);

    let mut bounds = instantiate(&module)?;
    assert_eq!(bounds.invoke("zero_end", &[])?, Vec::<Value>::new());
    assert_eq!(only_i32(bounds.invoke("call", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(bounds.invoke("size", &[])?)?, 4);
    expect_trap(bounds.invoke("zero_past_dest", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(bounds.invoke("call", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(bounds.invoke("size", &[])?)?, 4);
    expect_trap(bounds.invoke("zero_past_src", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(bounds.invoke("call", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(bounds.invoke("size", &[])?)?, 4);
    expect_trap(bounds.invoke("oob_dest", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(bounds.invoke("call", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(bounds.invoke("size", &[])?)?, 4);
    expect_trap(bounds.invoke("oob_src", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(bounds.invoke("call", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(bounds.invoke("size", &[])?)?, 4);

    let bad_dst = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 4])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0E, 0x01, 0x00, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_dst),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));
    let bad_src = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 4])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0E, 0x00, 0x01, 0x0b,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_src),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));
    let no_table = single(
        &[1, 0x60, 0, 0],
        "run",
        &[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0E, 0x00, 0x00, 0x0b,
        ],
    )?;
    assert!(matches!(
        Module::parse(&no_table),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));
    let short_stack = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 4])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0E, 0x00, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&short_stack),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let table_grow = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0F])?;
    assert!(matches!(
        Module::parse(&table_grow),
        Err(Error::Malformed { .. })
    ));
    let missing = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0E])?;
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Malformed { .. })
    ));
    let missing_src = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0E, 0x00])?;
    assert!(matches!(
        Module::parse(&missing_src),
        Err(Error::Malformed { .. })
    ));
    Ok(())
}

#[test]
fn table_get_and_set_move_funcrefs() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 1, 1, 0, 1, 1, 1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[
            ("isnull", 0, 1),
            ("setnull", 0, 2),
            ("setfunc", 0, 3),
            ("call", 0, 4),
            ("getoob", 0, 5),
            ("setoob", 0, 6),
            ("getneg", 0, 7),
        ])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x41, 0x00, 0x25, 0x00, 0xD1, 0x0b],
            &[0x00, 0x41, 0x00, 0xD0, 0x70, 0x26, 0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0xD2, 0x00, 0x26, 0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
            &[0x00, 0x41, 0x01, 0x25, 0x00, 0x1A, 0x0b],
            &[0x00, 0x41, 0x01, 0xD2, 0x00, 0x26, 0x00, 0x0b],
            &[0x00, 0x41, 0x7F, 0x25, 0x00, 0x1A, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("isnull", &[])?)?, 1);
    expect_trap(instance.invoke("call", &[]), Trap::UninitializedElement)?;
    instance.invoke("setfunc", &[])?;
    assert_eq!(only_i32(instance.invoke("isnull", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    instance.invoke("setnull", &[])?;
    assert_eq!(only_i32(instance.invoke("isnull", &[])?)?, 1);
    expect_trap(instance.invoke("call", &[]), Trap::UninitializedElement)?;
    expect_trap(instance.invoke("getoob", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(instance.invoke("isnull", &[])?)?, 1);
    expect_trap(instance.invoke("setoob", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(instance.invoke("isnull", &[])?)?, 1);
    expect_trap(instance.invoke("getneg", &[]), Trap::OutOfBoundsTable)?;
    assert_eq!(only_i32(instance.invoke("isnull", &[])?)?, 1);

    let wrong_table = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x41, 0x00, 0x25, 0x01, 0x1A, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&wrong_table),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));
    let no_table = single(
        &[1, 0x60, 0, 0],
        "run",
        &[0x00, 0x41, 0x00, 0x25, 0x00, 0x1A, 0x0b],
    )?;
    assert!(matches!(
        Module::parse(&no_table),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));
    let past = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xD2, 0x01, 0x1A, 0x0b])?;
    assert!(matches!(
        Module::parse(&past),
        Err(Error::Invalid {
            detail: "function index"
        })
    ));
    let selected = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xD0, 0x70, 0xD0, 0x70, 0x41, 0x01, 0x1B, 0x1A, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&selected),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn table_grow_and_fill_the_funcref_table() -> Result<(), Error> {
    let nulls = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0, 0])?,
        section(4, &[1, 0x70, 0x01, 1, 2])?,
        exports(&[
            ("size", 0, 0),
            ("grownull", 0, 1),
            ("growzero", 0, 2),
            ("call0", 0, 3),
            ("call1", 0, 4),
        ])?,
        code(&[
            &[0x00, 0xFC, 0x10, 0x00, 0x0b],
            &[0x00, 0xD0, 0x70, 0x41, 0x01, 0xFC, 0x0F, 0x00, 0x0b],
            &[0x00, 0xD0, 0x70, 0x41, 0x00, 0xFC, 0x0F, 0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
            &[0x00, 0x41, 0x01, 0x11, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&nulls)?;
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("growzero", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("grownull", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);
    expect_trap(instance.invoke("call1", &[]), Trap::UninitializedElement)?;
    expect_trap(instance.invoke("call0", &[]), Trap::UninitializedElement)?;
    assert_eq!(only_i32(instance.invoke("grownull", &[])?)?, u32::MAX);
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);

    let defined = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0])?,
        section(4, &[1, 0x70, 0x01, 1, 2])?,
        exports(&[("grow", 0, 1), ("size", 0, 2), ("call", 0, 3)])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0xD2, 0x00, 0x41, 0x01, 0xFC, 0x0F, 0x00, 0x0b],
            &[0x00, 0xFC, 0x10, 0x00, 0x0b],
            &[0x00, 0x41, 0x01, 0x11, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&defined)?;
    assert_eq!(only_i32(instance.invoke("grow", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);

    let filled = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 0, 1, 1, 1, 1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[
            ("call", 0, 1),
            ("size", 0, 2),
            ("fillfunc", 0, 3),
            ("fillnull", 0, 4),
            ("filloob", 0, 5),
            ("zerofill", 0, 6),
        ])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
            &[0x00, 0xFC, 0x10, 0x00, 0x0b],
            &[
                0x00, 0x41, 0x00, 0xD2, 0x00, 0x41, 0x01, 0xFC, 0x11, 0x00, 0x0b,
            ],
            &[
                0x00, 0x41, 0x00, 0xD0, 0x70, 0x41, 0x01, 0xFC, 0x11, 0x00, 0x0b,
            ],
            &[
                0x00, 0x41, 0x01, 0xD2, 0x00, 0x41, 0x01, 0xFC, 0x11, 0x00, 0x0b,
            ],
            &[
                0x00, 0x41, 0x01, 0xD0, 0x70, 0x41, 0x00, 0xFC, 0x11, 0x00, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&filled)?;
    expect_trap(instance.invoke("call", &[]), Trap::UninitializedElement)?;
    assert!(instance.invoke("fillfunc", &[]).is_ok());
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    assert!(instance.invoke("fillnull", &[]).is_ok());
    expect_trap(instance.invoke("call", &[]), Trap::UninitializedElement)?;
    expect_trap(instance.invoke("filloob", &[]), Trap::OutOfBoundsTable)?;
    expect_trap(instance.invoke("call", &[]), Trap::UninitializedElement)?;
    assert!(instance.invoke("zerofill", &[]).is_ok());
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 1);

    // No declared maximum. `i32.const -1` is the bit pattern `u32::MAX`.
    // Growing an empty table by that pattern must fail before `try_reserve`.
    let negative = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 0])?,
        exports(&[("growneg", 0, 0), ("growone", 0, 1), ("size", 0, 2)])?,
        code(&[
            &[0x00, 0xD0, 0x70, 0x41, 0x7F, 0xFC, 0x0F, 0x00, 0x0b],
            &[0x00, 0xD0, 0x70, 0x41, 0x01, 0xFC, 0x0F, 0x00, 0x0b],
            &[0x00, 0xFC, 0x10, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&negative)?;
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("growneg", &[])?)?, u32::MAX);
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("growone", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 1);

    let missing = single(
        &[1, 0x60, 0, 1, 0x7f],
        "run",
        &[0x00, 0xD0, 0x70, 0x41, 0x00, 0xFC, 0x0F, 0x00, 0x0b],
    )?;
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));
    let index_one = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x01, 1, 2])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xD0, 0x70, 0x41, 0x00, 0xFC, 0x0F, 0x01, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&index_one),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));
    Ok(())
}

#[test]
fn imported_funcref_table_keeps_host_slots() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(2, &[1, 1, b'e', 1, b't', 0x01, 0x70, 0x01, 2, 4])?,
        func_section(&[0, 0, 0, 0, 0, 0])?,
        exports(&[
            ("call", 0, 1),
            ("miss", 0, 2),
            ("grow1", 0, 3),
            ("grow2", 0, 4),
            ("size", 0, 5),
        ])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
            &[0x00, 0x41, 0x01, 0x11, 0x00, 0x00, 0x0b],
            &[0x00, 0xD2, 0x00, 0x41, 0x01, 0xFC, 0x0F, 0x00, 0x0b],
            &[0x00, 0xD2, 0x00, 0x41, 0x02, 0xFC, 0x0F, 0x00, 0x0b],
            &[0x00, 0xFC, 0x10, 0x00, 0x0b],
        ])?,
    ]);
    let module = Module::parse(&bytes)?;
    let mut instance = Instance::instantiate(
        &module,
        vec![ImportValue::Table {
            slots: vec![Some(0), None],
            maximum: Some(3),
        }],
    )?;
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    expect_trap(instance.invoke("miss", &[]), Trap::UninitializedElement)?;
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 2);
    assert_eq!(only_i32(instance.invoke("grow1", &[])?)?, 2);
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 3);
    let mut fresh = Instance::instantiate(
        &module,
        vec![ImportValue::Table {
            slots: vec![Some(0), None],
            maximum: Some(3),
        }],
    )?;
    assert_eq!(only_i32(fresh.invoke("grow2", &[])?)?, u32::MAX);
    assert_eq!(only_i32(fresh.invoke("size", &[])?)?, 2);

    assert!(matches!(
        Instance::instantiate(
            &module,
            vec![ImportValue::Table {
                slots: vec![Some(0)],
                maximum: Some(3),
            }],
        ),
        Err(Error::Link {
            detail: "table import"
        })
    ));
    assert!(matches!(
        Instance::instantiate(
            &module,
            vec![ImportValue::Table {
                slots: vec![Some(9), None],
                maximum: Some(3),
            }],
        ),
        Err(Error::Link {
            detail: "table import"
        })
    ));
    assert!(matches!(
        Instance::instantiate(&module, vec![ImportValue::Global(Value::I32(0))]),
        Err(Error::Link {
            detail: "import kind"
        })
    ));
    assert!(matches!(
        Instance::instantiate(
            &module,
            vec![ImportValue::Table {
                slots: vec![Some(0), None],
                maximum: None,
            }],
        ),
        Err(Error::Link {
            detail: "table import"
        })
    ));
    assert!(matches!(
        Instance::instantiate(
            &module,
            vec![ImportValue::Table {
                slots: vec![Some(0), None],
                maximum: Some(5),
            }],
        ),
        Err(Error::Link {
            detail: "table import"
        })
    ));
    assert!(matches!(
        Instance::instantiate(
            &module,
            vec![ImportValue::Table {
                slots: vec![Some(0), None],
                maximum: Some(1),
            }],
        ),
        Err(Error::Link {
            detail: "table import"
        })
    ));

    let one = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(2, &[1, 1, b'e', 1, b't', 0x01, 0x70, 0x01, 1, 1])?,
        func_section(&[0])?,
        code(&[&[0x00, 0x41, 0x07, 0x0b]])?,
    ]);
    let one = Module::parse(&one)?;
    assert!(matches!(
        Instance::instantiate(
            &one,
            vec![ImportValue::Table {
                slots: vec![Some(9)],
                maximum: Some(1),
            }],
        ),
        Err(Error::Link {
            detail: "table import"
        })
    ));

    let copied = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(2, &[1, 1, b'e', 1, b't', 0x01, 0x70, 0x01, 1, 4])?,
        func_section(&[0, 0, 0, 0, 0])?,
        exports(&[("call0", 0, 2), ("call1", 0, 3), ("size", 0, 4)])?,
        section(9, &[1, 0x00, 0x41, 0x01, 0x0b, 1, 1])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x41, 0x09, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
            &[0x00, 0x41, 0x01, 0x11, 0x00, 0x00, 0x0b],
            &[0x00, 0xFC, 0x10, 0x00, 0x0b],
        ])?,
    ]);
    let mut copied = Instance::instantiate(
        &Module::parse(&copied)?,
        vec![ImportValue::Table {
            slots: vec![Some(0), None],
            maximum: Some(4),
        }],
    )?;
    assert_eq!(only_i32(copied.invoke("size", &[])?)?, 2);
    assert_eq!(only_i32(copied.invoke("call0", &[])?)?, 7);
    assert_eq!(only_i32(copied.invoke("call1", &[])?)?, 9);

    let oob = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        section(2, &[1, 1, b'e', 1, b't', 0x01, 0x70, 0x01, 1, 4])?,
        func_section(&[0])?,
        section(9, &[1, 0x00, 0x41, 0x02, 0x0b, 1, 0])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Instance::instantiate(
            &Module::parse(&oob)?,
            vec![ImportValue::Table {
                slots: vec![Some(0), None],
                maximum: Some(4),
            }],
        ),
        Err(Error::Trap(Trap::OutOfBoundsTable))
    ));

    let uncapped = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(2, &[1, 1, b'e', 1, b't', 0x01, 0x70, 0x00, 0])?,
        func_section(&[0, 0, 0])?,
        exports(&[("grow1", 0, 0), ("grow2", 0, 1), ("size", 0, 2)])?,
        code(&[
            &[0x00, 0xD0, 0x70, 0x41, 0x01, 0xFC, 0x0F, 0x00, 0x0b],
            &[0x00, 0xD0, 0x70, 0x41, 0x02, 0xFC, 0x0F, 0x00, 0x0b],
            &[0x00, 0xFC, 0x10, 0x00, 0x0b],
        ])?,
    ]);
    let uncapped = Module::parse(&uncapped)?;
    let mut capped = Instance::instantiate(
        &uncapped,
        vec![ImportValue::Table {
            slots: Vec::new(),
            maximum: Some(1),
        }],
    )?;
    assert_eq!(only_i32(capped.invoke("grow2", &[])?)?, u32::MAX);
    assert_eq!(only_i32(capped.invoke("size", &[])?)?, 0);
    assert_eq!(only_i32(capped.invoke("grow1", &[])?)?, 0);
    assert_eq!(only_i32(capped.invoke("size", &[])?)?, 1);
    assert_eq!(only_i32(capped.invoke("grow1", &[])?)?, u32::MAX);

    let externref = module_bytes(&[section(2, &[1, 1, b'e', 1, b't', 0x01, 0x6f, 0x00, 1])?]);
    assert!(Module::parse(&externref).is_ok());
    // `(ref func)` is a real table type. Eq stays unsupported.
    let eqref = module_bytes(&[section(
        2,
        &[1, 1, b'e', 1, b't', 0x01, 0x64, 0x6D, 0x00, 1],
    )?]);
    assert!(matches!(
        Module::parse(&eqref),
        Err(Error::Unsupported {
            detail: "table type"
        })
    ));
    let second = module_bytes(&[
        section(2, &[1, 1, b'e', 1, b't', 0x01, 0x70, 0x00, 1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
    ]);
    assert!(Module::parse(&second).is_ok());
    let two_imports = module_bytes(&[section(
        2,
        &[
            2, 1, b'e', 1, b't', 0x01, 0x70, 0x00, 1, 1, b'e', 1, b'u', 0x01, 0x70, 0x00, 1,
        ],
    )?]);
    assert!(Module::parse(&two_imports).is_ok());
    Ok(())
}

#[test]
fn direct_call_still_runs_and_other_table_ops_stay_unsupported() -> Result<(), Error> {
    let direct = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x70, 0x00, 0])?,
        exports(&[("run", 0, 1)])?,
        code(&[&[0x00, 0x41, 0x07, 0x0b], &[0x00, 0x10, 0x00, 0x0b]])?,
    ]);
    assert_eq!(only_i32(invoke(&direct, "run", &[])?)?, 7);

    let ret_call_ref = single(&[1, 0x60, 0, 0], "run", &[0x00, 0x15, 0x00, 0x0b])?;
    assert!(matches!(
        Module::parse(&ret_call_ref),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let ref_null = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xd0, 0x0b])?;
    assert!(matches!(
        Module::parse(&ref_null),
        Err(Error::Unsupported {
            detail: "reference type"
        })
    ));
    let externref = module_bytes(&[section(4, &[1, 0x6f, 0x00, 1])?]);
    assert!(Module::parse(&externref).is_ok());
    let second = module_bytes(&[section(4, &[2, 0x70, 0x00, 1, 0x70, 0x00, 1])?]);
    assert!(Module::parse(&second).is_ok());
    let passive = module_bytes(&[section(4, &[1, 0x70, 0x00, 1])?, section(9, &[1, 0x01])?]);
    assert!(matches!(
        Module::parse(&passive),
        Err(Error::Malformed { .. })
    ));
    let active_expr = module_bytes(&[section(4, &[1, 0x70, 0x00, 1])?, section(9, &[1, 0x04])?]);
    assert!(matches!(
        Module::parse(&active_expr),
        Err(Error::Malformed { .. })
    ));
    let legacy = module_bytes(&[
        section(4, &[1, 0x70, 0x00, 1])?,
        section(9, &[1, 0x41, 0x00, 0x0b, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&legacy),
        Err(Error::Malformed { .. })
    ));
    let missing = single(
        &[1, 0x60, 0, 1, 0x7f],
        "run",
        &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
    )?;
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));
    let wrong_table = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x41, 0x00, 0x11, 0x00, 0x01, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&wrong_table),
        Err(Error::Invalid {
            detail: "table index"
        })
    ));
    let href = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 1, 0x70, 1, 0x7f])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x41, 0x00, 0x11, 0x01, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&href),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let limits = module_bytes(&[section(4, &[1, 0x70, 0x04, 1])?]);
    assert!(matches!(
        Module::parse(&limits),
        Err(Error::Unsupported {
            detail: "table limits"
        })
    ));
    let backwards = module_bytes(&[section(4, &[1, 0x70, 0x01, 2, 1])?]);
    assert!(matches!(
        Module::parse(&backwards),
        Err(Error::Invalid {
            detail: "table maximum"
        })
    ));
    let bare_elem = module_bytes(&[section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 0])?]);
    assert!(matches!(
        Module::parse(&bare_elem),
        Err(Error::Invalid {
            detail: "element table"
        })
    ));
    Ok(())
}

#[test]
fn return_call_replaces_the_frame() -> Result<(), Error> {
    let direct = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0])?,
        exports(&[("run", 0, 1)])?,
        code(&[&[0x00, 0x41, 0x07, 0x0b], &[0x00, 0x12, 0x00, 0x0b]])?,
    ]);
    assert_eq!(only_i32(invoke(&direct, "run", &[])?)?, 7);

    let forwarded = module_bytes(&[
        section(1, &[1, 0x60, 1, 0x7f, 1, 0x7f])?,
        func_section(&[0, 0])?,
        exports(&[("run", 0, 1)])?,
        code(&[
            &[0x00, 0x20, 0x00, 0x41, 0x01, 0x6a, 0x0b],
            &[0x00, 0x20, 0x00, 0x12, 0x00, 0x0b],
        ])?,
    ]);
    assert_eq!(only_i32(invoke(&forwarded, "run", &[i32(6)])?)?, 7);

    let skipped = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0])?,
        exports(&[("run", 0, 2)])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x12, 0x00, 0x41, 0x01, 0x0b],
            &[0x00, 0x10, 0x01, 0x0b],
        ])?,
    ]);
    assert_eq!(only_i32(invoke(&skipped, "run", &[])?)?, 7);

    let mismatch = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x12, 0x01, 0x0b], &[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&mismatch),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));

    let indirect = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f])?,
        func_section(&[0, 1, 1])?,
        section(4, &[1, 0x70, 0x00, 3])?,
        exports(&[("run", 0, 2)])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 2, 0, 1])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x00, 0x0b],
            &[0x00, 0x20, 0x00, 0x13, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&indirect)?;
    assert_eq!(only_i32(instance.invoke("run", &[i32(0)])?)?, 7);
    expect_trap(
        instance.invoke("run", &[i32(1)]),
        Trap::IndirectCallTypeMismatch,
    )?;
    expect_trap(
        instance.invoke("run", &[i32(2)]),
        Trap::UninitializedElement,
    )?;

    let missing = single(&[1, 0x60, 0, 1, 0x7f], "run", &[0x00, 0x12, 0x01, 0x0b])?;
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "function index"
        })
    ));

    let nested_host = module_bytes(&[
        section(1, &[2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7f])?,
        section(
            2,
            &[
                0x01, 0x03, b'e', b'n', b'v', 0x04, b'h', b'o', b's', b't', 0x00, 0x00,
            ],
        )?,
        func_section(&[1, 1])?,
        exports(&[("run", 0, 2)])?,
        code(&[
            &[0x00, 0x41, 0x06, 0x12, 0x00, 0x41, 0x01, 0x0b],
            &[0x00, 0x10, 0x01, 0x41, 0x01, 0x6a, 0x0b],
        ])?,
    ]);
    let module = Module::parse(&nested_host)?;
    let mut instance = Instance::instantiate(
        &module,
        vec![ImportValue::Func(Box::new(|args| {
            let [Value::I32(bits)] = args else {
                return Err(Trap::HostSignature);
            };
            Ok(vec![Value::I32(bits.wrapping_add(1))])
        }))],
    )?;
    assert_eq!(only_i32(instance.invoke("run", &[])?)?, 8);

    let entry_host = module_bytes(&[
        section(1, &[2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7f])?,
        section(
            2,
            &[
                0x01, 0x03, b'e', b'n', b'v', 0x04, b'h', b'o', b's', b't', 0x00, 0x00,
            ],
        )?,
        func_section(&[1])?,
        exports(&[("run", 0, 1)])?,
        code(&[&[0x00, 0x41, 0x06, 0x12, 0x00, 0x0b]])?,
    ]);
    let module = Module::parse(&entry_host)?;
    let mut instance = Instance::instantiate(
        &module,
        vec![ImportValue::Func(Box::new(|args| {
            let [Value::I32(bits)] = args else {
                return Err(Trap::HostSignature);
            };
            Ok(vec![Value::I32(bits.wrapping_add(1))])
        }))],
    )?;
    assert_eq!(only_i32(instance.invoke("run", &[])?)?, 7);

    let call_ref = single(&[1, 0x60, 0, 0], "run", &[0x00, 0x14, 0x00, 0x0b])?;
    assert!(matches!(
        Module::parse(&call_ref),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn call_ref_invokes_the_funcref() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 0, 0, 0])?,
        exports(&[
            ("call", 0, 1),
            ("null", 0, 2),
            ("mismatch", 0, 3),
            ("tail", 0, 4),
        ])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0xD2, 0x00, 0x14, 0x00, 0x0b],
            &[0x00, 0xD0, 0x70, 0x14, 0x00, 0x0b],
            &[0x00, 0xD2, 0x00, 0x14, 0x01, 0x41, 0x01, 0x0b],
            &[0x00, 0xD2, 0x00, 0x15, 0x00, 0x41, 0x01, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    expect_trap(instance.invoke("null", &[]), Trap::UninitializedElement)?;
    expect_trap(
        instance.invoke("mismatch", &[]),
        Trap::IndirectCallTypeMismatch,
    )?;
    assert_eq!(only_i32(instance.invoke("tail", &[])?)?, 7);

    let missing = single(&[1, 0x60, 0, 1, 0x7f], "run", &[0x00, 0x14, 0x01, 0x0b])?;
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "type index"
        })
    ));
    let not_ref = single(
        &[1, 0x60, 0, 1, 0x7f],
        "run",
        &[0x00, 0x41, 0x00, 0x14, 0x00, 0x0b],
    )?;
    assert!(matches!(
        Module::parse(&not_ref),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn ref_as_non_null_traps_on_null() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0])?,
        exports(&[("isnull", 0, 1), ("call", 0, 2), ("null", 0, 3)])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0xD2, 0x00, 0xD4, 0xD1, 0x0b],
            &[0x00, 0xD2, 0x00, 0xD4, 0x14, 0x00, 0x0b],
            &[0x00, 0xD0, 0x70, 0xD4, 0x1A, 0x41, 0x01, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("isnull", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    expect_trap(instance.invoke("null", &[]), Trap::NullReference)?;

    let not_ref = single(
        &[1, 0x60, 0, 1, 0x7f],
        "run",
        &[0x00, 0x41, 0x00, 0xD4, 0x0b],
    )?;
    assert!(matches!(
        Module::parse(&not_ref),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let empty = single(&[1, 0x60, 0, 1, 0x7f], "run", &[0x00, 0xD4])?;
    assert!(matches!(
        Module::parse(&empty),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn br_on_null_branches_only_when_null() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0, 0, 0])?,
        exports(&[
            ("null", 0, 1),
            ("live", 0, 2),
            ("typed", 0, 3),
            ("func", 0, 4),
            ("restart", 0, 5),
        ])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[
                0x00, 0x02, 0x7f, 0x41, 0x07, 0xD0, 0x70, 0xD5, 0x00, 0x1A, 0x1A, 0x41, 0x01, 0x0b,
                0x0b,
            ],
            &[
                0x00, 0x02, 0x7f, 0x41, 0x09, 0xD2, 0x00, 0xD5, 0x00, 0x14, 0x00, 0x6A, 0x0b, 0x0b,
            ],
            &[
                0x00, 0x02, 0x7f, 0x41, 0x03, 0xD2, 0x00, 0xD4, 0xD5, 0x00, 0x1A, 0x1A, 0x41, 0x04,
                0x0b, 0x0b,
            ],
            &[
                0x00, 0x41, 0x07, 0xD0, 0x70, 0xD5, 0x00, 0x1A, 0x1A, 0x41, 0x01, 0x0b,
            ],
            &[
                0x01, 0x01, 0x7f, 0x03, 0x7f, 0x20, 0x00, 0x41, 0x01, 0x6a, 0x22, 0x00, 0x41, 0x02,
                0x4a, 0x04, 0x40, 0x41, 0x09, 0x0f, 0x0b, 0x20, 0x00, 0x41, 0x01, 0x46, 0x04, 0x40,
                0xD0, 0x70, 0xD5, 0x01, 0x00, 0x05, 0xD2, 0x00, 0xD5, 0x01, 0x1A, 0x41, 0x06, 0x0f,
                0x0b, 0x41, 0x00, 0x0b, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("null", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("live", &[])?)?, 16);
    assert_eq!(only_i32(instance.invoke("typed", &[])?)?, 4);
    assert_eq!(only_i32(instance.invoke("func", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("restart", &[])?)?, 6);

    let not_ref = single(
        &[1, 0x60, 0, 1, 0x7f],
        "run",
        &[0x00, 0x41, 0x00, 0xD5, 0x00, 0x0b],
    )?;
    assert!(matches!(
        Module::parse(&not_ref),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let empty = single(&[1, 0x60, 0, 1, 0x7f], "run", &[0x00, 0xD5, 0x00])?;
    assert!(matches!(
        Module::parse(&empty),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let unknown = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xD0, 0x70, 0xD5, 0x01])?;
    assert!(matches!(
        Module::parse(&unknown),
        Err(Error::Invalid {
            detail: "unknown label"
        })
    ));
    let missing = single(
        &[1, 0x60, 0, 1, 0x7f],
        "run",
        &[0x00, 0x02, 0x7f, 0xD0, 0x70, 0xD5, 0x00],
    )?;
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let ref_eq = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xD3])?;
    assert!(matches!(
        Module::parse(&ref_eq),
        Err(Error::Unsupported {
            detail: "instruction"
        })
    ));
    Ok(())
}

#[test]
fn br_on_non_null_passes_the_funcref_to_the_label() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(
            1,
            &[
                4, 0x60, 0, 1, 0x7f, 0x60, 0, 1, 0x64, 0x70, 0x60, 0, 2, 0x7f, 0x64, 0x70, 0x60, 1,
                0x64, 0x70, 1, 0x7f,
            ],
        )?,
        func_section(&[0, 0, 0, 0, 0, 0])?,
        exports(&[
            ("live", 0, 1),
            ("null", 0, 2),
            ("both", 0, 3),
            ("kept", 0, 4),
            ("restart", 0, 5),
        ])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[
                0x00, 0x02, 0x01, 0xD2, 0x00, 0xD6, 0x00, 0x41, 0x03, 0x0f, 0x0b, 0x14, 0x00, 0x0b,
            ],
            &[
                0x00, 0x02, 0x01, 0xD0, 0x70, 0xD6, 0x00, 0x41, 0x03, 0x0f, 0x0b, 0x14, 0x00, 0x0b,
            ],
            &[
                0x00, 0x02, 0x02, 0x41, 0x04, 0xD2, 0x00, 0xD6, 0x00, 0x1A, 0x41, 0x01, 0xD2, 0x00,
                0xD4, 0x0b, 0x14, 0x00, 0x6A, 0x0b,
            ],
            &[
                0x00, 0x02, 0x02, 0x41, 0x04, 0xD0, 0x70, 0xD6, 0x00, 0x1A, 0x41, 0x02, 0x0f, 0x0b,
                0x14, 0x00, 0x6A, 0x0b,
            ],
            &[
                0x01, 0x01, 0x7f, 0xD2, 0x00, 0xD4, 0x03, 0x03, 0x20, 0x00, 0x41, 0x01, 0x6a, 0x22,
                0x00, 0x41, 0x01, 0x4a, 0x04, 0x40, 0x41, 0x06, 0x0f, 0x0b, 0xD6, 0x00, 0x41, 0x09,
                0x0f, 0x0b, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("live", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("null", &[])?)?, 3);
    assert_eq!(only_i32(instance.invoke("both", &[])?)?, 11);
    assert_eq!(only_i32(instance.invoke("kept", &[])?)?, 2);
    assert_eq!(only_i32(instance.invoke("restart", &[])?)?, 6);

    let not_ref = single(
        &[2, 0x60, 0, 0, 0x60, 0, 1, 0x64, 0x70],
        "run",
        &[0x00, 0x02, 0x01, 0x41, 0x00, 0xD6, 0x00],
    )?;
    assert!(matches!(
        Module::parse(&not_ref),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let bare = single(
        &[1, 0x60, 0, 0],
        "run",
        &[0x00, 0x02, 0x7f, 0xD0, 0x70, 0xD6, 0x00],
    )?;
    assert!(matches!(
        Module::parse(&bare),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let nullable = single(
        &[2, 0x60, 0, 0, 0x60, 0, 1, 0x70],
        "run",
        &[0x00, 0x02, 0x01, 0xD0, 0x70, 0xD6, 0x00],
    )?;
    assert!(matches!(
        Module::parse(&nullable),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let unknown = single(
        &[2, 0x60, 0, 0, 0x60, 0, 1, 0x64, 0x70],
        "run",
        &[0x00, 0x02, 0x01, 0xD0, 0x70, 0xD6, 0x02],
    )?;
    assert!(matches!(
        Module::parse(&unknown),
        Err(Error::Invalid {
            detail: "unknown label"
        })
    ));
    let anyref = single(
        &[2, 0x60, 0, 0, 0x60, 0, 1, 0x6E],
        "run",
        &[0x00, 0x02, 0x01, 0x0b],
    )?;
    assert!(matches!(
        Module::parse(&anyref),
        Err(Error::Unsupported {
            detail: "non-integer value"
        })
    ));
    let signature = module_bytes(&[
        section(1, &[1, 0x60, 1, 0x64, 0x70, 1, 0x7f])?,
        func_section(&[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x41, 0x01, 0x0b]])?,
    ]);
    assert!(Module::parse(&signature).is_ok());
    Ok(())
}

#[test]
fn typed_select_chooses_a_funcref() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0, 0, 0])?,
        exports(&[
            ("pick", 0, 1),
            ("skip", 0, 2),
            ("tight", 0, 3),
            ("num", 0, 4),
            ("wide", 0, 5),
        ])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[
                0x00, 0xD2, 0x00, 0xD0, 0x70, 0x41, 0x01, 0x1C, 0x01, 0x70, 0x14, 0x00, 0x0b,
            ],
            &[
                0x00, 0xD2, 0x00, 0xD0, 0x70, 0x41, 0x00, 0x1C, 0x01, 0x70, 0xD1, 0x0b,
            ],
            &[
                0x00, 0xD2, 0x00, 0xD4, 0xD2, 0x00, 0xD4, 0x41, 0x00, 0x1C, 0x01, 0x64, 0x70, 0x14,
                0x00, 0x0b,
            ],
            &[
                0x00, 0x41, 0x03, 0x41, 0x04, 0x41, 0x01, 0x1C, 0x01, 0x7f, 0x0b,
            ],
            &[
                0x00, 0xD2, 0x00, 0xD4, 0xD2, 0x00, 0xD4, 0x41, 0x01, 0x1C, 0x01, 0x70, 0x14, 0x00,
                0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("pick", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("skip", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("tight", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("num", &[])?)?, 3);
    assert_eq!(only_i32(instance.invoke("wide", &[])?)?, 7);

    let loose = single(
        &[1, 0x60, 0, 0],
        "run",
        &[
            0x00, 0xD2, 0x00, 0xD4, 0xD2, 0x00, 0x41, 0x01, 0x1C, 0x01, 0x64, 0x70,
        ],
    )?;
    assert!(matches!(
        Module::parse(&loose),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let anyref = single(&[1, 0x60, 0, 0], "run", &[0x00, 0x1C, 0x01, 0x6E])?;
    assert!(matches!(
        Module::parse(&anyref),
        Err(Error::Unsupported {
            detail: "non-integer value"
        })
    ));
    let many = single(&[1, 0x60, 0, 0], "run", &[0x00, 0x1C, 0x02, 0x7f, 0x7f])?;
    assert!(matches!(
        Module::parse(&many),
        Err(Error::Invalid {
            detail: "select type"
        })
    ));
    Ok(())
}

#[test]
fn typed_select_chooses_an_exnref() -> Result<(), Error> {
    // Tag 0 takes an i32. Each `try_table` catches it with `catch_all_ref`
    // and pushes a non-null exnref. `pick` selects that exnref over
    // `ref.null exn` and `skip` selects the null. `tight` selects the
    // second of two caught exnrefs under a non-null annotation. `wide`
    // selects the first under a nullable annotation.
    let bytes = module_bytes(&[
        section(
            1,
            &[
                3, 0x60, 1, 0x7f, 0, 0x60, 0, 1, 0x64, 0x69, 0x60, 0, 1, 0x69,
            ],
        )?,
        func_section(&[2, 2, 1, 2])?,
        section(13, &[1, 0x00, 0])?,
        exports(&[
            ("pick", 0, 0),
            ("skip", 0, 1),
            ("tight", 0, 2),
            ("wide", 0, 3),
        ])?,
        code(&[
            &[
                0x00, 0x1F, 0x01, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0xD0, 0x69, 0x41,
                0x01, 0x1C, 0x01, 0x69, 0x0B,
            ],
            &[
                0x00, 0x1F, 0x01, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0xD0, 0x69, 0x41,
                0x00, 0x1C, 0x01, 0x69, 0x0B,
            ],
            &[
                0x00, 0x1F, 0x01, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x1F, 0x01, 0x01,
                0x03, 0x00, 0x41, 0x09, 0x08, 0x00, 0x0B, 0x41, 0x00, 0x1C, 0x01, 0x64, 0x69, 0x0B,
            ],
            &[
                0x00, 0x1F, 0x01, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x1F, 0x01, 0x01,
                0x03, 0x00, 0x41, 0x09, 0x08, 0x00, 0x0B, 0x41, 0x01, 0x1C, 0x01, 0x69, 0x0B,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.invoke("pick", &[])?, vec![Value::ExnRef(Some(0))]);
    let (tag, values) = instance.exception(0)?;
    assert_eq!(tag, 0);
    assert_eq!(values, &[Value::I32(7)]);

    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.invoke("skip", &[])?, vec![Value::ExnRef(None)]);

    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.invoke("tight", &[])?, vec![Value::ExnRef(Some(1))]);
    let (tag, values) = instance.exception(1)?;
    assert_eq!(tag, 0);
    assert_eq!(values, &[Value::I32(9)]);

    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.invoke("wide", &[])?, vec![Value::ExnRef(Some(0))]);
    let (tag, values) = instance.exception(0)?;
    assert_eq!(tag, 0);
    assert_eq!(values, &[Value::I32(7)]);

    let loose = single(
        &[1, 0x60, 0, 0],
        "run",
        &[
            0x00, 0xD0, 0x69, 0xD0, 0x69, 0x41, 0x01, 0x1C, 0x01, 0x64, 0x69,
        ],
    )?;
    assert!(matches!(
        Module::parse(&loose),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let untyped = single(
        &[1, 0x60, 0, 0],
        "run",
        &[0x00, 0xD0, 0x69, 0xD0, 0x69, 0x41, 0x01, 0x1B],
    )?;
    assert!(matches!(
        Module::parse(&untyped),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let func_mix = single(
        &[1, 0x60, 0, 0],
        "run",
        &[0x00, 0xD0, 0x70, 0xD0, 0x69, 0x41, 0x01, 0x1C, 0x01, 0x69],
    )?;
    assert!(matches!(
        Module::parse(&func_mix),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let num_mix = single(
        &[1, 0x60, 0, 0],
        "run",
        &[0x00, 0x41, 0x03, 0xD0, 0x69, 0x41, 0x01, 0x1C, 0x01, 0x69],
    )?;
    assert!(matches!(
        Module::parse(&num_mix),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn funcref_local_starts_null_and_keeps_an_i32() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0])?,
        exports(&[("fresh", 0, 1), ("keep", 0, 2), ("tee", 0, 3)])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x01, 0x01, 0x70, 0x20, 0x00, 0xD1, 0x0b],
            &[
                0x02, 0x01, 0x7f, 0x01, 0x70, 0x41, 0x05, 0x21, 0x00, 0xD2, 0x00, 0x21, 0x01, 0x20,
                0x01, 0x14, 0x00, 0x20, 0x00, 0x6A, 0x0b,
            ],
            &[
                0x01, 0x01, 0x70, 0xD2, 0x00, 0xD4, 0x22, 0x00, 0x14, 0x00, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("fresh", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("keep", &[])?)?, 12);
    assert_eq!(only_i32(instance.invoke("tee", &[])?)?, 7);

    let number = single(
        &[1, 0x60, 0, 0],
        "run",
        &[0x01, 0x01, 0x70, 0x41, 0x00, 0x21, 0x00],
    )?;
    assert!(matches!(
        Module::parse(&number),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let nonnull = single(&[1, 0x60, 0, 0], "run", &[0x01, 0x01, 0x64, 0x70, 0x0b])?;
    assert!(matches!(
        Module::parse(&nonnull),
        Err(Error::Unsupported {
            detail: "non-integer value"
        })
    ));
    Ok(())
}

#[test]
fn funcref_global_is_null_or_a_function() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0])?,
        section(
            6,
            &[
                4, 0x70, 0x00, 0xD0, 0x70, 0x0B, 0x70, 0x00, 0xD2, 0x00, 0x0B, 0x7f, 0x01, 0x41,
                0x05, 0x0B, 0x70, 0x01, 0xD0, 0x70, 0x0B,
            ],
        )?,
        exports(&[
            ("nullish", 0, 1),
            ("called", 0, 2),
            ("kept", 0, 3),
            ("n", 3, 0),
            ("f", 3, 1),
            ("num", 3, 2),
            ("slot", 3, 3),
        ])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x23, 0x00, 0xD1, 0x0b],
            &[0x00, 0x23, 0x01, 0x14, 0x00, 0x0b],
            &[
                0x00, 0xD2, 0x00, 0xD4, 0x24, 0x03, 0x23, 0x03, 0x14, 0x00, 0x23, 0x02, 0x6A, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.global("n")?, Value::FuncRef(None));
    assert_eq!(instance.global("f")?, Value::FuncRef(Some(0)));
    assert_eq!(instance.global("num")?, Value::I32(5));
    assert_eq!(instance.global("slot")?, Value::FuncRef(None));
    assert_eq!(only_i32(instance.invoke("nullish", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("called", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("kept", &[])?)?, 12);
    assert_eq!(instance.global("slot")?, Value::FuncRef(Some(0)));
    assert_eq!(instance.global("num")?, Value::I32(5));

    let imported = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(2, &[0x01, 0x01, b'e', 0x01, b'g', 0x03, 0x70, 0x00])?,
        func_section(&[0, 0, 0])?,
        section(6, &[1, 0x70, 0x00, 0x23, 0x00, 0x0B])?,
        exports(&[("call", 0, 1), ("isnull", 0, 2), ("copy", 3, 1)])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x23, 0x01, 0x14, 0x00, 0x0b],
            &[0x00, 0x23, 0x01, 0xD1, 0x0b],
        ])?,
    ]);
    let module = Module::parse(&imported)?;
    let mut live =
        Instance::instantiate(&module, vec![ImportValue::Global(Value::FuncRef(Some(0)))])?;
    assert_eq!(live.global("copy")?, Value::FuncRef(Some(0)));
    assert_eq!(only_i32(live.invoke("call", &[])?)?, 7);
    let mut empty =
        Instance::instantiate(&module, vec![ImportValue::Global(Value::FuncRef(None))])?;
    assert_eq!(empty.global("copy")?, Value::FuncRef(None));
    assert_eq!(only_i32(empty.invoke("isnull", &[])?)?, 1);
    assert!(matches!(
        Instance::instantiate(&module, vec![ImportValue::Global(Value::I32(0))]),
        Err(Error::Link {
            detail: "global import"
        })
    ));

    let number = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x70, 0x01, 0xD0, 0x70, 0x0B])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x41, 0x00, 0x24, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&number),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let immutable = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x70, 0x00, 0xD0, 0x70, 0x0B])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xD2, 0x00, 0x24, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&immutable),
        Err(Error::Invalid {
            detail: "immutable global"
        })
    ));
    let nonnull = module_bytes(&[section(6, &[1, 0x64, 0x70, 0x00, 0xD2, 0x00, 0x0B])?]);
    assert!(matches!(
        Module::parse(&nonnull),
        Err(Error::Invalid {
            detail: "function index"
        })
    ));
    let wrong_null = module_bytes(&[section(6, &[1, 0x70, 0x00, 0xD0, 0x6f, 0x0B])?]);
    assert!(matches!(
        Module::parse(&wrong_null),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let numeric_init = module_bytes(&[section(6, &[1, 0x70, 0x00, 0x41, 0x00, 0x0B])?]);
    assert!(matches!(
        Module::parse(&numeric_init),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let missing = module_bytes(&[section(6, &[1, 0x70, 0x00, 0xD2, 0x00, 0x0B])?]);
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "function index"
        })
    ));
    Ok(())
}

#[test]
fn nonnull_funcref_global_keeps_a_function() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let nine: &[u8] = &[0x00, 0x41, 0x09, 0x0b];
    let call_g: &[u8] = &[0x00, 0x23, 0x00, 0x14, 0x00, 0x0b];
    let call_copy: &[u8] = &[0x00, 0x23, 0x01, 0x14, 0x00, 0x0b];
    let call_slot: &[u8] = &[0x00, 0x23, 0x02, 0x14, 0x00, 0x0b];
    let set_nn: &[u8] = &[0x00, 0xD2, 0x01, 0xD4, 0x24, 0x02, 0x23, 0x03, 0x0b];
    let set_back: &[u8] = &[0x00, 0x23, 0x00, 0x24, 0x02, 0x23, 0x03, 0x0b];
    let trap_set: &[u8] = &[0x00, 0xD0, 0x70, 0xD4, 0x24, 0x02, 0x0b];
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 0, 0, 0, 0, 0, 1])?,
        section(
            6,
            &[
                4, 0x64, 0x70, 0x00, 0xD2, 0x00, 0x0b, 0x64, 0x70, 0x00, 0x23, 0x00, 0x0b, 0x64,
                0x70, 0x01, 0xD2, 0x00, 0x0b, 0x7f, 0x00, 0x41, 0x05, 0x0b,
            ],
        )?,
        exports(&[
            ("g", 3, 0),
            ("copy", 3, 1),
            ("slot", 3, 2),
            ("num", 3, 3),
            ("call", 0, 2),
            ("via", 0, 3),
            ("read", 0, 4),
            ("set", 0, 5),
            ("back", 0, 6),
            ("trap", 0, 7),
        ])?,
        code(&[
            seven, nine, call_g, call_copy, call_slot, set_nn, set_back, trap_set,
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.global("g")?, Value::FuncRef(Some(0)));
    assert_eq!(instance.global("copy")?, Value::FuncRef(Some(0)));
    assert_eq!(instance.global("slot")?, Value::FuncRef(Some(0)));
    assert_eq!(instance.global("num")?, Value::I32(5));
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("via", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("read", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("set", &[])?)?, 5);
    assert_eq!(instance.global("slot")?, Value::FuncRef(Some(1)));
    assert_eq!(instance.global("g")?, Value::FuncRef(Some(0)));
    assert_eq!(instance.global("num")?, Value::I32(5));
    assert_eq!(only_i32(instance.invoke("read", &[])?)?, 9);
    expect_trap(instance.invoke("trap", &[]), Trap::NullReference)?;
    assert_eq!(instance.global("slot")?, Value::FuncRef(Some(1)));
    assert_eq!(instance.global("num")?, Value::I32(5));
    assert_eq!(only_i32(instance.invoke("back", &[])?)?, 5);
    assert_eq!(instance.global("slot")?, Value::FuncRef(Some(0)));
    assert_eq!(only_i32(instance.invoke("read", &[])?)?, 7);
    assert_eq!(instance.global("copy")?, Value::FuncRef(Some(0)));
    assert_eq!(instance.global("num")?, Value::I32(5));

    let null_init = module_bytes(&[section(6, &[1, 0x64, 0x70, 0x00, 0xD0, 0x70, 0x0B])?]);
    assert!(matches!(
        Module::parse(&null_init),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let numeric_init = module_bytes(&[section(6, &[1, 0x64, 0x70, 0x00, 0x41, 0x00, 0x0B])?]);
    assert!(matches!(
        Module::parse(&numeric_init),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let from_null = module_bytes(&[section(
        6,
        &[
            2, 0x70, 0x00, 0xD0, 0x70, 0x0B, 0x64, 0x70, 0x00, 0x23, 0x00, 0x0B,
        ],
    )?]);
    assert!(matches!(
        Module::parse(&from_null),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let into_null = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(
            6,
            &[
                2, 0x64, 0x70, 0x00, 0xD2, 0x00, 0x0B, 0x70, 0x00, 0x23, 0x00, 0x0B,
            ],
        )?,
    ]);
    assert!(matches!(
        Module::parse(&into_null),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let mutable_source = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(
            6,
            &[
                2, 0x64, 0x70, 0x01, 0xD2, 0x00, 0x0B, 0x64, 0x70, 0x00, 0x23, 0x00, 0x0B,
            ],
        )?,
    ]);
    assert!(matches!(
        Module::parse(&mutable_source),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let itself = module_bytes(&[section(6, &[1, 0x64, 0x70, 0x00, 0x23, 0x00, 0x0B])?]);
    assert!(matches!(
        Module::parse(&itself),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let forward = module_bytes(&[section(
        6,
        &[
            2, 0x64, 0x70, 0x00, 0x23, 0x01, 0x0B, 0x64, 0x70, 0x00, 0xD2, 0x00, 0x0B,
        ],
    )?]);
    assert!(matches!(
        Module::parse(&forward),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let bare_set = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x64, 0x70, 0x01, 0xD2, 0x00, 0x0B])?,
        code(&[&[0x00, 0xD2, 0x00, 0x24, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&bare_set),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let number_set = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x64, 0x70, 0x01, 0xD2, 0x00, 0x0B])?,
        code(&[&[0x00, 0x41, 0x00, 0x24, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&number_set),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let local = single(&[1, 0x60, 0, 0], "run", &[0x01, 0x01, 0x64, 0x70, 0x0b])?;
    assert!(matches!(
        Module::parse(&local),
        Err(Error::Unsupported {
            detail: "non-integer value"
        })
    ));

    let imported = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(2, &[0x01, 0x01, b'e', 0x01, b'g', 0x03, 0x64, 0x70, 0x00])?,
        func_section(&[0, 0])?,
        section(6, &[1, 0x64, 0x70, 0x00, 0x23, 0x00, 0x0B])?,
        exports(&[("call", 0, 1), ("copy", 3, 1)])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x23, 0x01, 0x14, 0x00, 0x0b],
        ])?,
    ]);
    let module = Module::parse(&imported)?;
    let mut live =
        Instance::instantiate(&module, vec![ImportValue::Global(Value::FuncRef(Some(0)))])?;
    assert_eq!(live.global("copy")?, Value::FuncRef(Some(0)));
    assert_eq!(only_i32(live.invoke("call", &[])?)?, 7);
    assert!(matches!(
        Instance::instantiate(&module, vec![ImportValue::Global(Value::FuncRef(None))]),
        Err(Error::Link {
            detail: "global import"
        })
    ));
    assert!(matches!(
        Instance::instantiate(&module, vec![ImportValue::Global(Value::I32(0))]),
        Err(Error::Link {
            detail: "global import"
        })
    ));
    Ok(())
}

#[test]
fn defined_global_initializes_the_next_global() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let call1: &[u8] = &[0x00, 0x41, 0x01, 0x11, 0x00, 0x00, 0x0b];
    let call0: &[u8] = &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b];
    let read_num: &[u8] = &[0x00, 0x23, 0x04, 0x0b];
    let via: &[u8] = &[0x00, 0x23, 0x03, 0x14, 0x00, 0x0b];
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        section(5, &[1, 0x00, 1])?,
        section(
            6,
            &[
                5, 0x7f, 0x00, 0x41, 0x01, 0x0b, 0x7f, 0x00, 0x23, 0x00, 0x0b, 0x70, 0x00, 0xD2,
                0x00, 0x0b, 0x70, 0x00, 0x23, 0x02, 0x0b, 0x7f, 0x01, 0x41, 0x09, 0x0b,
            ],
        )?,
        exports(&[
            ("copy", 3, 1),
            ("copyf", 3, 3),
            ("num", 3, 4),
            ("call", 0, 1),
            ("miss", 0, 2),
            ("read", 0, 3),
            ("via", 0, 4),
            ("mem", 2, 0),
        ])?,
        section(9, &[1, 0x00, 0x23, 0x01, 0x0b, 1, 0])?,
        code(&[seven, call1, call0, read_num, via])?,
        section(11, &[1, 0x00, 0x23, 0x01, 0x0b, 1, 0xab])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.global("copy")?, Value::I32(1));
    assert_eq!(instance.global("copyf")?, Value::FuncRef(Some(0)));
    assert_eq!(instance.global("num")?, Value::I32(9));
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    expect_trap(instance.invoke("miss", &[]), Trap::UninitializedElement)?;
    assert_eq!(only_i32(instance.invoke("via", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("read", &[])?)?, 9);
    assert_eq!(&instance.memory("mem")?[..3], &[0, 0xab, 0]);

    let mutable = module_bytes(&[section(
        6,
        &[
            2, 0x7f, 0x01, 0x41, 0x01, 0x0b, 0x7f, 0x00, 0x23, 0x00, 0x0b,
        ],
    )?]);
    assert!(matches!(
        Module::parse(&mutable),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let into_funcref = module_bytes(&[section(
        6,
        &[
            2, 0x7f, 0x00, 0x41, 0x01, 0x0b, 0x70, 0x00, 0x23, 0x00, 0x0b,
        ],
    )?]);
    assert!(matches!(
        Module::parse(&into_funcref),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let into_i32 = module_bytes(&[section(
        6,
        &[
            2, 0x70, 0x00, 0xD0, 0x70, 0x0b, 0x7f, 0x00, 0x23, 0x00, 0x0b,
        ],
    )?]);
    assert!(matches!(
        Module::parse(&into_i32),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let itself = module_bytes(&[section(6, &[1, 0x7f, 0x00, 0x23, 0x00, 0x0b])?]);
    assert!(matches!(
        Module::parse(&itself),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let forward = module_bytes(&[section(
        6,
        &[
            2, 0x7f, 0x00, 0x23, 0x01, 0x0b, 0x7f, 0x00, 0x41, 0x01, 0x0b,
        ],
    )?]);
    assert!(matches!(
        Module::parse(&forward),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    Ok(())
}

#[test]
fn i32_add_initializes_the_global_and_the_offsets() -> Result<(), Error> {
    let seven: &[u8] = &[0x00, 0x41, 0x07, 0x0b];
    let read: &[u8] = &[0x00, 0x23, 0x01, 0x0b];
    let call: &[u8] = &[0x00, 0x41, 0x02, 0x11, 0x00, 0x00, 0x0b];
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 3])?,
        section(5, &[1, 0x00, 1])?,
        section(
            6,
            &[
                9, 0x7f, 0x00, 0x41, 0x01, 0x0b, 0x7f, 0x00, 0x23, 0x00, 0x41, 41, 0x6A, 0x0b,
                0x7f, 0x00, 0x41, 10, 0x41, 3, 0x6B, 0x0b, 0x7f, 0x00, 0x41, 6, 0x41, 7, 0x6C,
                0x0b, 0x7f, 0x00, 0x41, 10, 0x41, 3, 0x6B, 0x41, 2, 0x6C, 0x0b, 0x7f, 0x00, 0x41,
                0x7f, 0x41, 0x01, 0x6A, 0x0b, 0x7e, 0x00, 0x42, 20, 0x42, 22, 0x7C, 0x0b, 0x7e,
                0x00, 0x42, 9, 0x42, 4, 0x7D, 0x0b, 0x7e, 0x00, 0x42, 6, 0x42, 7, 0x7E, 0x0b,
            ],
        )?,
        exports(&[
            ("sum", 3, 1),
            ("diff", 3, 2),
            ("prod", 3, 3),
            ("nest", 3, 4),
            ("wrap", 3, 5),
            ("wide", 3, 6),
            ("wsub", 3, 7),
            ("wmul", 3, 8),
            ("read", 0, 1),
            ("call", 0, 2),
            ("mem", 2, 0),
        ])?,
        section(9, &[1, 0x00, 0x23, 0x00, 0x41, 0x01, 0x6A, 0x0b, 1, 0])?,
        code(&[seven, read, call])?,
        section(11, &[1, 0x00, 0x23, 0x00, 0x41, 0x03, 0x6A, 0x0b, 1, 0xab])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.global("sum")?, Value::I32(42));
    assert_eq!(instance.global("diff")?, Value::I32(7));
    assert_eq!(instance.global("prod")?, Value::I32(42));
    assert_eq!(instance.global("nest")?, Value::I32(14));
    assert_eq!(instance.global("wrap")?, Value::I32(0));
    assert_eq!(instance.global("wide")?, Value::I64(42));
    assert_eq!(instance.global("wsub")?, Value::I64(5));
    assert_eq!(instance.global("wmul")?, Value::I64(42));
    assert_eq!(only_i32(instance.invoke("read", &[])?)?, 42);
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    assert_eq!(instance.memory("mem")?[4], 0xab);
    assert_eq!(instance.memory("mem")?[0], 0);

    let imported = module_bytes(&[
        section(2, &[1, 1, b'e', 1, b'g', 3, 0x7f, 0])?,
        section(6, &[1, 0x7f, 0x00, 0x23, 0x00, 0x41, 0x03, 0x6A, 0x0b])?,
        exports(&[("sum", 3, 1)])?,
    ]);
    let module = Module::parse(&imported)?;
    let imported = Instance::instantiate(&module, vec![ImportValue::Global(Value::I32(5))])?;
    assert_eq!(imported.global("sum")?, Value::I32(8));

    let mutable = module_bytes(&[section(
        6,
        &[
            2, 0x7f, 0x01, 0x41, 0x01, 0x0b, 0x7f, 0x00, 0x41, 0x01, 0x23, 0x00, 0x6A, 0x0b,
        ],
    )?]);
    assert!(matches!(
        Module::parse(&mutable),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let forward = module_bytes(&[section(
        6,
        &[
            2, 0x7f, 0x00, 0x41, 0x01, 0x23, 0x01, 0x6A, 0x0b, 0x7f, 0x00, 0x41, 0x01, 0x0b,
        ],
    )?]);
    assert!(matches!(
        Module::parse(&forward),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let divided = module_bytes(&[section(
        6,
        &[1, 0x7f, 0x00, 0x41, 0x01, 0x41, 0x02, 0x6D, 0x0b],
    )?]);
    assert!(matches!(
        Module::parse(&divided),
        Err(Error::Invalid {
            detail: "constant expression"
        })
    ));
    let one = module_bytes(&[section(6, &[1, 0x7f, 0x00, 0x41, 0x01, 0x6A, 0x0b])?]);
    assert!(matches!(
        Module::parse(&one),
        Err(Error::Invalid {
            detail: "constant expression"
        })
    ));
    let gc = module_bytes(&[section(6, &[1, 0x7f, 0x00, 0x41, 0x01, 0xFB])?]);
    assert!(matches!(
        Module::parse(&gc),
        Err(Error::Unsupported {
            detail: "extended constant expression"
        })
    ));
    Ok(())
}

#[test]
fn funcref_param_and_result_round_trip() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(
            1,
            &[
                3, 0x60, 2, 0x7f, 0x70, 1, 0x7f, 0x60, 0, 1, 0x7f, 0x60, 0, 1, 0x70,
            ],
        )?,
        func_section(&[0, 1, 1, 1, 2, 1, 1, 1])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[
            ("sum", 0, 0),
            ("nullish", 0, 1),
            ("called", 0, 2),
            ("byref", 0, 3),
            ("made", 0, 4),
            ("used", 0, 5),
            ("indirect", 0, 6),
            ("tail", 0, 7),
        ])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0])?,
        code(&[
            &[0x00, 0x20, 0x00, 0x20, 0x01, 0xD1, 0x6A, 0x0b],
            &[0x00, 0x41, 0x05, 0xD0, 0x70, 0x10, 0x00, 0x0b],
            &[0x00, 0x41, 0x05, 0xD2, 0x00, 0xD4, 0x10, 0x00, 0x0b],
            &[0x00, 0x41, 0x05, 0xD0, 0x70, 0xD2, 0x00, 0x14, 0x00, 0x0b],
            &[0x00, 0xD2, 0x00, 0x0b],
            &[0x00, 0x10, 0x04, 0xD1, 0x0b],
            &[
                0x00, 0x41, 0x05, 0xD0, 0x70, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b,
            ],
            &[0x00, 0x41, 0x05, 0xD2, 0x00, 0x12, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(
        only_i32(instance.invoke("sum", &[i32(5), Value::FuncRef(None)])?)?,
        6
    );
    assert_eq!(
        only_i32(instance.invoke("sum", &[i32(5), Value::FuncRef(Some(0))])?)?,
        5
    );
    assert_eq!(only_i32(instance.invoke("nullish", &[])?)?, 6);
    assert_eq!(only_i32(instance.invoke("called", &[])?)?, 5);
    assert_eq!(only_i32(instance.invoke("byref", &[])?)?, 6);
    assert_eq!(instance.invoke("made", &[])?, vec![Value::FuncRef(Some(0))]);
    assert_eq!(only_i32(instance.invoke("used", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("indirect", &[])?)?, 6);
    assert_eq!(only_i32(instance.invoke("tail", &[])?)?, 5);
    assert!(matches!(
        instance.invoke("sum", &[i32(5), i32(0)]),
        Err(Error::Invalid {
            detail: "argument type"
        })
    ));

    let stored = module_bytes(&[
        section(1, &[1, 0x60, 1, 0x70, 0])?,
        func_section(&[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x41, 0x00, 0x21, 0x00]])?,
    ]);
    assert!(matches!(
        Module::parse(&stored),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let anyref = module_bytes(&[section(1, &[1, 0x60, 1, 0x6E, 0])?, func_section(&[0])?]);
    assert!(matches!(
        Module::parse(&anyref),
        Err(Error::Unsupported {
            detail: "non-integer function"
        })
    ));
    Ok(())
}

#[test]
fn nonnull_funcref_param_rejects_null() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(
            1,
            &[
                3, 0x60, 0, 1, 0x7f, 0x60, 1, 0x64, 0x70, 1, 0x7f, 0x60, 0, 1, 0x64, 0x70,
            ],
        )?,
        func_section(&[0, 1, 2, 0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[
            ("take", 0, 1),
            ("made", 0, 2),
            ("live", 0, 3),
            ("round", 0, 4),
            ("indirect", 0, 5),
        ])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 1])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x20, 0x00, 0x14, 0x00, 0x0b],
            &[0x00, 0xD2, 0x00, 0xD4, 0x0b],
            &[0x00, 0xD2, 0x00, 0xD4, 0x10, 0x01, 0x0b],
            &[0x00, 0x10, 0x02, 0x14, 0x00, 0x0b],
            &[0x00, 0xD2, 0x00, 0xD4, 0x41, 0x00, 0x11, 0x01, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(
        only_i32(instance.invoke("take", &[Value::FuncRef(Some(0))])?)?,
        7
    );
    assert_eq!(instance.invoke("made", &[])?, vec![Value::FuncRef(Some(0))]);
    assert_eq!(only_i32(instance.invoke("live", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("round", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("indirect", &[])?)?, 7);
    assert!(matches!(
        instance.invoke("take", &[Value::FuncRef(None)]),
        Err(Error::Invalid {
            detail: "argument type"
        })
    ));

    let nullable = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 1, 0x64, 0x70, 1, 0x7f])?,
        func_section(&[0, 1, 0])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x20, 0x00, 0x14, 0x00, 0x0b],
            &[0x00, 0xD2, 0x00, 0x10, 0x01, 0x0b],
        ])?,
    ]);
    assert!(matches!(
        Module::parse(&nullable),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let bare = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x64, 0x70])?,
        func_section(&[0])?,
        code(&[&[0x00, 0xD2, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&bare),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let trap = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 1, 0x64, 0x70, 1, 0x7f])?,
        func_section(&[0, 1, 0])?,
        exports(&[("run", 0, 2)])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x20, 0x00, 0x14, 0x00, 0x0b],
            &[0x00, 0xD0, 0x70, 0xD4, 0x10, 0x01, 0x0b],
        ])?,
    ]);
    expect_trap(invoke(&trap, "run", &[]), Trap::NullReference)?;
    Ok(())
}

#[test]
fn arithmetic_control_memory_and_globals() -> Result<(), Error> {
    let early = single(
        &[1, 0x60, 0, 1, 0x7f],
        "run",
        &[
            0x00, 0x02, 0x7f, 0x41, 0x07, 0x0c, 0x00, 0x41, 0x09, 0x0b, 0x0b,
        ],
    )?;
    assert_eq!(only_i32(invoke(&early, "run", &[])?)?, 7);

    let abs = single(
        &[1, 0x60, 1, 0x7f, 1, 0x7f],
        "run",
        &[
            0x00, 0x20, 0x00, 0x41, 0x00, 0x48, 0x04, 0x7f, 0x41, 0x00, 0x20, 0x00, 0x6b, 0x05,
            0x20, 0x00, 0x0b, 0x0b,
        ],
    )?;
    assert_eq!(only_i32(invoke(&abs, "run", &[i32(-5)])?)?, 5);
    assert_eq!(only_i32(invoke(&abs, "run", &[i32(4)])?)?, 4);

    let mut twice_body = vec![0x01, 0x01, 0x7f];
    twice_body.extend_from_slice(&[
        0x03, 0x40, 0x20, 0x01, 0x20, 0x00, 0x45, 0x0d, 0x01, 0x1a, 0x20, 0x01, 0x41, 0x02, 0x6a,
        0x21, 0x01, 0x20, 0x00, 0x41, 0x01, 0x6b, 0x21, 0x00, 0x0c, 0x00, 0x0b, 0x20, 0x01, 0x0b,
    ]);
    let twice = single(&[1, 0x60, 1, 0x7f, 1, 0x7f], "run", &twice_body)?;
    assert_eq!(only_i32(invoke(&twice, "run", &[i32(4)])?)?, 8);
    assert_eq!(only_i32(invoke(&twice, "run", &[i32(0)])?)?, 0);

    let div = module_bytes(&[
        section(1, &[1, 0x60, 2, 0x7f, 0x7f, 1, 0x7f])?,
        func_section(&[0, 0])?,
        exports(&[("div", 0, 0), ("rem", 0, 1)])?,
        code(&[
            &[0x00, 0x20, 0x00, 0x20, 0x01, 0x6d, 0x0b],
            &[0x00, 0x20, 0x00, 0x20, 0x01, 0x6f, 0x0b],
        ])?,
    ]);
    assert_eq!(
        only_i32(invoke(&div, "div", &[i32(-5), i32(2)])?)?,
        u32::from_ne_bytes((-2_i32).to_ne_bytes())
    );
    assert_eq!(
        only_i32(invoke(&div, "rem", &[i32(-5), i32(2)])?)?,
        u32::from_ne_bytes((-1_i32).to_ne_bytes())
    );
    assert_eq!(
        only_i32(invoke(&div, "rem", &[i32(i32::MIN), i32(-1)])?)?,
        0
    );
    expect_trap(
        invoke(&div, "div", &[i32(i32::MIN), i32(-1)]),
        Trap::IntegerOverflow,
    )?;
    expect_trap(
        invoke(&div, "div", &[i32(1), i32(0)]),
        Trap::IntegerDivideByZero,
    )?;

    let add64 = module_bytes(&[
        section(1, &[2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7e])?,
        func_section(&[1])?,
        exports(&[("add", 0, 0)])?,
        code(&[&[0x00, 0x42, 0x14, 0x42, 0x16, 0x7c, 0x0b]])?,
    ]);
    assert_eq!(invoke(&add64, "add", &[])?, vec![i64(42)]);

    let memory = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f])?,
        func_section(&[0, 1])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0), ("mem", 2, 0), ("oob", 0, 1)])?,
        code(&[
            &[
                0x00, 0x41, 0x00, 0x41, 0x81, 0x84, 0x8c, 0x20, 0x36, 0x02, 0x00, 0x41, 0x00, 0x2d,
                0x00, 0x00, 0x0b,
            ],
            &[0x00, 0x20, 0x00, 0x28, 0x02, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&memory)?;
    assert_eq!(only_i32(instance.invoke("run", &[])?)?, 1);
    assert_eq!(&instance.memory("mem")?[..4], &[0x01, 0x02, 0x03, 0x04]);
    expect_trap(
        instance.invoke("oob", &[i32(65_536)]),
        Trap::OutOfBoundsMemory,
    )?;
    expect_trap(
        instance.invoke("oob", &[i32(65_535)]),
        Trap::OutOfBoundsMemory,
    )?;

    let grow = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(5, &[1, 0x01, 1, 2])?,
        exports(&[("grow", 0, 0), ("mem", 2, 0)])?,
        code(&[&[0x00, 0x41, 0x01, 0x40, 0x00, 0x0b]])?,
    ]);
    let mut instance = instantiate(&grow)?;
    assert_eq!(only_i32(instance.invoke("grow", &[])?)?, 1);
    assert_eq!(instance.memory("mem")?.len(), 131_072);
    assert_eq!(only_i32(instance.invoke("grow", &[])?)?, u32::MAX);
    assert_eq!(instance.memory("mem")?.len(), 131_072);

    let global = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x7f, 0x01, 0x41, 0x01, 0x0b])?,
        exports(&[("g", 3, 0), ("inc", 0, 0)])?,
        code(&[&[0x00, 0x23, 0x00, 0x41, 0x01, 0x6a, 0x24, 0x00, 0x0b]])?,
    ]);
    let mut instance = instantiate(&global)?;
    assert_eq!(instance.global("g")?, Value::I32(1));
    assert_eq!(instance.invoke("inc", &[])?, Vec::<Value>::new());
    assert_eq!(instance.global("g")?, Value::I32(2));
    Ok(())
}

#[test]
fn memory_fill_and_copy() -> Result<(), Error> {
    let fill: &[u8] = &[
        0x00, 0x41, 0x01, 0x41, 0xAB, 0x03, 0x41, 0x03, 0xFC, 0x0B, 0x00, 0x0B,
    ];
    let fill_len0: &[u8] = &[
        0x00, 0x41, 0x80, 0x80, 0x04, 0x41, 0x7F, 0x41, 0x00, 0xFC, 0x0B, 0x00, 0x0B,
    ];
    let fill_len1: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x11, 0x3A, 0x00, 0x00, 0x41, 0x80, 0x80, 0x04, 0x41, 0x7F, 0x41,
        0x01, 0xFC, 0x0B, 0x00, 0x0B,
    ];
    let fill_max: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x22, 0x3A, 0x00, 0x00, 0x41, 0x7F, 0x41, 0x7F, 0x41, 0x01, 0xFC,
        0x0B, 0x00, 0x0B,
    ];
    let fill_zero_hi: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0xC4, 0x00, 0x3A, 0x00, 0x00, 0x41, 0x81, 0x80, 0x04, 0x41, 0x7F,
        0x41, 0x00, 0xFC, 0x0B, 0x00, 0x0B,
    ];
    let copy_same: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x81, 0x84, 0x8C, 0x20, 0x36, 0x02, 0x00, 0x41, 0x00, 0x41, 0x00,
        0x41, 0x03, 0xFC, 0x0A, 0x00, 0x00, 0x0B,
    ];
    let copy_up: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x81, 0x84, 0x8C, 0x20, 0x36, 0x02, 0x00, 0x41, 0x01, 0x41, 0x00,
        0x41, 0x03, 0xFC, 0x0A, 0x00, 0x00, 0x0B,
    ];
    let copy_down: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x81, 0x84, 0x8C, 0x20, 0x36, 0x02, 0x00, 0x41, 0x00, 0x41, 0x01,
        0x41, 0x03, 0xFC, 0x0A, 0x00, 0x00, 0x0B,
    ];
    let copy_oob: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x11, 0x3A, 0x00, 0x00, 0x41, 0x01, 0x41, 0x22, 0x3A, 0x00, 0x00,
        0x41, 0x02, 0x41, 0x33, 0x3A, 0x00, 0x00, 0x41, 0x00, 0x41, 0xFE, 0xFF, 0x03, 0x41, 0x03,
        0xFC, 0x0A, 0x00, 0x00, 0x0B,
    ];
    let module = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0, 0, 0, 0, 0, 0, 0, 0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[
            ("fill", 0, 0),
            ("fill_len0", 0, 1),
            ("fill_len1", 0, 2),
            ("fill_max", 0, 3),
            ("fill_zero_hi", 0, 4),
            ("copy_same", 0, 5),
            ("copy_up", 0, 6),
            ("copy_down", 0, 7),
            ("copy_oob", 0, 8),
            ("mem", 2, 0),
        ])?,
        code(&[
            fill,
            fill_len0,
            fill_len1,
            fill_max,
            fill_zero_hi,
            copy_same,
            copy_up,
            copy_down,
            copy_oob,
        ])?,
    ]);
    let mut instance = instantiate(&module)?;
    assert_eq!(instance.invoke("fill", &[])?, Vec::<Value>::new());
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0xAB, 0xAB, 0xAB, 0x00]
    );
    assert_eq!(instance.invoke("fill_len0", &[])?, Vec::<Value>::new());
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0xAB, 0xAB, 0xAB, 0x00]
    );
    expect_trap(instance.invoke("fill_len1", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(instance.memory("mem")?.first().copied(), Some(0x11));
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    expect_trap(instance.invoke("fill_max", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(instance.memory("mem")?.first().copied(), Some(0x22));
    expect_trap(
        instance.invoke("fill_zero_hi", &[]),
        Trap::OutOfBoundsMemory,
    )?;
    assert_eq!(instance.memory("mem")?.first().copied(), Some(0x44));
    assert_eq!(instance.invoke("copy_same", &[])?, Vec::<Value>::new());
    assert_eq!(&instance.memory("mem")?[..4], &[0x01, 0x02, 0x03, 0x04]);
    assert_eq!(instance.invoke("copy_up", &[])?, Vec::<Value>::new());
    assert_eq!(&instance.memory("mem")?[..4], &[0x01, 0x01, 0x02, 0x03]);
    assert_eq!(instance.invoke("copy_down", &[])?, Vec::<Value>::new());
    assert_eq!(&instance.memory("mem")?[..4], &[0x02, 0x03, 0x04, 0x04]);
    expect_trap(instance.invoke("copy_oob", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(&instance.memory("mem")?[..3], &[0x11, 0x22, 0x33]);
    assert_eq!(instance.memory("mem")?.len(), 65_536);

    assert_eq!(trunc_sat_f32_i32(0x00, 1.9)?, 1);
    let bare = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC])?;
    assert!(matches!(Module::parse(&bare), Err(Error::Malformed { .. })));
    let memory_init = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x08])?;
    assert!(matches!(
        Module::parse(&memory_init),
        Err(Error::Malformed { .. })
    ));
    let data_drop = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x09])?;
    assert!(matches!(
        Module::parse(&data_drop),
        Err(Error::Malformed { .. })
    ));
    let missing = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0B, 0x00, 0x0B])?;
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "memory index"
        })
    ));
    let bad_fill = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xFC, 0x0B, 0x01, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_fill),
        Err(Error::Invalid {
            detail: "memory index"
        })
    ));
    let bad_copy = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xFC, 0x0A, 0x00, 0x01, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_copy),
        Err(Error::Invalid {
            detail: "memory index"
        })
    ));
    let bad_copy_dst = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xFC, 0x0A, 0x01, 0x00, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_copy_dst),
        Err(Error::Invalid {
            detail: "memory index"
        })
    ));
    let truncated = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x0A, 0x80])?;
    assert!(matches!(
        Module::parse(&truncated),
        Err(Error::Malformed { .. })
    ));
    Ok(())
}

#[test]
fn active_data_segment_initializes_memory() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0), ("mem", 2, 0)])?,
        code(&[&[0x00, 0x41, 0x01, 0x2d, 0x00, 0x00, 0x0b]])?,
        section(11, &[1, 0x00, 0x41, 0x01, 0x0b, 3, 0x11, 0x22, 0x33])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.memory("mem")?.last().copied(), Some(0));
    assert_eq!(only_i32(instance.invoke("run", &[])?)?, 0x11);

    let mut at_end = vec![1, 0x00, 0x41];
    at_end.extend(leb(65_536));
    at_end.extend([0x0b, 0]);
    let exact = module_bytes(&[
        section(5, &[1, 0x00, 1])?,
        exports(&[("mem", 2, 0)])?,
        section(11, &at_end)?,
    ]);
    let instance = instantiate(&exact)?;
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    assert_eq!(instance.memory("mem")?.first().copied(), Some(0));

    let mut past = vec![1, 0x00, 0x41];
    past.extend(leb(65_537));
    past.extend([0x0b, 0]);
    let past = module_bytes(&[section(5, &[1, 0x00, 1])?, section(11, &past)?]);
    assert!(matches!(
        instantiate(&past),
        Err(Error::Trap(Trap::OutOfBoundsMemory))
    ));

    let mut over = vec![1, 0x00, 0x41];
    over.extend(leb(65_536));
    over.extend([0x0b, 1, 0x7f]);
    let over = module_bytes(&[section(5, &[1, 0x00, 1])?, section(11, &over)?]);
    assert!(matches!(
        instantiate(&over),
        Err(Error::Trap(Trap::OutOfBoundsMemory))
    ));

    // i32.const -1 is the bit pattern 2^32-1, not address 0.
    let negative = module_bytes(&[
        section(5, &[1, 0x00, 1])?,
        section(11, &[1, 0x00, 0x41, 0x7f, 0x0b, 1, 0x01])?,
    ]);
    assert!(matches!(
        instantiate(&negative),
        Err(Error::Trap(Trap::OutOfBoundsMemory))
    ));

    let plain = module_bytes(&[section(5, &[1, 0x00, 1])?, exports(&[("mem", 2, 0)])?]);
    let instance = instantiate(&plain)?;
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    assert_eq!(instance.memory("mem")?.first().copied(), Some(0));

    assert!(instantiate(&module_bytes(&[section(11, &[0])?])).is_ok());

    let no_memory = module_bytes(&[section(11, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0x01])?]);
    assert!(matches!(
        Module::parse(&no_memory),
        Err(Error::Invalid {
            detail: "data memory"
        })
    ));

    let passive = module_bytes(&[section(5, &[1, 0x00, 1])?, section(11, &[1, 0x01])?]);
    assert!(matches!(
        Module::parse(&passive),
        Err(Error::Malformed { .. })
    ));
    let indexed = module_bytes(&[section(5, &[1, 0x00, 1])?, section(11, &[1, 0x02])?]);
    assert!(matches!(
        Module::parse(&indexed),
        Err(Error::Malformed { .. })
    ));
    let legacy = module_bytes(&[
        section(5, &[1, 0x00, 1])?,
        section(11, &[1, 0x41, 0x00, 0x0b, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&legacy),
        Err(Error::Malformed { .. })
    ));
    let f32_offset = module_bytes(&[section(5, &[1, 0x00, 1])?, section(11, &[1, 0x00, 0x43])?]);
    assert!(matches!(
        Module::parse(&f32_offset),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let f64_offset = module_bytes(&[section(5, &[1, 0x00, 1])?, section(11, &[1, 0x00, 0x44])?]);
    assert!(matches!(
        Module::parse(&f64_offset),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    assert!(matches!(
        Module::parse(&module_bytes(&[section(8, &[0])?])),
        Err(Error::Invalid {
            detail: "function index"
        })
    ));
    assert!(Module::parse(&module_bytes(&[section(12, &[0])?])).is_ok());
    assert!(Module::parse(&module_bytes(&[section(13, &[0])?])).is_ok());
    Ok(())
}

#[test]
fn active_data_prefix_02_initializes_the_selected_memory() -> Result<(), Error> {
    // No start section. memory.init of the dropped segment: n=1 traps, n=0 does not.
    let init_n1: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let init_n0: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("init_n1", 0, 0), ("init_n0", 0, 1), ("mem", 2, 0)])?,
        code(&[init_n1, init_n0])?,
        section(11, &[1, 0x02, 0x00, 0x41, 0x01, 0x0b, 1, 0x11])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    assert_eq!(instance.memory("mem")?[0], 0);
    assert_eq!(instance.memory("mem")?[1], 0x11);
    assert_eq!(instance.invoke("init_n0", &[])?, Vec::<Value>::new());
    assert_eq!(instance.memory("mem")?[0], 0);
    assert_eq!(instance.memory("mem")?[1], 0x11);
    expect_trap(instance.invoke("init_n1", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(instance.memory("mem")?[0], 0);
    assert_eq!(instance.memory("mem")?[1], 0x11);
    assert_eq!(instance.memory("mem")?.len(), 65_536);

    let rejected = module_bytes(&[
        section(5, &[1, 0x00, 1])?,
        section(11, &[1, 0x02, 0x01, 0x41, 0x01, 0x0b, 1, 0x11])?,
    ]);
    assert!(matches!(
        instantiate(&rejected),
        Err(Error::Invalid {
            detail: "memory index"
        })
    ));

    let second = module_bytes(&[
        section(5, &[2, 0x00, 1, 0x00, 1])?,
        exports(&[("mem0", 2, 0), ("mem1", 2, 1)])?,
        section(11, &[1, 0x02, 0x01, 0x41, 0x01, 0x0b, 1, 0x11])?,
    ]);
    let second = instantiate(&second)?;
    assert_eq!(second.memory("mem0")?[1], 0);
    assert_eq!(second.memory("mem1")?[1], 0x11);

    let no_memory = module_bytes(&[section(11, &[1, 0x02, 0x00, 0x41, 0x01, 0x0b, 1, 0x11])?]);
    assert!(matches!(
        Module::parse(&no_memory),
        Err(Error::Invalid {
            detail: "memory index"
        })
    ));
    Ok(())
}

#[test]
fn start_function_runs_after_initialization() -> Result<(), Error> {
    // Active data writes 0x11 at byte 0. Start loads that byte, copies it to
    // byte 1, then stores 0xAB at byte 0. Byte 1 is 0x11 only if data ran first.
    let store: &[u8] = &[
        0x00, 0x41, 0x01, 0x41, 0x00, 0x2d, 0x00, 0x00, 0x3a, 0x00, 0x00, 0x41, 0x00, 0x41, 0xab,
        0x01, 0x3a, 0x00, 0x00, 0x0b,
    ];
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("mem", 2, 0)])?,
        section(8, &[0])?,
        code(&[store])?,
        section(11, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0x11])?,
    ]);
    let instance = instantiate(&bytes)?;
    assert_eq!(instance.memory("mem")?[0], 0xAB);
    assert_eq!(instance.memory("mem")?[1], 0x11);

    let trap = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(8, &[0])?,
        code(&[&[0x00, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        instantiate(&trap),
        Err(Error::Trap(Trap::Unreachable))
    ));

    let param = module_bytes(&[
        section(1, &[1, 0x60, 1, 0x7f, 0])?,
        func_section(&[0])?,
        section(8, &[0])?,
    ]);
    assert!(matches!(
        Module::parse(&param),
        Err(Error::Invalid {
            detail: "start function"
        })
    ));

    let returns = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(8, &[0])?,
    ]);
    assert!(matches!(
        Module::parse(&returns),
        Err(Error::Invalid {
            detail: "start function"
        })
    ));

    let past = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(8, &[1])?,
    ]);
    assert!(matches!(
        Module::parse(&past),
        Err(Error::Invalid {
            detail: "function index"
        })
    ));

    instantiate(&module_bytes(&[]))?;

    let trailing = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(8, &[0, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&trailing),
        Err(Error::Malformed {
            detail: "trailing bytes",
            ..
        })
    ));

    assert!(Module::parse(&module_bytes(&[section(12, &[0])?])).is_ok());
    assert!(Module::parse(&module_bytes(&[section(13, &[0])?])).is_ok());
    Ok(())
}

#[test]
fn data_count_matches_data_segments() -> Result<(), Error> {
    // Prefix 0x00, i32.const 0, one byte 0x11, one memory page.
    let segment: &[u8] = &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0x11];
    let bytes = module_bytes(&[
        section(5, &[1, 0x00, 1])?,
        exports(&[("mem", 2, 0)])?,
        section(12, &[1])?,
        section(11, segment)?,
    ]);
    let instance = instantiate(&bytes)?;
    assert_eq!(instance.memory("mem")?[0], 0x11);

    let count_zero = module_bytes(&[
        section(5, &[1, 0x00, 1])?,
        section(12, &[0])?,
        section(11, segment)?,
    ]);
    assert!(matches!(
        Module::parse(&count_zero),
        Err(Error::Invalid {
            detail: "data count"
        })
    ));

    let no_data = module_bytes(&[section(12, &[1])?]);
    assert!(matches!(
        Module::parse(&no_data),
        Err(Error::Invalid {
            detail: "data count"
        })
    ));

    let count_two = module_bytes(&[
        section(5, &[1, 0x00, 1])?,
        section(12, &[2])?,
        section(11, segment)?,
    ]);
    assert!(matches!(
        Module::parse(&count_two),
        Err(Error::Invalid {
            detail: "data count"
        })
    ));

    let omitted = module_bytes(&[section(5, &[1, 0x00, 1])?, section(11, segment)?]);
    assert!(Module::parse(&omitted).is_ok());

    // No section 12. memory.init still copies the passive byte.
    let init: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let passive = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("init", 0, 0), ("mem", 2, 0)])?,
        code(&[init])?,
        section(11, &[1, 0x01, 1, 0x11])?,
    ]);
    let mut instance = instantiate(&passive)?;
    assert_eq!(instance.memory("mem")?[0], 0);
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());
    assert_eq!(instance.memory("mem")?[0], 0x11);

    assert!(matches!(
        Module::parse(&module_bytes(&[section(12, &[0, 0])?])),
        Err(Error::Malformed {
            detail: "trailing bytes",
            ..
        })
    ));
    assert!(Module::parse(&module_bytes(&[section(13, &[0])?])).is_ok());
    Ok(())
}

#[test]
fn memory_init_copies_passive_segment() -> Result<(), Error> {
    let init: &[u8] = &[
        0x00, 0x41, 0x01, 0x41, 0x00, 0x41, 0x03, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let mut zero_end = vec![0x00, 0x41];
    zero_end.extend(leb(65_536));
    zero_end.extend([0x41, 0x03, 0x41, 0x00, 0xFC, 0x08, 0x00, 0x00, 0x0B]);
    let mut oob_dest = vec![0x00, 0x41];
    oob_dest.extend(leb(65_536));
    oob_dest.extend([0x41, 0x00, 0x41, 0x01, 0xFC, 0x08, 0x00, 0x00, 0x0B]);
    // i32.const -1 is the bit pattern 2^32-1, not a small source offset.
    let oob_src: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x7F, 0x41, 0x01, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let mut zero_past_dest = vec![0x00, 0x41];
    zero_past_dest.extend(leb(65_537));
    zero_past_dest.extend([0x41, 0x00, 0x41, 0x00, 0xFC, 0x08, 0x00, 0x00, 0x0B]);
    let zero_past_src: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x04, 0x41, 0x00, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let module = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0, 0, 0, 0, 0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[
            ("init", 0, 0),
            ("zero_end", 0, 1),
            ("oob_dest", 0, 2),
            ("oob_src", 0, 3),
            ("zero_past_dest", 0, 4),
            ("zero_past_src", 0, 5),
            ("mem", 2, 0),
        ])?,
        code(&[
            init,
            zero_end.as_slice(),
            oob_dest.as_slice(),
            oob_src,
            zero_past_dest.as_slice(),
            zero_past_src,
        ])?,
        section(11, &[1, 0x01, 3, 0x11, 0x22, 0x33])?,
    ]);
    let mut instance = instantiate(&module)?;
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x00, 0x00, 0x00, 0x00]
    );
    assert_eq!(instance.invoke("zero_end", &[])?, Vec::<Value>::new());
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    assert_eq!(instance.memory("mem")?.first().copied(), Some(0));
    expect_trap(
        instance.invoke("zero_past_dest", &[]),
        Trap::OutOfBoundsMemory,
    )?;
    expect_trap(
        instance.invoke("zero_past_src", &[]),
        Trap::OutOfBoundsMemory,
    )?;
    expect_trap(instance.invoke("oob_dest", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(instance.memory("mem")?.first().copied(), Some(0));
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    expect_trap(instance.invoke("oob_src", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x00, 0x00, 0x00, 0x00]
    );
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    expect_trap(instance.invoke("oob_dest", &[]), Trap::OutOfBoundsMemory)?;
    expect_trap(instance.invoke("oob_src", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );

    let active_init: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let active_zero: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let active = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0), ("zero", 0, 1), ("mem", 2, 0)])?,
        code(&[active_init, active_zero])?,
        section(11, &[1, 0x00, 0x41, 0x01, 0x0b, 3, 0x11, 0x22, 0x33])?,
    ]);
    let mut instance = instantiate(&active)?;
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.invoke("zero", &[])?, Vec::<Value>::new());
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    expect_trap(instance.invoke("run", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.memory("mem")?.len(), 65_536);

    let bare = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC])?;
    assert!(matches!(Module::parse(&bare), Err(Error::Malformed { .. })));
    let data_drop = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x09])?;
    assert!(matches!(
        Module::parse(&data_drop),
        Err(Error::Malformed { .. })
    ));
    let indexed = module_bytes(&[section(5, &[1, 0x00, 1])?, section(11, &[1, 0x02])?]);
    assert!(matches!(
        Module::parse(&indexed),
        Err(Error::Malformed { .. })
    ));
    let no_memory = module_bytes(&[section(11, &[1, 0x01, 3, 0x11, 0x22, 0x33])?]);
    assert!(instantiate(&no_memory).is_ok());

    let bad_index = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x08, 0x01, 0x00, 0x0B,
        ]])?,
        section(11, &[1, 0x01, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_index),
        Err(Error::Invalid {
            detail: "data index"
        })
    ));
    let missing_segment = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x08, 0x00, 0x00, 0x0B,
        ]])?,
    ]);
    assert!(matches!(
        Module::parse(&missing_segment),
        Err(Error::Invalid {
            detail: "data index"
        })
    ));
    let bad_mem = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x08, 0x00, 0x01, 0x0B,
        ]])?,
        section(11, &[1, 0x01, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_mem),
        Err(Error::Invalid {
            detail: "memory index"
        })
    ));
    let short_stack = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x08, 0x00, 0x00, 0x0B]])?,
        section(11, &[1, 0x01, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&short_stack),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn data_drop_empties_the_segment() -> Result<(), Error> {
    let init: &[u8] = &[
        0x00, 0x41, 0x01, 0x41, 0x00, 0x41, 0x03, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let drop_seg: &[u8] = &[0x00, 0xFC, 0x09, 0x00, 0x0B];
    let init_n1: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let init_n0: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let module = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0, 0, 0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[
            ("init", 0, 0),
            ("drop_seg", 0, 1),
            ("init_n1", 0, 2),
            ("init_n0", 0, 3),
            ("mem", 2, 0),
        ])?,
        code(&[init, drop_seg, init_n1, init_n0])?,
        section(11, &[1, 0x01, 3, 0x11, 0x22, 0x33])?,
    ]);
    let mut instance = instantiate(&module)?;
    assert_eq!(instance.invoke("init", &[])?, Vec::<Value>::new());
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.invoke("drop_seg", &[])?, Vec::<Value>::new());
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    assert_eq!(instance.invoke("drop_seg", &[])?, Vec::<Value>::new());
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    expect_trap(instance.invoke("init_n1", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    assert_eq!(instance.invoke("init_n0", &[])?, Vec::<Value>::new());
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.memory("mem")?.len(), 65_536);

    let drop0: &[u8] = &[0x00, 0xFC, 0x09, 0x00, 0x0B];
    let init1: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x03, 0xFC, 0x08, 0x01, 0x00, 0x0B,
    ];
    let init0: &[u8] = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x08, 0x00, 0x00, 0x0B,
    ];
    let two = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0, 0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[
            ("drop0", 0, 0),
            ("init1", 0, 1),
            ("init0", 0, 2),
            ("mem", 2, 0),
        ])?,
        code(&[drop0, init1, init0])?,
        section(
            11,
            &[2, 0x01, 3, 0x11, 0x22, 0x33, 0x01, 3, 0xAA, 0xBB, 0xCC],
        )?,
    ]);
    let mut instance = instantiate(&two)?;
    assert_eq!(instance.invoke("drop0", &[])?, Vec::<Value>::new());
    assert_eq!(instance.invoke("init1", &[])?, Vec::<Value>::new());
    assert_eq!(&instance.memory("mem")?[..3], &[0xAA, 0xBB, 0xCC]);
    expect_trap(instance.invoke("init0", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(&instance.memory("mem")?[..3], &[0xAA, 0xBB, 0xCC]);
    assert_eq!(instance.memory("mem")?.len(), 65_536);

    let active = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("drop_seg", 0, 0), ("init_n1", 0, 1), ("mem", 2, 0)])?,
        code(&[drop_seg, init_n1])?,
        section(11, &[1, 0x00, 0x41, 0x01, 0x0b, 3, 0x11, 0x22, 0x33])?,
    ]);
    let mut instance = instantiate(&active)?;
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.invoke("drop_seg", &[])?, Vec::<Value>::new());
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    expect_trap(instance.invoke("init_n1", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(
        &instance.memory("mem")?[..5],
        &[0x00, 0x11, 0x22, 0x33, 0x00]
    );

    let bad_index = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xFC, 0x09, 0x01, 0x0B]])?,
        section(11, &[1, 0x01, 3, 0x11, 0x22, 0x33])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_index),
        Err(Error::Invalid {
            detail: "data index"
        })
    ));
    let missing = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x09])?;
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Malformed { .. })
    ));
    let indexed = module_bytes(&[section(5, &[1, 0x00, 1])?, section(11, &[1, 0x02])?]);
    assert!(matches!(
        Module::parse(&indexed),
        Err(Error::Malformed { .. })
    ));
    Ok(())
}

#[test]
fn data_offset_reads_imported_global() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(
            2,
            &[0x01, 0x03, b'e', b'n', b'v', 0x01, b'g', 0x03, 0x7f, 0x00],
        )?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("mem", 2, 0)])?,
        section(11, &[1, 0x00, 0x23, 0x00, 0x0b, 1, 0xab])?,
    ]);
    let module = Module::parse(&bytes)?;
    let instance = Instance::instantiate(&module, vec![ImportValue::Global(Value::I32(1))])?;
    assert_eq!(&instance.memory("mem")?[..3], &[0, 0xab, 0]);
    assert!(matches!(
        Instance::instantiate(&module, vec![ImportValue::Global(Value::I32(65_536))]),
        Err(Error::Trap(Trap::OutOfBoundsMemory))
    ));
    Ok(())
}

#[test]
fn deep_recursion_returns() -> Result<(), Error> {
    let rec = single(
        &[1, 0x60, 1, 0x7f, 1, 0x7f],
        "rec",
        &[
            0x00, 0x20, 0x00, 0x45, 0x04, 0x7f, 0x41, 0x01, 0x05, 0x20, 0x00, 0x41, 0x01, 0x6b,
            0x10, 0x00, 0x0b, 0x0b,
        ],
    )?;
    assert_eq!(only_i32(invoke(&rec, "rec", &[i32(10)])?)?, 1);
    assert_eq!(only_i32(invoke(&rec, "rec", &[i32(10_000)])?)?, 1);
    Ok(())
}

#[test]
fn float_arithmetic_comparisons_and_div_by_zero() -> Result<(), Error> {
    let mut add = vec![0x00];
    push_f64(&mut add, 20.5);
    push_f64(&mut add, 21.5);
    add.extend([0xA0, 0x0B]);
    let add = single(&[1, 0x60, 0, 1, 0x7C], "run", &add)?;
    assert_eq!(only_f64_bits(invoke(&add, "run", &[])?)?, 42.0f64.to_bits());

    let mut scaled = vec![0x00];
    push_f64(&mut scaled, 20.5);
    push_f64(&mut scaled, 21.5);
    scaled.push(0xA0);
    push_f64(&mut scaled, 2.0);
    scaled.push(0xA2);
    push_f64(&mut scaled, 4.0);
    scaled.extend([0xA1, 0x0B]);
    let scaled = single(&[1, 0x60, 0, 1, 0x7C], "run", &scaled)?;
    assert_eq!(
        only_f64_bits(invoke(&scaled, "run", &[])?)?,
        80.0f64.to_bits()
    );

    let mut div = vec![0x00];
    push_f64(&mut div, 1.0);
    push_f64(&mut div, 0.0);
    div.extend([0xA3, 0x0B]);
    let div = single(&[1, 0x60, 0, 1, 0x7C], "run", &div)?;
    assert_eq!(
        only_f64_bits(invoke(&div, "run", &[])?)?,
        f64::INFINITY.to_bits()
    );

    let mut eq = vec![0x00];
    push_f64(&mut eq, f64::NAN);
    push_f64(&mut eq, f64::NAN);
    eq.extend([0x61, 0x0B]);
    let eq = single(&[1, 0x60, 0, 1, 0x7F], "run", &eq)?;
    assert_eq!(only_i32(invoke(&eq, "run", &[])?)?, 0);

    let mut ne = vec![0x00];
    push_f64(&mut ne, f64::NAN);
    push_f64(&mut ne, f64::NAN);
    ne.extend([0x62, 0x0B]);
    let ne = single(&[1, 0x60, 0, 1, 0x7F], "run", &ne)?;
    assert_eq!(only_i32(invoke(&ne, "run", &[])?)?, 1);

    let mut add32 = vec![0x00];
    push_f32(&mut add32, 1.5);
    push_f32(&mut add32, 2.5);
    add32.extend([0x92, 0x0B]);
    let add32 = single(&[1, 0x60, 0, 1, 0x7D], "run", &add32)?;
    assert_eq!(
        only_f32_bits(invoke(&add32, "run", &[])?)?,
        4.0f32.to_bits()
    );
    Ok(())
}

#[test]
fn float_load_and_store_round_trip_and_bounds_trap() -> Result<(), Error> {
    let mut store64 = vec![0x00, 0x41, 0x00];
    push_f64(&mut store64, 42.0);
    store64.extend([0x39, 0x03, 0x00, 0x41, 0x00, 0x2B, 0x03, 0x00, 0x0B]);

    let mut store32 = vec![0x00, 0x41, 0x00];
    push_f32(&mut store32, 1.5);
    store32.extend([0x38, 0x02, 0x00, 0x41, 0x00, 0x2A, 0x02, 0x00, 0x0B]);

    let module = module_bytes(&[
        section(
            1,
            &[
                0x03, 0x60, 0x00, 0x01, 0x7C, 0x60, 0x00, 0x01, 0x7D, 0x60, 0x01, 0x7F, 0x01, 0x7C,
            ],
        )?,
        func_section(&[0, 1, 2])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[("f64", 0, 0), ("f32", 0, 1), ("oob", 0, 2), ("mem", 2, 0)])?,
        code(&[
            &store64,
            &store32,
            &[0x00, 0x20, 0x00, 0x2B, 0x03, 0x00, 0x0B],
        ])?,
    ]);
    let mut instance = instantiate(&module)?;
    assert_eq!(
        only_f64_bits(instance.invoke("f64", &[])?)?,
        42.0f64.to_bits()
    );
    assert_eq!(&instance.memory("mem")?[..8], &42.0f64.to_le_bytes());
    assert_eq!(
        only_f32_bits(instance.invoke("f32", &[])?)?,
        1.5f32.to_bits()
    );
    assert_eq!(&instance.memory("mem")?[..4], &1.5f32.to_le_bytes());
    expect_trap(
        instance.invoke("oob", &[i32(65_535)]),
        Trap::OutOfBoundsMemory,
    )?;
    assert_eq!(instance.memory("mem")?.len(), 65_536);
    Ok(())
}

#[test]
fn float_unary_min_max_and_copysign() -> Result<(), Error> {
    let sign = 0x8000_0000_0000_0000;

    assert_eq!(run_f64(0x99, &[-1.5])?, 1.5f64.to_bits());
    assert_eq!(run_f64(0x9F, &[4.0])?, 2.0f64.to_bits());
    assert!(f64::from_bits(run_f64(0x9F, &[-1.0])?).is_nan());

    assert!(f64::from_bits(run_f64(0xA4, &[f64::NAN, 1.0])?).is_nan());
    assert!(f64::from_bits(run_f64(0xA4, &[1.0, f64::NAN])?).is_nan());

    let min_neg_pos = run_f64(0xA4, &[-0.0, 0.0])?;
    let min_pos_neg = run_f64(0xA4, &[0.0, -0.0])?;
    assert_eq!(min_neg_pos & sign, sign);
    assert_eq!(min_pos_neg & sign, sign);
    assert_eq!(min_neg_pos & !sign, 0);
    assert_eq!(min_pos_neg & !sign, 0);

    let max_neg_pos = run_f64(0xA5, &[-0.0, 0.0])?;
    let max_pos_neg = run_f64(0xA5, &[0.0, -0.0])?;
    assert_eq!(max_neg_pos & sign, 0);
    assert_eq!(max_pos_neg & sign, 0);
    assert_eq!(max_neg_pos & !sign, 0);
    assert_eq!(max_pos_neg & !sign, 0);

    assert_eq!(run_f64(0x9E, &[0.5])?, 0.0f64.to_bits());
    assert_eq!(run_f64(0x9E, &[1.5])?, 2.0f64.to_bits());

    let mut copysign = vec![0x00];
    push_f32(&mut copysign, 1.25);
    push_f32(&mut copysign, -1.0);
    copysign.extend([0x98, 0x0B]);
    let copysign = single(&[1, 0x60, 0, 1, 0x7D], "run", &copysign)?;
    assert_eq!(
        only_f32_bits(invoke(&copysign, "run", &[])?)?,
        (-1.25f32).to_bits()
    );
    Ok(())
}

#[test]
fn nontrapping_conversions_and_reinterpret() -> Result<(), Error> {
    // i32.const -1, f64.convert_i32_s
    assert_eq!(
        only_f64_bits(run_body(0x7C, &[0x00, 0x41, 0x7F, 0xB7, 0x0B])?)?,
        (-1.0f64).to_bits()
    );
    // i32.const bits 0xFFFFFFFF, f64.convert_i32_u
    assert_eq!(
        only_f64_bits(run_body(0x7C, &[0x00, 0x41, 0x7F, 0xB8, 0x0B])?)?,
        4_294_967_295.0f64.to_bits()
    );
    // i32.const -1, f32.convert_i32_s / f32.convert_i32_u
    assert_eq!(
        only_f32_bits(run_body(0x7D, &[0x00, 0x41, 0x7F, 0xB2, 0x0B])?)?,
        (-1.0f32).to_bits()
    );
    assert_eq!(
        only_f32_bits(run_body(0x7D, &[0x00, 0x41, 0x7F, 0xB3, 0x0B])?)?,
        4_294_967_296.0f32.to_bits()
    );
    // i64.const -1, signed and unsigned conversions
    assert_eq!(
        only_f64_bits(run_body(0x7C, &[0x00, 0x42, 0x7F, 0xB9, 0x0B])?)?,
        (-1.0f64).to_bits()
    );
    assert_eq!(
        only_f64_bits(run_body(0x7C, &[0x00, 0x42, 0x7F, 0xBA, 0x0B])?)?,
        18_446_744_073_709_551_616.0f64.to_bits()
    );
    assert_eq!(
        only_f32_bits(run_body(0x7D, &[0x00, 0x42, 0x7F, 0xB4, 0x0B])?)?,
        (-1.0f32).to_bits()
    );
    assert_eq!(
        only_f32_bits(run_body(0x7D, &[0x00, 0x42, 0x7F, 0xB5, 0x0B])?)?,
        18_446_744_073_709_551_616.0f32.to_bits()
    );

    let mut demote = vec![0x00];
    push_f64(&mut demote, 1.5);
    demote.extend([0xB6, 0x0B]);
    assert_eq!(only_f32_bits(run_body(0x7D, &demote)?)?, 1.5f32.to_bits());

    let mut promote = vec![0x00];
    push_f32(&mut promote, 1.5);
    promote.extend([0xBB, 0x0B]);
    assert_eq!(only_f64_bits(run_body(0x7C, &promote)?)?, 1.5f64.to_bits());

    let mut as_i32 = vec![0x00];
    push_f32(&mut as_i32, 1.5);
    as_i32.extend([0xBC, 0x0B]);
    let bits = only_i32(run_body(0x7F, &as_i32)?)?;
    assert_eq!(bits, 1.5f32.to_bits());

    let mut as_f32 = vec![0x00, 0x41];
    as_f32.extend(leb(bits));
    as_f32.extend([0xBE, 0x0B]);
    assert_eq!(only_f32_bits(run_body(0x7D, &as_f32)?)?, 1.5f32.to_bits());

    let nan32 = 0x7F80_0001u32;
    let mut nan_i32 = vec![0x00, 0x43];
    nan_i32.extend(nan32.to_le_bytes());
    nan_i32.extend([0xBC, 0x0B]);
    assert_eq!(only_i32(run_body(0x7F, &nan_i32)?)?, nan32);
    let mut nan_f32 = vec![0x00, 0x41];
    nan_f32.extend(leb(nan32));
    nan_f32.extend([0xBE, 0x0B]);
    assert_eq!(only_f32_bits(run_body(0x7D, &nan_f32)?)?, nan32);

    let mut as_i64 = vec![0x00];
    push_f64(&mut as_i64, 1.5);
    as_i64.extend([0xBD, 0x0B]);
    assert_eq!(only_i64(run_body(0x7E, &as_i64)?)?, 1.5f64.to_bits());

    let nan64 = 0x7FF0_0000_0000_0001u64;
    let mut nan_i64 = vec![0x00, 0x44];
    nan_i64.extend(nan64.to_le_bytes());
    nan_i64.extend([0xBD, 0x0B]);
    assert_eq!(only_i64(run_body(0x7E, &nan_i64)?)?, nan64);
    let back = single(
        &[1, 0x60, 1, 0x7E, 1, 0x7C],
        "run",
        &[0x00, 0x20, 0x00, 0xBF, 0x0B],
    )?;
    assert_eq!(
        only_f64_bits(invoke(&back, "run", &[Value::I64(nan64)])?)?,
        nan64
    );

    Ok(())
}

#[test]
fn truncating_float_to_int_traps_out_of_range() -> Result<(), Error> {
    assert_eq!(trunc_f32_i32(0xA8, 1.9)?, 1);
    assert_eq!(trunc_f32_i32(0xA8, -1.9)?, bits_i32(-1));
    assert_eq!(trunc_f32_i32(0xA8, -0.9)?, 0);
    assert_eq!(trunc_f64_i32(0xAA, 1.9)?, 1);
    assert_eq!(trunc_f64_i32(0xAA, -1.9)?, bits_i32(-1));
    assert_eq!(trunc_f64_i32(0xAA, -0.9)?, 0);
    assert_eq!(trunc_f32_i64(0xAE, 1.9)?, 1);
    assert_eq!(trunc_f32_i64(0xAE, -1.9)?, bits_i64(-1));
    assert_eq!(trunc_f32_i64(0xAE, -0.9)?, 0);
    assert_eq!(trunc_f64_i64(0xB0, 1.9)?, 1);
    assert_eq!(trunc_f64_i64(0xB0, -1.9)?, bits_i64(-1));
    assert_eq!(trunc_f64_i64(0xB0, -0.9)?, 0);

    assert_eq!(trunc_f32_i32(0xA9, 1.9)?, 1);
    assert_eq!(trunc_f32_i32(0xA9, -0.9)?, 0);
    assert_eq!(trunc_f32_i32(0xA9, -0.0)?, 0);
    assert_eq!(trunc_f64_i32(0xAB, 1.9)?, 1);
    assert_eq!(trunc_f64_i32(0xAB, -0.9)?, 0);
    assert_eq!(trunc_f64_i32(0xAB, -0.0)?, 0);
    assert_eq!(trunc_f32_i64(0xAF, 1.9)?, 1);
    assert_eq!(trunc_f32_i64(0xAF, -0.9)?, 0);
    assert_eq!(trunc_f32_i64(0xAF, -0.0)?, 0);
    assert_eq!(trunc_f64_i64(0xB1, 1.9)?, 1);
    assert_eq!(trunc_f64_i64(0xB1, -0.9)?, 0);
    assert_eq!(trunc_f64_i64(0xB1, -0.0)?, 0);
    assert_eq!(trunc_f64_i64(0xB1, -0.5)?, 0);

    let nan32 = f32::from_bits(0x7F80_0001);
    trap_trunc_f32(0xA8, 0x7F, nan32)?;
    trap_trunc_f32(0xA8, 0x7F, f32::INFINITY)?;
    trap_trunc_f32(0xA8, 0x7F, f32::NEG_INFINITY)?;
    trap_trunc_f32(0xA9, 0x7F, nan32)?;
    trap_trunc_f32(0xA9, 0x7F, f32::INFINITY)?;
    trap_trunc_f32(0xA9, 0x7F, -1.0)?;
    trap_trunc_f64(0xAA, 0x7F, f64::NAN)?;
    trap_trunc_f64(0xAA, 0x7F, f64::INFINITY)?;
    trap_trunc_f64(0xAA, 0x7F, f64::NEG_INFINITY)?;
    trap_trunc_f64(0xAB, 0x7F, f64::NAN)?;
    trap_trunc_f64(0xAB, 0x7F, f64::INFINITY)?;
    trap_trunc_f64(0xAB, 0x7F, -1.0)?;
    trap_trunc_f32(0xAE, 0x7E, nan32)?;
    trap_trunc_f32(0xAE, 0x7E, f32::INFINITY)?;
    trap_trunc_f32(0xAE, 0x7E, f32::NEG_INFINITY)?;
    trap_trunc_f32(0xAF, 0x7E, nan32)?;
    trap_trunc_f32(0xAF, 0x7E, -1.0)?;
    trap_trunc_f64(0xB0, 0x7E, f64::NAN)?;
    trap_trunc_f64(0xB0, 0x7E, f64::INFINITY)?;
    trap_trunc_f64(0xB1, 0x7E, f64::NAN)?;
    trap_trunc_f64(0xB1, 0x7E, -1.0)?;

    assert_eq!(trunc_f64_i32(0xAA, -2_147_483_648.0)?, bits_i32(i32::MIN));
    trap_trunc_f64(0xAA, 0x7F, 2_147_483_648.0)?;
    trap_trunc_f64(0xAA, 0x7F, -2_147_483_649.0)?;
    assert_eq!(trunc_f64_i32(0xAB, 2_147_483_648.0)?, 2_147_483_648);
    assert_eq!(trunc_f64_i32(0xAB, 4_294_967_295.0)?, u32::MAX);
    trap_trunc_f64(0xAB, 0x7F, 4_294_967_296.0)?;

    // `2^63` and `-2^63` are exact f32 values. Exactly `-2^63` is `i64::MIN`.
    let two_63 = f32::from_bits(0x5F00_0000);
    let neg_two_63 = f32::from_bits(0xDF00_0000);
    assert_eq!(two_63.to_bits(), 9_223_372_036_854_775_808.0f32.to_bits());
    assert_eq!(
        neg_two_63.to_bits(),
        (-9_223_372_036_854_775_808.0f32).to_bits()
    );
    assert_eq!(trunc_f32_i64(0xAE, neg_two_63)?, bits_i64(i64::MIN));
    trap_trunc_f32(0xAE, 0x7E, two_63)?;
    trap_trunc_f32(0xAE, 0x7E, f32::from_bits(0xDF00_0001))?;
    assert_eq!(
        trunc_f64_i64(0xB0, -9_223_372_036_854_775_808.0)?,
        bits_i64(i64::MIN)
    );
    trap_trunc_f64(0xB0, 0x7E, 9_223_372_036_854_775_808.0)?;
    assert_eq!(
        trunc_f64_i64(0xB1, 9_223_372_036_854_775_808.0)?,
        9_223_372_036_854_775_808
    );
    trap_trunc_f64(0xB1, 0x7E, 18_446_744_073_709_551_616.0)?;
    assert_eq!(
        trunc_f64_i64(0xB1, 18_446_744_073_709_551_616.0 - 2048.0)?,
        u64::MAX - 2047
    );

    let prefix = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC])?;
    assert!(matches!(
        Module::parse(&prefix),
        Err(Error::Malformed { .. })
    ));
    let memory_init = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xFC, 0x08])?;
    assert!(matches!(
        Module::parse(&memory_init),
        Err(Error::Malformed { .. })
    ));
    Ok(())
}

#[test]
fn saturating_trunc_does_not_trap() -> Result<(), Error> {
    trap_trunc_f64(0xAA, 0x7F, f64::NAN)?;
    assert_eq!(trunc_sat_f64_i32(0x02, f64::NAN)?, 0);

    trap_trunc_f64(0xAB, 0x7F, -1.0)?;
    assert_eq!(trunc_sat_f64_i32(0x03, -1.0)?, 0);

    trap_trunc_f64(0xAA, 0x7F, f64::INFINITY)?;
    assert_eq!(trunc_sat_f64_i32(0x02, f64::INFINITY)?, bits_i32(i32::MAX));
    assert_eq!(
        trunc_sat_f64_i32(0x02, f64::NEG_INFINITY)?,
        bits_i32(i32::MIN)
    );
    assert_eq!(trunc_sat_f64_i32(0x03, f64::INFINITY)?, u32::MAX);
    assert_eq!(trunc_sat_f64_i32(0x03, f64::NEG_INFINITY)?, 0);

    assert_eq!(trunc_sat_f64_i32(0x02, 1.9)?, 1);
    assert_eq!(trunc_sat_f64_i32(0x02, -1.9)?, bits_i32(-1));
    assert_eq!(trunc_sat_f64_i32(0x03, -0.9)?, 0);

    let two_63 = 9_223_372_036_854_775_808.0;
    trap_trunc_f64(0xB0, 0x7E, two_63)?;
    assert_eq!(trunc_sat_f64_i64(0x06, two_63)?, bits_i64(i64::MAX));
    assert_eq!(
        trunc_sat_f64_i64(0x07, 18_446_744_073_709_551_616.0)?,
        u64::MAX
    );
    assert_eq!(trunc_sat_f64_i64(0x07, two_63)?, 9_223_372_036_854_775_808);

    let two_63_f32 = f32::from_bits(0x5F00_0000);
    trap_trunc_f32(0xAE, 0x7E, two_63_f32)?;
    assert_eq!(trunc_sat_f32_i64(0x04, two_63_f32)?, bits_i64(i64::MAX));

    assert_eq!(trunc_sat_f32_i32(0x00, 1.9)?, 1);
    assert_eq!(trunc_sat_f32_i32(0x00, -1.9)?, bits_i32(-1));
    assert_eq!(trunc_sat_f32_i32(0x01, 1.9)?, 1);
    assert_eq!(trunc_sat_f32_i64(0x05, 1.9)?, 1);

    assert_eq!(
        only_f64_bits(run_body(0x7C, &[0x00, 0x41, 0x7F, 0xB7, 0x0B])?)?,
        (-1.0f64).to_bits()
    );
    let nan32 = 0x7F80_0001u32;
    let mut nan_i32 = vec![0x00, 0x43];
    nan_i32.extend(nan32.to_le_bytes());
    nan_i32.extend([0xBC, 0x0B]);
    assert_eq!(only_i32(run_body(0x7F, &nan_i32)?)?, nan32);
    Ok(())
}

#[test]
fn malformed_and_invalid_modules_are_errors() -> Result<(), Error> {
    assert!(matches!(
        Module::parse(&[0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00]),
        Err(Error::Malformed { .. })
    ));
    assert!(matches!(
        Module::parse(&[0x00, 0x61, 0x73, 0x6d]),
        Err(Error::Malformed { .. })
    ));
    assert!(Module::parse(&[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]).is_ok());
    let duplicate = module_bytes(&[section(1, &[1, 0x60, 0, 0])?, section(1, &[1, 0x60, 0, 0])?]);
    assert!(matches!(
        Module::parse(&duplicate),
        Err(Error::Malformed { .. })
    ));
    let mismatch = single(
        &[1, 0x60, 0, 1, 0x7f],
        "run",
        &[0x00, 0x42, 0x01, 0x42, 0x02, 0x6a, 0x0b],
    )?;
    assert!(matches!(
        Module::parse(&mismatch),
        Err(Error::Invalid { .. })
    ));
    let bare_if = single(
        &[1, 0x60, 0, 1, 0x7f],
        "run",
        &[0x00, 0x41, 0x01, 0x04, 0x7f, 0x41, 0x02, 0x0b, 0x0b],
    )?;
    assert!(matches!(
        Module::parse(&bare_if),
        Err(Error::Invalid { .. })
    ));
    let table = module_bytes(&[section(4, &[0])?]);
    assert!(Module::parse(&table).is_ok());
    let not_funcref = module_bytes(&[section(4, &[1, 0x71, 0x00, 0])?]);
    assert!(matches!(
        Module::parse(&not_funcref),
        Err(Error::Unsupported {
            detail: "table type"
        })
    ));
    let reference = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xd0, 0x0b])?;
    assert!(matches!(
        Module::parse(&reference),
        Err(Error::Unsupported { .. })
    ));
    Ok(())
}

const STRUCT_I32: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x5f, 0x02, 0x7f, 0x00, 0x7f,
    0x00,
];

const NESTED_REF: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0a, 0x02, 0x5f, 0x01, 0x7f, 0x00, 0x5f,
    0x01, 0x64, 0x00, 0x00,
];

#[test]
fn structs_allocate_through_gc_and_survive_collection() -> Result<(), Error> {
    // Engine is declared first so struct roots unregister before the heap drops.
    let mut engine = test_engine()?;
    let scalar = Module::parse(STRUCT_I32)?;
    let object = engine.alloc_struct(&scalar, 0, &[StructInit::I32(7), StructInit::I32(8)])?;
    engine.collect_minor()?;
    assert_eq!(engine.read_i32(&object, 0)?, 7);
    assert_eq!(engine.read_i32(&object, 1)?, 8);

    let nested = Module::parse(NESTED_REF)?;
    let parent = {
        let child = engine.alloc_struct(&nested, 0, &[StructInit::I32(99)])?;
        engine.alloc_struct(&nested, 1, &[StructInit::Ref(&child)])?
    };
    engine.collect_minor()?;
    let child = engine
        .read_ref(&parent, 0)?
        .ok_or(Error::invalid("missing edge"))?;
    assert_eq!(engine.read_i32(&child, 0)?, 99);
    assert!(matches!(
        engine.alloc_struct(&nested, 1, &[StructInit::Null]),
        Err(Error::Invalid { .. })
    ));

    let packed = Module::parse(&module_bytes(&[section(
        1,
        &[0x02, 0x5f, 0x01, 0x78, 0x00, 0x5f, 0x01, 0x77, 0x00],
    )?]))?;
    let byte = engine.alloc_struct(&packed, 0, &[StructInit::I8(0xfe)])?;
    let wide = engine.alloc_struct(&packed, 1, &[StructInit::I16(0xfffe)])?;
    assert_eq!(engine.read_i8(&byte, 0)?, 0xfe);
    assert_eq!(engine.read_i16(&wide, 0)?, 0xfffe);

    let hierarchy = Module::parse(&module_bytes(&[section(
        1,
        &[
            0x04, 0x50, 0x00, 0x5f, 0x01, 0x7f, 0x00, 0x50, 0x01, 0x00, 0x5f, 0x02, 0x7f, 0x00,
            0x7e, 0x00, 0x5f, 0x01, 0x63, 0x00, 0x00, 0x5f, 0x01, 0x7e, 0x00,
        ],
    )?]))?;
    let child = engine.alloc_struct(&hierarchy, 1, &[StructInit::I32(2), StructInit::I64(3)])?;
    let holder = engine.alloc_struct(&hierarchy, 2, &[StructInit::Ref(&child)])?;
    let held = engine
        .read_ref(&holder, 0)?
        .ok_or(Error::invalid("missing edge"))?;
    assert_eq!(engine.read_i32(&held, 0)?, 2);
    assert_eq!(engine.read_i64(&held, 1)?, 3);
    let other = engine.alloc_struct(&hierarchy, 3, &[StructInit::I64(4)])?;
    assert!(matches!(
        engine.alloc_struct(&hierarchy, 2, &[StructInit::Ref(&other)]),
        Err(Error::Invalid { .. })
    ));
    let empty = engine.alloc_struct(&hierarchy, 2, &[StructInit::Null])?;
    assert!(engine.read_ref(&empty, 0)?.is_none());

    let final_super = module_bytes(&[section(
        1,
        &[0x02, 0x5f, 0x00, 0x50, 0x01, 0x00, 0x5f, 0x00],
    )?]);
    assert!(matches!(
        Module::parse(&final_super),
        Err(Error::Invalid { .. })
    ));
    let forward = Module::parse(&module_bytes(&[section(
        1,
        &[0x02, 0x5f, 0x01, 0x63, 0x01, 0x00, 0x5f, 0x00],
    )?]))?;
    let tail = engine.alloc_struct(&forward, 1, &[])?;
    let head = engine.alloc_struct(&forward, 0, &[StructInit::Ref(&tail)])?;
    assert!(engine.read_ref(&head, 0)?.is_some());

    let array = Module::parse(&module_bytes(&[section(1, &[0x01, 0x5e, 0x7f, 0x00])?]))?;
    assert!(matches!(
        engine.alloc_struct(&array, 0, &[]),
        Err(Error::Invalid { .. })
    ));
    Ok(())
}

#[test]
fn exported_funcref_table_returns_its_slots() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0])?,
        section(4, &[1, 0x70, 0x00, 2])?,
        exports(&[("set", 0, 1), ("call", 0, 2), ("t", 1, 0)])?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x41, 0x00, 0xD2, 0x00, 0x26, 0x00, 0x41, 0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.table("t")?, &[None, None]);
    instance.invoke("set", &[])?;
    assert_eq!(instance.table("t")?, &[Some(0), None]);
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 7);
    assert!(matches!(
        instance.memory("t"),
        Err(Error::Invalid { detail: "export" })
    ));
    assert!(matches!(
        instance.global("t"),
        Err(Error::Invalid { detail: "export" })
    ));

    let index_one = module_bytes(&[section(4, &[1, 0x70, 0x00, 1])?, exports(&[("t", 1, 1)])?]);
    assert!(matches!(
        Module::parse(&index_one),
        Err(Error::Invalid {
            detail: "export index"
        })
    ));
    let no_table = module_bytes(&[exports(&[("t", 1, 0)])?]);
    assert!(matches!(
        Module::parse(&no_table),
        Err(Error::Invalid {
            detail: "export index"
        })
    ));
    let tag = module_bytes(&[section(4, &[1, 0x70, 0x00, 1])?, exports(&[("t", 4, 0)])?]);
    assert!(matches!(
        Module::parse(&tag),
        Err(Error::Invalid {
            detail: "export index"
        })
    ));
    let duplicate = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("t", 0, 0), ("t", 1, 0)])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&duplicate),
        Err(Error::Invalid {
            detail: "duplicate export"
        })
    ));
    Ok(())
}

#[test]
fn uncaught_throw_traps() -> Result<(), Error> {
    // Tag 0 is `() -> ()`, tag 1 is `(i32) -> ()`, and tag 2 is `(i32, i64) -> ()`.
    // `result` is `() -> i32` and only throws. That validates because `throw`
    // makes the stack unreachable. The store after `throw` does not run.
    let bytes = module_bytes(&[
        section(
            1,
            &[
                4, 0x60, 0, 0, 0x60, 1, 0x7f, 0, 0x60, 2, 0x7f, 0x7e, 0, 0x60, 0, 1, 0x7f,
            ],
        )?,
        func_section(&[0, 0, 0, 3, 0])?,
        section(5, &[1, 0x00, 1])?,
        section(13, &[3, 0x00, 0, 0x00, 1, 0x00, 2])?,
        exports(&[
            ("bare", 0, 0),
            ("valued", 0, 1),
            ("pair", 0, 2),
            ("result", 0, 3),
            ("store", 0, 4),
            ("mem", 2, 0),
        ])?,
        code(&[
            &[0x00, 0x08, 0x00, 0x0b],
            &[0x00, 0x41, 0x07, 0x08, 0x01, 0x0b],
            &[0x00, 0x41, 0x01, 0x42, 0x02, 0x08, 0x02, 0x0b],
            &[0x00, 0x08, 0x00, 0x0b],
            &[
                0x00, 0x41, 0x00, 0x41, 0x01, 0x36, 0x02, 0x00, 0x08, 0x00, 0x41, 0x00, 0x41, 0x02,
                0x36, 0x02, 0x00, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    expect_trap(instance.invoke("bare", &[]), Trap::UncaughtException)?;
    expect_trap(instance.invoke("valued", &[]), Trap::UncaughtException)?;
    expect_trap(instance.invoke("pair", &[]), Trap::UncaughtException)?;
    expect_trap(instance.invoke("result", &[]), Trap::UncaughtException)?;
    expect_trap(instance.invoke("store", &[]), Trap::UncaughtException)?;
    assert_eq!(instance.memory("mem")?[0], 1);
    assert_eq!(instance.memory("mem")?[1], 0);

    let start = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(13, &[1, 0x00, 0])?,
        section(8, &[0])?,
        code(&[&[0x00, 0x08, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        instantiate(&start),
        Err(Error::Trap(Trap::UncaughtException))
    ));

    let mismatch = module_bytes(&[
        section(1, &[2, 0x60, 1, 0x7f, 0, 0x60, 0, 0])?,
        func_section(&[1])?,
        section(13, &[1, 0x00, 0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x08, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&mismatch),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));

    let swapped = module_bytes(&[
        section(1, &[2, 0x60, 2, 0x7f, 0x7e, 0, 0x60, 0, 0])?,
        func_section(&[1])?,
        section(13, &[1, 0x00, 0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x42, 0x02, 0x41, 0x01, 0x08, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&swapped),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));

    let missing = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(13, &[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x08, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "tag index"
        })
    ));

    let attribute = module_bytes(&[section(13, &[1, 0x01, 0])?]);
    assert!(matches!(
        Module::parse(&attribute),
        Err(Error::Malformed {
            detail: "tag attribute",
            ..
        })
    ));

    let results = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(13, &[1, 0x00, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&results),
        Err(Error::Invalid { detail: "tag type" })
    ));
    // The function's own type has no results. The tag still names the type
    // that returns i32.
    let results_beside_func = module_bytes(&[
        section(1, &[2, 0x60, 0, 0, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        section(13, &[1, 0x00, 1])?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&results_beside_func),
        Err(Error::Invalid { detail: "tag type" })
    ));
    let missing_type = module_bytes(&[section(13, &[1, 0x00, 0])?]);
    assert!(matches!(
        Module::parse(&missing_type),
        Err(Error::Invalid {
            detail: "type index"
        })
    ));

    let struct_ty = module_bytes(&[section(1, &[1, 0x5f, 0])?, section(13, &[1, 0x00, 0])?]);
    assert!(matches!(
        Module::parse(&struct_ty),
        Err(Error::Invalid {
            detail: "function type"
        })
    ));

    let late = module_bytes(&[
        section(6, &[1, 0x7f, 0x00, 0x41, 0x00, 0x0b])?,
        section(13, &[0])?,
    ]);
    assert!(matches!(
        Module::parse(&late),
        Err(Error::Malformed {
            detail: "section order",
            ..
        })
    ));
    assert!(
        Module::parse(&module_bytes(&[
            section(5, &[1, 0x00, 1])?,
            section(13, &[0])?,
        ]))
        .is_ok()
    );

    let throw_ref = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x0A, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&throw_ref),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let bare_try = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x1F, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&bare_try),
        Err(Error::Invalid {
            detail: "type index"
        })
    ));
    let import = module_bytes(&[section(2, &[1, 1, b'e', 1, b't', 0x04])?]);
    assert!(matches!(
        Module::parse(&import),
        Err(Error::Malformed {
            detail: "truncated",
            ..
        })
    ));
    Ok(())
}

#[test]
fn try_table_catch_returns_the_thrown_i32() -> Result<(), Error> {
    // Tag 0 and tag 1 take an i32. Tag 2 takes nothing. `catch_here` catches
    // tag 0 as the try result. `catch_second` skips tag 0 and catches tag 1.
    // `catch_outer` targets the block outside the try, so the i32 after the
    // try does not run. `miss` has no catch and still traps. The store after
    // `throw` does not run. The store after the try does.
    let bytes = module_bytes(&[
        section(1, &[3, 0x60, 1, 0x7f, 0, 0x60, 0, 0, 0x60, 0, 1, 0x7f])?,
        func_section(&[2, 2, 2, 2, 1])?,
        section(5, &[1, 0x00, 1])?,
        section(13, &[3, 0x00, 0, 0x00, 0, 0x00, 1])?,
        exports(&[
            ("catch_here", 0, 0),
            ("catch_second", 0, 1),
            ("catch_outer", 0, 2),
            ("miss", 0, 3),
            ("store", 0, 4),
            ("mem", 2, 0),
        ])?,
        code(&[
            &[
                0x00, 0x1F, 0x7F, 0x01, 0x00, 0x00, 0x00, 0x41, 0x07, 0x08, 0x00, 0x41, 0x09, 0x0B,
                0x0B,
            ],
            &[
                0x00, 0x1F, 0x7F, 0x02, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x41, 0x05, 0x08, 0x01,
                0x41, 0x09, 0x0B, 0x0B,
            ],
            &[
                0x00, 0x02, 0x7F, 0x1F, 0x40, 0x01, 0x00, 0x00, 0x01, 0x41, 0x07, 0x08, 0x00, 0x0B,
                0x41, 0x01, 0x0B, 0x0B,
            ],
            &[0x00, 0x1F, 0x7F, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x0B],
            &[
                0x00, 0x41, 0x00, 0x41, 0x01, 0x36, 0x02, 0x00, 0x1F, 0x40, 0x01, 0x00, 0x02, 0x00,
                0x41, 0x04, 0x41, 0x02, 0x36, 0x02, 0x00, 0x08, 0x02, 0x41, 0x08, 0x41, 0x03, 0x36,
                0x02, 0x00, 0x0B, 0x41, 0x0C, 0x41, 0x04, 0x36, 0x02, 0x00, 0x0B,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("catch_here", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("catch_second", &[])?)?, 5);
    assert_eq!(only_i32(instance.invoke("catch_outer", &[])?)?, 7);
    expect_trap(instance.invoke("miss", &[]), Trap::UncaughtException)?;
    assert_eq!(instance.invoke("store", &[])?, Vec::<Value>::new());
    let memory = instance.memory("mem")?;
    assert_eq!(memory[0], 1);
    assert_eq!(memory[4], 2);
    assert_eq!(memory[8], 0);
    assert_eq!(memory[12], 4);

    let mismatch = module_bytes(&[
        section(1, &[2, 0x60, 0, 0, 0x60, 0, 1, 0x7f])?,
        func_section(&[1])?,
        section(13, &[1, 0x00, 0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x1F, 0x7F, 0x01, 0x00, 0x00, 0x00, 0x0B, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&mismatch),
        Err(Error::Invalid {
            detail: "catch type"
        })
    ));

    let missing = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(13, &[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x1F, 0x40, 0x01, 0x00, 0x00, 0x00, 0x0B, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "tag index"
        })
    ));

    let catch_all_ref = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x1F, 0x40, 0x01, 0x03, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&catch_all_ref),
        Err(Error::Invalid {
            detail: "unknown label"
        })
    ));
    let bad_kind = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x1F, 0x40, 0x01, 0x04, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_kind),
        Err(Error::Malformed {
            detail: "catch",
            ..
        })
    ));
    Ok(())
}

#[test]
fn try_table_catch_all_discards_the_payload() -> Result<(), Error> {
    // Tag 0 takes an i32. Tag 1 takes nothing. `catch_all` matches either tag
    // and does not push the payload. An earlier `catch` wins. A `catch_all`
    // before a `catch` wins. An inner `catch_all` wins over an outer `catch`.
    // The store after `throw` does not run. The store after the try does.
    let bytes = module_bytes(&[
        section(1, &[3, 0x60, 1, 0x7f, 0, 0x60, 0, 0, 0x60, 0, 1, 0x7f])?,
        func_section(&[1, 2, 2, 2, 2])?,
        section(5, &[1, 0x00, 1])?,
        section(13, &[2, 0x00, 0, 0x00, 1])?,
        exports(&[
            ("catch_all_store", 0, 0),
            ("specific_wins", 0, 1),
            ("all_wins", 0, 2),
            ("inner_all", 0, 3),
            ("all_first", 0, 4),
            ("mem", 2, 0),
        ])?,
        code(&[
            &[
                0x00, 0x41, 0x00, 0x41, 0x01, 0x36, 0x02, 0x00, 0x1F, 0x40, 0x01, 0x02, 0x00, 0x41,
                0x04, 0x41, 0x02, 0x36, 0x02, 0x00, 0x41, 0x07, 0x08, 0x00, 0x41, 0x08, 0x41, 0x03,
                0x36, 0x02, 0x00, 0x0B, 0x41, 0x0C, 0x41, 0x04, 0x36, 0x02, 0x00, 0x0B,
            ],
            &[
                0x00, 0x02, 0x7F, 0x1F, 0x40, 0x02, 0x00, 0x00, 0x01, 0x02, 0x00, 0x41, 0x07, 0x08,
                0x00, 0x0B, 0x41, 0x01, 0x0B, 0x0B,
            ],
            &[
                0x00, 0x02, 0x7F, 0x1F, 0x40, 0x02, 0x00, 0x00, 0x01, 0x02, 0x00, 0x08, 0x01, 0x0B,
                0x41, 0x01, 0x0B, 0x0B,
            ],
            &[
                0x00, 0x1F, 0x7F, 0x01, 0x00, 0x00, 0x00, 0x1F, 0x40, 0x01, 0x02, 0x00, 0x41, 0x07,
                0x08, 0x00, 0x0B, 0x41, 0x01, 0x0B, 0x0B,
            ],
            &[
                0x00, 0x02, 0x7F, 0x1F, 0x40, 0x02, 0x02, 0x00, 0x00, 0x00, 0x01, 0x41, 0x07, 0x08,
                0x00, 0x0B, 0x41, 0x01, 0x0B, 0x0B,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(
        instance.invoke("catch_all_store", &[])?,
        Vec::<Value>::new()
    );
    let memory = instance.memory("mem")?;
    assert_eq!(memory[0], 1);
    assert_eq!(memory[4], 2);
    assert_eq!(memory[8], 0);
    assert_eq!(memory[12], 4);
    assert_eq!(only_i32(instance.invoke("specific_wins", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("all_wins", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("inner_all", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("all_first", &[])?)?, 1);

    let mismatch = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x1F, 0x7F, 0x01, 0x02, 0x00, 0x0B, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&mismatch),
        Err(Error::Invalid {
            detail: "catch type"
        })
    ));
    let missing = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x1F, 0x40, 0x01, 0x02, 0x02, 0x0B, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "unknown label"
        })
    ));
    Ok(())
}

#[test]
fn exported_tag_returns_its_index() -> Result<(), Error> {
    // Both tags have the same type. The export returns the tag index, so the
    // second tag is 1. Throwing tag 0 still returns 7.
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 1, 0x7f, 0, 0x60, 0, 1, 0x7f])?,
        func_section(&[1])?,
        section(13, &[2, 0x00, 0, 0x00, 0])?,
        exports(&[("run", 0, 0), ("a", 4, 0), ("b", 4, 1)])?,
        code(&[&[
            0x00, 0x1F, 0x7F, 0x01, 0x00, 0x00, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x0B,
        ]])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.tag("a")?, 0);
    assert_eq!(instance.tag("b")?, 1);
    assert_eq!(only_i32(instance.invoke("run", &[])?)?, 7);
    assert!(matches!(
        instance.tag("run"),
        Err(Error::Invalid { detail: "export" })
    ));
    assert!(matches!(
        instance.invoke("a", &[]),
        Err(Error::Invalid { detail: "export" })
    ));

    let missing = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        section(13, &[2, 0x00, 0, 0x00, 0])?,
        exports(&[("a", 4, 2)])?,
    ]);
    assert!(matches!(
        Module::parse(&missing),
        Err(Error::Invalid {
            detail: "export index"
        })
    ));
    let none = module_bytes(&[exports(&[("a", 4, 0)])?]);
    assert!(matches!(
        Module::parse(&none),
        Err(Error::Invalid {
            detail: "export index"
        })
    ));
    let bad_kind = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        section(13, &[1, 0x00, 0])?,
        exports(&[("a", 5, 0)])?,
    ]);
    assert!(matches!(
        Module::parse(&bad_kind),
        Err(Error::Malformed {
            detail: "export kind",
            ..
        })
    ));
    Ok(())
}

#[test]
fn imported_tag_is_thrown_and_exported() -> Result<(), Error> {
    // The import is tag 0. The tag section's tag is tag 1. Both have the same
    // type. The host must pass `ImportValue::Tag`.
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 1, 0x7f, 0, 0x60, 0, 1, 0x7f])?,
        section(2, &[1, 1, b'e', 1, b't', 0x04, 0x00, 0])?,
        func_section(&[1, 1])?,
        section(13, &[1, 0x00, 0])?,
        exports(&[("run0", 0, 0), ("run1", 0, 1), ("in", 4, 0), ("def", 4, 1)])?,
        code(&[
            &[
                0x00, 0x1F, 0x7F, 0x01, 0x00, 0x00, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x0B,
            ],
            &[
                0x00, 0x1F, 0x7F, 0x01, 0x00, 0x01, 0x00, 0x41, 0x05, 0x08, 0x01, 0x0B, 0x0B,
            ],
        ])?,
    ]);
    let module = Module::parse(&bytes)?;
    let mut instance = Instance::instantiate(&module, vec![ImportValue::Tag])?;
    assert_eq!(instance.tag("in")?, 0);
    assert_eq!(instance.tag("def")?, 1);
    assert_eq!(only_i32(instance.invoke("run0", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("run1", &[])?)?, 5);
    assert!(matches!(
        Instance::instantiate(&module, Vec::new()),
        Err(Error::Link {
            detail: "import count"
        })
    ));
    assert!(matches!(
        Instance::instantiate(&module, vec![ImportValue::Global(Value::I32(0))]),
        Err(Error::Link {
            detail: "import kind"
        })
    ));

    let attribute = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        section(2, &[1, 1, b'e', 1, b't', 0x04, 0x01, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&attribute),
        Err(Error::Malformed {
            detail: "tag attribute",
            ..
        })
    ));
    let results = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(2, &[1, 1, b'e', 1, b't', 0x04, 0x00, 0])?,
    ]);
    assert!(matches!(
        Module::parse(&results),
        Err(Error::Invalid { detail: "tag type" })
    ));
    Ok(())
}

#[test]
fn try_table_catch_ref_returns_the_exception() -> Result<(), Error> {
    // Tag 0 and tag 1 take an i32. `ref_store` catches tag 0 with the thrown
    // i32 and a non-null exnref. The store after `throw` does not run.
    // `ref_other` catches tag 1 and keeps a second exception. `plain` and
    // `all` catch without allocating. An earlier `catch` wins over `catch_ref`.
    let bytes = module_bytes(&[
        section(
            1,
            &[
                4, 0x60, 1, 0x7f, 0, 0x60, 0, 2, 0x7f, 0x64, 0x69, 0x60, 0, 1, 0x7f, 0x60, 0, 0,
            ],
        )?,
        func_section(&[1, 1, 2, 3, 2])?,
        section(5, &[1, 0x00, 1])?,
        section(13, &[2, 0x00, 0, 0x00, 0])?,
        exports(&[
            ("ref_store", 0, 0),
            ("ref_other", 0, 1),
            ("plain", 0, 2),
            ("all", 0, 3),
            ("earlier", 0, 4),
            ("mem", 2, 0),
        ])?,
        code(&[
            &[
                0x00, 0x41, 0x00, 0x41, 0x01, 0x36, 0x02, 0x00, 0x1F, 0x01, 0x01, 0x01, 0x00, 0x00,
                0x41, 0x04, 0x41, 0x02, 0x36, 0x02, 0x00, 0x41, 0x07, 0x08, 0x00, 0x41, 0x08, 0x41,
                0x03, 0x36, 0x02, 0x00, 0x0B, 0x41, 0x0C, 0x41, 0x04, 0x36, 0x02, 0x00, 0x0B,
            ],
            &[
                0x00, 0x1F, 0x01, 0x01, 0x01, 0x01, 0x00, 0x41, 0x09, 0x08, 0x01, 0x0B, 0x0B,
            ],
            &[
                0x00, 0x1F, 0x7F, 0x01, 0x00, 0x00, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x0B,
            ],
            &[
                0x00, 0x1F, 0x40, 0x01, 0x02, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x0B,
            ],
            &[
                0x00, 0x02, 0x7F, 0x1F, 0x01, 0x02, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x41, 0x07,
                0x08, 0x00, 0x0B, 0x1A, 0x0B, 0x0B,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    let stored = instance.invoke("ref_store", &[])?;
    let (payload, first) = match stored.as_slice() {
        [Value::I32(payload), Value::ExnRef(Some(id))] => (*payload, *id),
        _ => return Err(Error::broken("exception")),
    };
    assert_eq!(payload, 7);
    assert_eq!(instance.memory("mem")?[0], 1);
    assert_eq!(instance.memory("mem")?[4], 2);
    assert_eq!(instance.memory("mem")?[8], 0);
    assert_eq!(instance.memory("mem")?[12], 4);
    let other = instance.invoke("ref_other", &[])?;
    let (payload, second) = match other.as_slice() {
        [Value::I32(payload), Value::ExnRef(Some(id))] => (*payload, *id),
        _ => return Err(Error::broken("exception")),
    };
    assert_eq!(payload, 9);
    assert_ne!(first, second);
    let (tag, values) = instance.exception(first)?;
    assert_eq!(tag, 0);
    assert_eq!(values, &[Value::I32(7)]);
    let (tag, values) = instance.exception(second)?;
    assert_eq!(tag, 1);
    assert_eq!(values, &[Value::I32(9)]);
    let (tag, values) = instance.exception(first)?;
    assert_eq!(tag, 0);
    assert_eq!(values, &[Value::I32(7)]);

    let mut plain = instantiate(&bytes)?;
    assert_eq!(only_i32(plain.invoke("plain", &[])?)?, 7);
    assert!(matches!(
        plain.exception(0),
        Err(Error::Invalid {
            detail: "exception"
        })
    ));
    assert_eq!(plain.invoke("all", &[])?, Vec::<Value>::new());
    assert!(matches!(
        plain.exception(0),
        Err(Error::Invalid {
            detail: "exception"
        })
    ));
    assert_eq!(only_i32(plain.invoke("earlier", &[])?)?, 7);
    assert!(matches!(
        plain.exception(0),
        Err(Error::Invalid {
            detail: "exception"
        })
    ));

    let mismatch = module_bytes(&[
        section(1, &[2, 0x60, 1, 0x7f, 0, 0x60, 0, 1, 0x7f])?,
        func_section(&[1])?,
        section(13, &[1, 0x00, 0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x1F, 0x7F, 0x01, 0x01, 0x00, 0x00, 0x0B, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&mismatch),
        Err(Error::Invalid {
            detail: "catch type"
        })
    ));
    let null_local = single(
        &[1, 0x60, 0, 1, 0x69],
        "run",
        &[0x01, 0x01, 0x69, 0x20, 0x00, 0x0b],
    )?;
    let mut nulls = instantiate(&null_local)?;
    assert_eq!(nulls.invoke("run", &[])?, vec![Value::ExnRef(None)]);
    assert!(matches!(
        nulls.exception(0),
        Err(Error::Invalid {
            detail: "exception"
        })
    ));
    let nonnull = single(&[1, 0x60, 0, 0], "run", &[0x01, 0x01, 0x64, 0x69, 0x0b])?;
    assert!(matches!(
        Module::parse(&nonnull),
        Err(Error::Unsupported {
            detail: "non-integer value"
        })
    ));
    Ok(())
}

#[test]
fn try_table_catch_all_ref_returns_the_exception() -> Result<(), Error> {
    // Tag 0 and tag 1 take an i32. `all_ref` catches either tag with one
    // exnref and does not push the payload. The store after `throw` does not
    // run. `plain` is `catch_all` and allocates nothing. An earlier `catch`
    // wins over `catch_all_ref`.
    let bytes = module_bytes(&[
        section(
            1,
            &[
                4, 0x60, 1, 0x7f, 0, 0x60, 0, 1, 0x64, 0x69, 0x60, 0, 1, 0x7f, 0x60, 0, 0,
            ],
        )?,
        func_section(&[1, 1, 3, 2])?,
        section(5, &[1, 0x00, 1])?,
        section(13, &[2, 0x00, 0, 0x00, 0])?,
        exports(&[
            ("all_ref", 0, 0),
            ("all_other", 0, 1),
            ("plain", 0, 2),
            ("earlier", 0, 3),
            ("mem", 2, 0),
        ])?,
        code(&[
            &[
                0x00, 0x41, 0x00, 0x41, 0x01, 0x36, 0x02, 0x00, 0x1F, 0x01, 0x01, 0x03, 0x00, 0x41,
                0x04, 0x41, 0x02, 0x36, 0x02, 0x00, 0x41, 0x07, 0x08, 0x00, 0x41, 0x08, 0x41, 0x03,
                0x36, 0x02, 0x00, 0x0B, 0x41, 0x0C, 0x41, 0x04, 0x36, 0x02, 0x00, 0x0B,
            ],
            &[
                0x00, 0x1F, 0x01, 0x01, 0x03, 0x00, 0x41, 0x09, 0x08, 0x01, 0x0B, 0x0B,
            ],
            &[
                0x00, 0x1F, 0x40, 0x01, 0x02, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x0B,
            ],
            &[
                0x00, 0x02, 0x7F, 0x1F, 0x01, 0x02, 0x00, 0x00, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08,
                0x00, 0x0B, 0x1A, 0x41, 0x01, 0x0B, 0x0B,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    let stored = instance.invoke("all_ref", &[])?;
    let first = match stored.as_slice() {
        [Value::ExnRef(Some(id))] => *id,
        _ => return Err(Error::broken("exception")),
    };
    assert_eq!(instance.memory("mem")?[0], 1);
    assert_eq!(instance.memory("mem")?[4], 2);
    assert_eq!(instance.memory("mem")?[8], 0);
    assert_eq!(instance.memory("mem")?[12], 4);
    let other = instance.invoke("all_other", &[])?;
    let second = match other.as_slice() {
        [Value::ExnRef(Some(id))] => *id,
        _ => return Err(Error::broken("exception")),
    };
    assert_ne!(first, second);
    let (tag, values) = instance.exception(first)?;
    assert_eq!(tag, 0);
    assert_eq!(values, &[Value::I32(7)]);
    let (tag, values) = instance.exception(second)?;
    assert_eq!(tag, 1);
    assert_eq!(values, &[Value::I32(9)]);
    let (tag, values) = instance.exception(first)?;
    assert_eq!(tag, 0);
    assert_eq!(values, &[Value::I32(7)]);

    let mut plain = instantiate(&bytes)?;
    assert_eq!(plain.invoke("plain", &[])?, Vec::<Value>::new());
    assert!(matches!(
        plain.exception(0),
        Err(Error::Invalid {
            detail: "exception"
        })
    ));
    assert_eq!(only_i32(plain.invoke("earlier", &[])?)?, 7);
    assert!(matches!(
        plain.exception(0),
        Err(Error::Invalid {
            detail: "exception"
        })
    ));

    let mismatch = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x1F, 0x40, 0x01, 0x03, 0x00, 0x0B, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&mismatch),
        Err(Error::Invalid {
            detail: "catch type"
        })
    ));
    Ok(())
}

#[test]
fn throw_ref_rethrows_the_caught_exception() -> Result<(), Error> {
    // Tag 0 takes an i32. `rethrow` catches it with `catch_ref`, then
    // `throw_ref` rethrows it to an outer `catch`, which returns the thrown
    // i32. `rethrow_ref` rethrows to an outer `catch_ref`, which receives
    // the same exnref and allocates nothing. `null` rethrows `ref.null exn`
    // and traps. `miss` rethrows with no handler left and traps.
    let bytes = module_bytes(&[
        section(
            1,
            &[
                4, 0x60, 1, 0x7f, 0, 0x60, 0, 2, 0x7f, 0x64, 0x69, 0x60, 0, 1, 0x7f, 0x60, 0, 0,
            ],
        )?,
        func_section(&[2, 1, 3, 3])?,
        section(13, &[1, 0x00, 0])?,
        exports(&[
            ("rethrow", 0, 0),
            ("rethrow_ref", 0, 1),
            ("null", 0, 2),
            ("miss", 0, 3),
        ])?,
        code(&[
            &[
                0x00, 0x02, 0x7F, 0x1F, 0x40, 0x01, 0x00, 0x00, 0x01, 0x02, 0x01, 0x1F, 0x01, 0x01,
                0x01, 0x00, 0x01, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x0B, 0x0A, 0x0B, 0x41, 0x01, 0x0B,
                0x0B,
            ],
            &[
                0x00, 0x02, 0x01, 0x1F, 0x40, 0x01, 0x01, 0x00, 0x01, 0x02, 0x01, 0x1F, 0x01, 0x01,
                0x01, 0x00, 0x01, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x0B, 0x0A, 0x0B, 0x00, 0x0B, 0x0B,
            ],
            &[0x00, 0xD0, 0x69, 0x0A, 0x0B],
            &[
                0x00, 0x02, 0x01, 0x1F, 0x01, 0x01, 0x01, 0x00, 0x01, 0x41, 0x07, 0x08, 0x00, 0x0B,
                0x0B, 0x0A, 0x0B,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("rethrow", &[])?)?, 7);
    let (tag, values) = instance.exception(0)?;
    assert_eq!(tag, 0);
    assert_eq!(values, &[Value::I32(7)]);
    assert!(matches!(
        instance.exception(1),
        Err(Error::Invalid {
            detail: "exception"
        })
    ));

    let mut instance = instantiate(&bytes)?;
    let stored = instance.invoke("rethrow_ref", &[])?;
    assert_eq!(stored, vec![Value::I32(7), Value::ExnRef(Some(0))]);
    let (tag, values) = instance.exception(0)?;
    assert_eq!(tag, 0);
    assert_eq!(values, &[Value::I32(7)]);
    assert!(matches!(
        instance.exception(1),
        Err(Error::Invalid {
            detail: "exception"
        })
    ));
    expect_trap(instance.invoke("null", &[]), Trap::NullReference)?;
    expect_trap(instance.invoke("miss", &[]), Trap::UncaughtException)?;

    let operand = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0x41, 0x00, 0x0A, 0x0B]])?,
    ]);
    assert!(matches!(
        Module::parse(&operand),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn ref_null_exn_pushes_a_null_exnref() -> Result<(), Error> {
    // `ref.null exn` returns a null exnref and allocates nothing. Feeding
    // it to `throw_ref` traps. An extern heap stays unsupported and a
    // null does not satisfy a non-null exnref result.
    let returns = single(&[1, 0x60, 0, 1, 0x69], "run", &[0x00, 0xD0, 0x69, 0x0B])?;
    let mut instance = instantiate(&returns)?;
    assert_eq!(instance.invoke("run", &[])?, vec![Value::ExnRef(None)]);
    assert!(matches!(
        instance.exception(0),
        Err(Error::Invalid {
            detail: "exception"
        })
    ));
    let throws = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xD0, 0x69, 0x0A, 0x0B])?;
    let mut instance = instantiate(&throws)?;
    expect_trap(instance.invoke("run", &[]), Trap::NullReference)?;
    let any_heap = single(&[1, 0x60, 0, 0], "run", &[0x00, 0xD0, 0x6E, 0x1A, 0x0B])?;
    assert!(matches!(
        Module::parse(&any_heap),
        Err(Error::Unsupported {
            detail: "reference type"
        })
    ));
    let nonnull = single(
        &[1, 0x60, 0, 1, 0x64, 0x69],
        "run",
        &[0x00, 0xD0, 0x69, 0x0B],
    )?;
    assert!(matches!(
        Module::parse(&nonnull),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

fn exn_id(value: Value) -> Result<u32, Error> {
    match value {
        Value::ExnRef(Some(id)) => Ok(id),
        Value::ExnRef(None)
        | Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::ExternRef(_)
        | Value::FuncRef(_) => Err(Error::broken("exception")),
    }
}

fn mem_i32(bytes: &[u8]) -> Result<u32, Error> {
    let raw = bytes.get(..4).ok_or(Error::broken("memory"))?;
    let mut bits = [0; 4];
    bits.copy_from_slice(raw);
    Ok(u32::from_le_bytes(bits))
}

#[test]
fn exnref_local_starts_null_and_keeps_an_i32() -> Result<(), Error> {
    // Local 0 starts null. `keep` stores a caught exnref beside an i32 and
    // writes that i32 to memory. `tee` does the same through `local.tee`.
    let bytes = module_bytes(&[
        section(
            1,
            &[
                4, 0x60, 1, 0x7f, 0, 0x60, 0, 1, 0x7f, 0x60, 0, 1, 0x69, 0x60, 0, 1, 0x64, 0x69,
            ],
        )?,
        func_section(&[2, 1, 2, 2])?,
        section(5, &[1, 0x00, 1])?,
        section(13, &[1, 0x00, 0])?,
        exports(&[
            ("bare", 0, 0),
            ("fresh", 0, 1),
            ("keep", 0, 2),
            ("tee", 0, 3),
            ("mem", 2, 0),
        ])?,
        code(&[
            &[0x01, 0x01, 0x69, 0x20, 0x00, 0x0b],
            &[0x01, 0x01, 0x69, 0x20, 0x00, 0xD1, 0x0b],
            &[
                0x02, 0x01, 0x7f, 0x01, 0x69, 0x41, 0x09, 0x21, 0x00, 0x1F, 0x03, 0x01, 0x03, 0x00,
                0x41, 0x07, 0x08, 0x00, 0x0B, 0x21, 0x01, 0x41, 0x00, 0x20, 0x00, 0x36, 0x02, 0x00,
                0x20, 0x01, 0x0b,
            ],
            &[
                0x02, 0x01, 0x7f, 0x01, 0x69, 0x41, 0x04, 0x21, 0x00, 0x1F, 0x03, 0x01, 0x03, 0x00,
                0x41, 0x07, 0x08, 0x00, 0x0B, 0x22, 0x01, 0x1A, 0x41, 0x00, 0x20, 0x00, 0x36, 0x02,
                0x00, 0x20, 0x01, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.invoke("bare", &[])?, vec![Value::ExnRef(None)]);
    assert_eq!(only_i32(instance.invoke("fresh", &[])?)?, 1);
    let kept = exn_id(
        instance
            .invoke("keep", &[])?
            .pop()
            .ok_or(Error::broken("exception"))?,
    )?;
    assert_eq!(mem_i32(instance.memory("mem")?)?, 9);
    assert_eq!(instance.exception(kept)?, (0, &[Value::I32(7)][..]));
    let teed = exn_id(
        instance
            .invoke("tee", &[])?
            .pop()
            .ok_or(Error::broken("exception"))?,
    )?;
    assert_eq!(mem_i32(instance.memory("mem")?)?, 4);
    assert_eq!(instance.exception(teed)?, (0, &[Value::I32(7)][..]));
    assert_eq!(instance.exception(kept)?, (0, &[Value::I32(7)][..]));

    let number = single(
        &[1, 0x60, 0, 0],
        "run",
        &[0x01, 0x01, 0x69, 0x41, 0x00, 0x21, 0x00],
    )?;
    assert!(matches!(
        Module::parse(&number),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let nonnull = single(&[1, 0x60, 0, 0], "run", &[0x01, 0x01, 0x64, 0x69, 0x0b])?;
    assert!(matches!(
        Module::parse(&nonnull),
        Err(Error::Unsupported {
            detail: "non-integer value"
        })
    ));
    Ok(())
}

#[test]
fn exnref_global_keeps_a_caught_exception() -> Result<(), Error> {
    // `n` is `ref.null exn`. `copy` reads that immutable global. `slot` stores
    // a caught exnref. The i32 global beside it stays 5.
    let bytes = module_bytes(&[
        section(
            1,
            &[
                4, 0x60, 1, 0x7f, 0, 0x60, 0, 1, 0x7f, 0x60, 0, 1, 0x69, 0x60, 0, 1, 0x64, 0x69,
            ],
        )?,
        func_section(&[1, 1])?,
        section(5, &[1, 0x00, 1])?,
        section(13, &[1, 0x00, 0])?,
        section(
            6,
            &[
                4, 0x69, 0x00, 0xD0, 0x69, 0x0B, 0x69, 0x00, 0x23, 0x00, 0x0B, 0x7f, 0x01, 0x41,
                0x05, 0x0B, 0x69, 0x01, 0xD0, 0x69, 0x0B,
            ],
        )?,
        exports(&[
            ("store", 0, 0),
            ("replace", 0, 1),
            ("n", 3, 0),
            ("copy", 3, 1),
            ("num", 3, 2),
            ("slot", 3, 3),
        ])?,
        code(&[
            &[
                0x00, 0x1F, 0x03, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x24, 0x03, 0x23,
                0x02, 0x0b,
            ],
            &[
                0x00, 0x1F, 0x03, 0x01, 0x03, 0x00, 0x41, 0x09, 0x08, 0x00, 0x0B, 0x24, 0x03, 0x23,
                0x02, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.global("n")?, Value::ExnRef(None));
    assert_eq!(instance.global("copy")?, Value::ExnRef(None));
    assert_eq!(instance.global("num")?, Value::I32(5));
    assert_eq!(instance.global("slot")?, Value::ExnRef(None));
    assert_eq!(only_i32(instance.invoke("store", &[])?)?, 5);
    let first = exn_id(instance.global("slot")?)?;
    assert_eq!(instance.exception(first)?, (0, &[Value::I32(7)][..]));
    assert_eq!(instance.global("num")?, Value::I32(5));
    assert_eq!(only_i32(instance.invoke("replace", &[])?)?, 5);
    let second = exn_id(instance.global("slot")?)?;
    assert_ne!(first, second);
    assert_eq!(instance.exception(second)?, (0, &[Value::I32(9)][..]));
    assert_eq!(instance.exception(first)?, (0, &[Value::I32(7)][..]));
    assert_eq!(instance.global("num")?, Value::I32(5));
    assert_eq!(instance.global("n")?, Value::ExnRef(None));

    let imported = module_bytes(&[
        section(2, &[1, 1, b'e', 1, b'g', 0x03, 0x69, 0x00])?,
        section(6, &[1, 0x69, 0x00, 0x23, 0x00, 0x0B])?,
        exports(&[("copy", 3, 1)])?,
    ]);
    let module = Module::parse(&imported)?;
    let live = Instance::instantiate(&module, vec![ImportValue::Global(Value::ExnRef(None))])?;
    assert_eq!(live.global("copy")?, Value::ExnRef(None));
    assert!(matches!(
        Instance::instantiate(&module, vec![ImportValue::Global(Value::FuncRef(None))]),
        Err(Error::Link {
            detail: "global import"
        })
    ));
    assert!(matches!(
        Instance::instantiate(&module, vec![ImportValue::Global(Value::I32(0))]),
        Err(Error::Link {
            detail: "global import"
        })
    ));

    let nonnull = module_bytes(&[section(6, &[1, 0x64, 0x69, 0x00, 0xD0, 0x69, 0x0B])?]);
    assert!(matches!(
        Module::parse(&nonnull),
        Err(Error::Unsupported {
            detail: "non-integer global"
        })
    ));
    let immutable = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x69, 0x00, 0xD0, 0x69, 0x0B])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xD0, 0x69, 0x24, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&immutable),
        Err(Error::Invalid {
            detail: "immutable global"
        })
    ));
    let numeric = module_bytes(&[section(6, &[1, 0x69, 0x00, 0x41, 0x00, 0x0B])?]);
    assert!(matches!(
        Module::parse(&numeric),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let funcref = module_bytes(&[section(6, &[1, 0x69, 0x00, 0xD0, 0x70, 0x0B])?]);
    assert!(matches!(
        Module::parse(&funcref),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let from_func = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x69, 0x00, 0xD2, 0x00, 0x0B])?,
    ]);
    assert!(matches!(
        Module::parse(&from_func),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let from_funcref = module_bytes(&[section(
        6,
        &[
            2, 0x70, 0x00, 0xD0, 0x70, 0x0B, 0x69, 0x00, 0x23, 0x00, 0x0B,
        ],
    )?]);
    assert!(matches!(
        Module::parse(&from_funcref),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let mutable_src = module_bytes(&[section(
        6,
        &[
            2, 0x69, 0x01, 0xD0, 0x69, 0x0B, 0x69, 0x00, 0x23, 0x00, 0x0B,
        ],
    )?]);
    assert!(matches!(
        Module::parse(&mutable_src),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let set_func = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(6, &[1, 0x69, 0x01, 0xD0, 0x69, 0x0B])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[0x00, 0xD0, 0x70, 0x24, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&set_func),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn exnref_null_tests_follow_the_reference() -> Result<(), Error> {
    // `brlive` null-tests the caught exnref after `br_on_null` and drops that
    // i32. The block result stays the i32 under the reference.
    let bytes = module_bytes(&[
        section(
            1,
            &[
                4, 0x60, 1, 0x7f, 0, 0x60, 0, 1, 0x7f, 0x60, 0, 1, 0x64, 0x69, 0x60, 0, 2, 0x7f,
                0x64, 0x69,
            ],
        )?,
        func_section(&[1, 1, 1, 1, 1, 1, 1, 1])?,
        section(13, &[1, 0x00, 0])?,
        section(6, &[1, 0x69, 0x01, 0xD0, 0x69, 0x0B])?,
        exports(&[
            ("isnull", 0, 0),
            ("live", 0, 1),
            ("aslive", 0, 2),
            ("astrap", 0, 3),
            ("brnull", 0, 4),
            ("brlive", 0, 5),
            ("brnn", 0, 6),
            ("brfall", 0, 7),
            ("slot", 3, 0),
        ])?,
        code(&[
            &[0x00, 0xD0, 0x69, 0xD1, 0x0b],
            &[
                0x00, 0x1F, 0x02, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0xD1, 0x0b,
            ],
            &[
                0x00, 0x1F, 0x02, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0xD4, 0xD1, 0x0b,
            ],
            &[0x00, 0xD0, 0x69, 0xD4, 0x1A, 0x41, 0x01, 0x0b],
            &[
                0x00, 0x02, 0x7f, 0x41, 0x07, 0xD0, 0x69, 0xD5, 0x00, 0x1A, 0x1A, 0x41, 0x01, 0x0b,
                0x0b,
            ],
            &[
                0x00, 0x02, 0x7f, 0x41, 0x09, 0x1F, 0x02, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00,
                0x0B, 0xD5, 0x00, 0xD1, 0x1A, 0x0b, 0x0b,
            ],
            &[
                0x00, 0x02, 0x03, 0x41, 0x04, 0x1F, 0x02, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00,
                0x0B, 0xD6, 0x00, 0x1A, 0x41, 0x01, 0xD0, 0x69, 0xD4, 0x0b, 0x24, 0x00, 0x0b,
            ],
            &[
                0x00, 0x02, 0x03, 0x41, 0x04, 0xD0, 0x69, 0xD6, 0x00, 0x1A, 0x41, 0x03, 0x0F, 0x0b,
                0x1A, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("isnull", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("live", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("aslive", &[])?)?, 0);
    expect_trap(instance.invoke("astrap", &[]), Trap::NullReference)?;
    assert_eq!(only_i32(instance.invoke("brnull", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("brlive", &[])?)?, 9);
    assert_eq!(only_i32(instance.invoke("brnn", &[])?)?, 4);
    let branched = exn_id(instance.global("slot")?)?;
    assert_eq!(instance.exception(branched)?, (0, &[Value::I32(7)][..]));
    assert_eq!(only_i32(instance.invoke("brfall", &[])?)?, 3);
    assert_eq!(exn_id(instance.global("slot")?)?, branched);

    let func_on_exn = module_bytes(&[
        section(1, &[2, 0x60, 0, 0, 0x60, 0, 1, 0x64, 0x69])?,
        func_section(&[0])?,
        code(&[&[0x00, 0x02, 0x01, 0xD0, 0x70, 0xD6, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&func_on_exn),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let exn_on_func = module_bytes(&[
        section(1, &[2, 0x60, 0, 0, 0x60, 0, 1, 0x64, 0x70])?,
        func_section(&[0])?,
        code(&[&[0x00, 0x02, 0x01, 0xD0, 0x69, 0xD6, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&exn_on_func),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn exnref_param_and_result_round_trip() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(
            1,
            &[
                7, 0x60, 2, 0x7f, 0x69, 1, 0x7f, 0x60, 1, 0x69, 1, 0x69, 0x60, 1, 0x64, 0x69, 1,
                0x7f, 0x60, 0, 1, 0x64, 0x69, 0x60, 1, 0x7f, 0, 0x60, 0, 1, 0x7f, 0x60, 0, 1, 0x69,
            ],
        )?,
        func_section(&[0, 1, 2, 3, 5, 5, 5, 5, 5, 5, 6])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        section(5, &[1, 0x00, 1])?,
        section(13, &[1, 0x00, 4])?,
        section(6, &[1, 0x69, 0x01, 0xD0, 0x69, 0x0B])?,
        exports(&[
            ("sum", 0, 0),
            ("take", 0, 2),
            ("make", 0, 3),
            ("nullish", 0, 4),
            ("live", 0, 5),
            ("byref", 0, 6),
            ("indirect", 0, 7),
            ("tail", 0, 8),
            ("pass", 0, 9),
            ("round", 0, 10),
            ("mem", 2, 0),
            ("slot", 3, 0),
        ])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0])?,
        code(&[
            &[
                0x00, 0x41, 0x00, 0x20, 0x00, 0x36, 0x02, 0x00, 0x20, 0x01, 0x24, 0x00, 0x20, 0x00,
                0x0b,
            ],
            &[0x00, 0x20, 0x00, 0x0b],
            &[0x00, 0x20, 0x00, 0xD1, 0x0b],
            &[
                0x00, 0x1F, 0x03, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x0b,
            ],
            &[0x00, 0x41, 0x05, 0xD0, 0x69, 0x10, 0x00, 0x0b],
            &[
                0x00, 0x41, 0x05, 0x1F, 0x03, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x10,
                0x00, 0x0b,
            ],
            &[0x00, 0x41, 0x05, 0xD0, 0x69, 0xD2, 0x00, 0x14, 0x00, 0x0b],
            &[
                0x00, 0x41, 0x05, 0xD0, 0x69, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b,
            ],
            &[
                0x00, 0x41, 0x05, 0xD0, 0x69, 0x12, 0x00, 0x41, 0x00, 0x41, 0x63, 0x36, 0x02, 0x00,
                0x41, 0x01, 0x0b,
            ],
            &[
                0x00, 0x1F, 0x03, 0x01, 0x03, 0x00, 0x41, 0x09, 0x08, 0x00, 0x0B, 0x10, 0x02, 0x0b,
            ],
            &[
                0x00, 0x1F, 0x03, 0x01, 0x03, 0x00, 0x41, 0x07, 0x08, 0x00, 0x0B, 0x10, 0x01, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(
        only_i32(instance.invoke("sum", &[i32(5), Value::ExnRef(None)])?)?,
        5
    );
    assert_eq!(mem_i32(instance.memory("mem")?)?, 5);
    assert_eq!(instance.global("slot")?, Value::ExnRef(None));
    assert_eq!(only_i32(instance.invoke("nullish", &[])?)?, 5);
    assert_eq!(only_i32(instance.invoke("live", &[])?)?, 5);
    let live = exn_id(instance.global("slot")?)?;
    assert_eq!(instance.exception(live)?, (0, &[Value::I32(7)][..]));
    assert_eq!(mem_i32(instance.memory("mem")?)?, 5);
    assert_eq!(only_i32(instance.invoke("byref", &[])?)?, 5);
    assert_eq!(instance.global("slot")?, Value::ExnRef(None));
    assert_eq!(only_i32(instance.invoke("indirect", &[])?)?, 5);
    assert_eq!(only_i32(instance.invoke("tail", &[])?)?, 5);
    assert_eq!(mem_i32(instance.memory("mem")?)?, 5);
    assert_eq!(instance.global("slot")?, Value::ExnRef(None));
    assert_eq!(instance.exception(live)?, (0, &[Value::I32(7)][..]));
    assert_eq!(only_i32(instance.invoke("pass", &[])?)?, 0);
    let made = exn_id(
        instance
            .invoke("make", &[])?
            .pop()
            .ok_or(Error::broken("exception"))?,
    )?;
    assert_eq!(instance.exception(made)?, (0, &[Value::I32(7)][..]));
    let rounded = exn_id(
        instance
            .invoke("round", &[])?
            .pop()
            .ok_or(Error::broken("exception"))?,
    )?;
    assert_eq!(instance.exception(rounded)?, (0, &[Value::I32(7)][..]));
    assert!(matches!(
        instance.invoke("take", &[Value::ExnRef(None)]),
        Err(Error::Invalid {
            detail: "argument type"
        })
    ));
    assert!(matches!(
        instance.invoke("sum", &[i32(5), Value::FuncRef(None)]),
        Err(Error::Invalid {
            detail: "argument type"
        })
    ));

    let null_param = module_bytes(&[
        section(1, &[2, 0x60, 0, 0, 0x60, 1, 0x64, 0x69, 1, 0x7f])?,
        func_section(&[1, 0])?,
        code(&[
            &[0x00, 0x20, 0x00, 0xD1, 0x0b],
            &[0x00, 0xD0, 0x69, 0x10, 0x00, 0x0b],
        ])?,
    ]);
    assert!(matches!(
        Module::parse(&null_param),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let null_result = single(
        &[1, 0x60, 0, 1, 0x64, 0x69],
        "run",
        &[0x00, 0xD0, 0x69, 0x0b],
    )?;
    assert!(matches!(
        Module::parse(&null_result),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    let exn_as_func = module_bytes(&[
        section(1, &[1, 0x60, 2, 0x7f, 0x69, 1, 0x7f])?,
        func_section(&[0])?,
        code(&[&[0x00, 0x41, 0x05, 0xD0, 0x69, 0xD0, 0x69, 0x14, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&exn_as_func),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn multiple_tables_keep_slots_and_limits_separate() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(
            1,
            &[
                4, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 0, 0x60, 3, 0x7f, 0x7f, 0x7f,
                0,
            ],
        )?,
        func_section(&[0, 0, 1, 1, 1, 2, 0, 0, 0, 0, 2, 3, 3, 2])?,
        section(4, &[2, 0x70, 1, 2, 2, 0x70, 1, 3, 4])?,
        exports(&[
            ("a", 1, 0),
            ("b", 1, 1),
            ("call_a", 0, 2),
            ("call_b", 0, 3),
            ("tail_b", 0, 4),
            ("set_b", 0, 5),
            ("get_b", 0, 6),
            ("grow_b", 0, 7),
            ("size_a", 0, 8),
            ("size_b", 0, 9),
            ("fill_b", 0, 10),
            ("copy_to_a", 0, 11),
            ("copy_to_b", 0, 12),
            ("init_b", 0, 13),
        ])?,
        section(
            9,
            &[
                3, 0x02, 0, 0x41, 0, 0x0b, 0, 1, 0, 0x06, 1, 0x41, 0, 0x0b, 0x70, 3, 0xD2, 1, 0x0b,
                0xD0, 0x70, 0x0b, 0xD2, 5, 0x0b, 0x01, 0, 2, 0, 1,
            ],
        )?,
        code(&[
            &[0, 0x41, 7, 0x0b],
            &[0, 0x41, 9, 0x0b],
            &[0, 0x20, 0, 0x11, 0, 0, 0x0b],
            &[0, 0x20, 0, 0x11, 0, 1, 0x0b],
            &[0, 0x20, 0, 0x13, 0, 1, 0x00, 0x0b],
            &[0, 0x41, 1, 0xD2, 0, 0x26, 1, 0x0b],
            &[0, 0x41, 1, 0x25, 1, 0x14, 0, 0x0b],
            &[0, 0xD0, 0x70, 0x41, 1, 0xFC, 0x0F, 1, 0x0b],
            &[0, 0xFC, 0x10, 0, 0x0b],
            &[0, 0xFC, 0x10, 1, 0x0b],
            &[0, 0x41, 0, 0xD0, 0x70, 0x41, 2, 0xFC, 0x11, 1, 0x0b],
            &[0, 0x20, 0, 0x20, 1, 0x20, 2, 0xFC, 0x0E, 0, 1, 0x0b],
            &[0, 0x20, 0, 0x20, 1, 0x20, 2, 0xFC, 0x0E, 1, 0, 0x0b],
            &[0, 0x41, 0, 0x41, 0, 0x41, 2, 0xFC, 0x0C, 2, 1, 0x0b],
        ])?,
    ]);
    let module = Module::parse(&bytes)?;
    let mut instance = Instance::instantiate(&module, Vec::new())?;
    assert_eq!(instance.table("a")?, &[Some(0), None]);
    assert_eq!(instance.table("b")?, &[Some(1), None, Some(5)]);
    assert_eq!(only_i32(instance.invoke("call_a", &[i32(0)])?)?, 7);
    assert_eq!(only_i32(instance.invoke("call_b", &[i32(0)])?)?, 9);
    assert_eq!(only_i32(instance.invoke("tail_b", &[i32(0)])?)?, 9);
    expect_trap(
        instance.invoke("call_b", &[i32(1)]),
        Trap::UninitializedElement,
    )?;
    expect_trap(
        instance.invoke("tail_b", &[i32(2)]),
        Trap::IndirectCallTypeMismatch,
    )?;
    expect_trap(
        instance.invoke("call_b", &[i32(-1)]),
        Trap::OutOfBoundsTable,
    )?;
    instance.invoke("set_b", &[])?;
    assert_eq!(only_i32(instance.invoke("get_b", &[])?)?, 7);
    assert_eq!(instance.table("a")?, &[Some(0), None]);
    assert_eq!(only_i32(instance.invoke("grow_b", &[])?)?, 3);
    assert_eq!(only_i32(instance.invoke("grow_b", &[])?)?, u32::MAX);
    assert_eq!(only_i32(instance.invoke("size_a", &[])?)?, 2);
    assert_eq!(only_i32(instance.invoke("size_b", &[])?)?, 4);
    instance.invoke("copy_to_a", &[i32(0), i32(0), i32(2)])?;
    assert_eq!(instance.table("a")?, &[Some(1), Some(0)]);
    instance.invoke("fill_b", &[])?;
    assert_eq!(instance.table("b")?, &[None, None, Some(5), None]);
    instance.invoke("copy_to_b", &[i32(1), i32(0), i32(2)])?;
    assert_eq!(instance.table("b")?, &[None, Some(1), Some(0), None]);
    instance.invoke("init_b", &[])?;
    assert_eq!(instance.table("b")?, &[Some(0), Some(1), Some(0), None]);
    // Invalid source and destination ranges must leave both tables untouched.
    for args in [[1, 0, 2], [0, 3, 2], [0, -1, 1], [3, 0, 0], [0, 5, 0]] {
        expect_trap(
            instance.invoke("copy_to_a", &args.map(i32)),
            Trap::OutOfBoundsTable,
        )?;
        assert_eq!(instance.table("a")?, &[Some(1), Some(0)]);
        assert_eq!(instance.table("b")?, &[Some(0), Some(1), Some(0), None]);
    }
    instance.invoke("copy_to_a", &[i32(2), i32(4), i32(0)])?;
    instance.invoke("copy_to_b", &[i32(0), i32(1), i32(1)])?;
    assert_eq!(instance.table("b")?, &[Some(0), Some(1), Some(0), None]);
    instance.invoke("copy_to_a", &[i32(1), i32(3), i32(1)])?;
    assert_eq!(instance.table("a")?, &[Some(1), None]);
    let fresh = Instance::instantiate(&module, Vec::new())?;
    assert_eq!(fresh.table("a")?, &[Some(0), None]);
    assert_eq!(fresh.table("b")?, &[Some(1), None, Some(5)]);
    Ok(())
}

#[test]
fn multiple_table_imports_precede_defined_tables() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        section(
            2,
            &[
                2, 1, b'e', 1, b'a', 1, 0x70, 1, 1, 3, 1, b'e', 1, b'b', 1, 0x70, 1, 2, 5,
            ],
        )?,
        func_section(&[0, 0, 0, 0, 0])?,
        section(4, &[1, 0x70, 1, 1, 1])?,
        exports(&[
            ("a", 1, 0),
            ("b", 1, 1),
            ("c", 1, 2),
            ("call", 0, 2),
            ("grow_b", 0, 3),
            ("grow_c", 0, 4),
        ])?,
        section(9, &[1, 2, 2, 0x41, 0, 0x0b, 0, 1, 0])?,
        code(&[
            &[0, 0x41, 7, 0x0b],
            &[0, 0x41, 9, 0x0b],
            &[0, 0x41, 0, 0x11, 0, 1, 0x0b],
            &[0, 0xD0, 0x70, 0x41, 1, 0xFC, 0x0F, 1, 0x0b],
            &[0, 0xD0, 0x70, 0x41, 1, 0xFC, 0x0F, 2, 0x0b],
        ])?,
    ]);
    let module = Module::parse(&bytes)?;
    let mut instance = Instance::instantiate(
        &module,
        vec![
            ImportValue::Table {
                slots: vec![Some(0)],
                maximum: Some(1),
            },
            ImportValue::Table {
                slots: vec![Some(1), None],
                maximum: Some(3),
            },
        ],
    )?;
    assert_eq!(instance.table("a")?, &[Some(0)]);
    assert_eq!(instance.table("b")?, &[Some(1), None]);
    assert_eq!(instance.table("c")?, &[Some(0)]);
    assert_eq!(only_i32(instance.invoke("call", &[])?)?, 9);
    assert_eq!(only_i32(instance.invoke("grow_b", &[])?)?, 2);
    assert_eq!(only_i32(instance.invoke("grow_b", &[])?)?, u32::MAX);
    assert_eq!(only_i32(instance.invoke("grow_c", &[])?)?, u32::MAX);
    assert_eq!(instance.table("a")?, &[Some(0)]);
    assert_eq!(instance.table("b")?, &[Some(1), None, None]);
    assert_eq!(instance.table("c")?, &[Some(0)]);
    assert!(matches!(
        Instance::instantiate(
            &module,
            vec![
                ImportValue::Table {
                    slots: vec![None],
                    maximum: Some(1)
                },
                ImportValue::Table {
                    slots: vec![None],
                    maximum: Some(3)
                },
            ]
        ),
        Err(Error::Link {
            detail: "table import"
        })
    ));
    Ok(())
}

#[test]
fn multiple_tables_reject_missing_indices() -> Result<(), Error> {
    for instruction in [
        &[0x11, 0, 2][..],
        &[0x13, 0, 2],
        &[0x25, 2],
        &[0x26, 2],
        &[0xFC, 0x0C, 0, 2],
        &[0xFC, 0x0E, 2, 0],
        &[0xFC, 0x0E, 0, 2],
        &[0xFC, 0x0F, 2],
        &[0xFC, 0x10, 2],
        &[0xFC, 0x11, 2],
    ] {
        let mut body = vec![0, 0x00];
        body.extend(instruction);
        body.push(0x0b);
        let bytes = module_bytes(&[
            section(1, &[1, 0x60, 0, 0])?,
            func_section(&[0])?,
            section(4, &[2, 0x70, 0, 1, 0x70, 0, 1])?,
            code(&[&body])?,
        ]);
        assert!(matches!(
            Module::parse(&bytes),
            Err(Error::Invalid {
                detail: "table index"
            })
        ));
    }
    for segment in [
        &[1, 2, 2, 0x41, 0, 0x0b, 0, 0][..],
        &[1, 6, 2, 0x41, 0, 0x0b, 0x70, 0],
    ] {
        let bytes = module_bytes(&[
            section(4, &[2, 0x70, 0, 1, 0x70, 0, 1])?,
            section(9, segment)?,
        ]);
        assert!(matches!(
            Module::parse(&bytes),
            Err(Error::Invalid {
                detail: "table index"
            })
        ));
    }
    Ok(())
}

#[test]
fn externref_round_trips_through_host_calls_and_guest_storage() -> Result<(), Error> {
    // Type 0 carries a nullable host reference. The identity function is imported.
    let bytes = module_bytes(&[
        section(
            1,
            &[
                4, 0x60, 1, 0x6f, 1, 0x6f, 0x60, 0, 1, 0x6f, 0x60, 1, 0x6f, 1, 0x7f, 0x60, 1, 0x6f,
                1, 0x64, 0x6f,
            ],
        )?,
        section(
            2,
            &[2, 1, b'e', 1, b'f', 0, 0, 1, b'e', 1, b'g', 3, 0x6f, 0],
        )?,
        func_section(&[0, 1, 1, 2, 3, 0, 0])?,
        section(6, &[2, 0x6f, 1, 0xD0, 0x6f, 0x0b, 0x6f, 0, 0x23, 0, 0x0b])?,
        exports(&[
            ("store", 0, 1),
            ("local_default", 0, 2),
            ("literal", 0, 3),
            ("is_null", 0, 4),
            ("non_null", 0, 5),
            ("select", 0, 6),
            ("branch", 0, 7),
            ("slot", 3, 1),
            ("copy", 3, 2),
        ])?,
        code(&[
            &[
                1, 1, 0x6f, 0x20, 0, 0x10, 0, 0x22, 1, 0x24, 1, 0x20, 1, 0x0b,
            ],
            &[1, 1, 0x6f, 0x20, 0, 0x0b],
            &[0, 0xD0, 0x6f, 0x0b],
            &[0, 0x20, 0, 0xD1, 0x0b],
            &[0, 0x20, 0, 0xD4, 0x0b],
            &[0, 0xD0, 0x6f, 0x20, 0, 0x41, 0, 0x1C, 1, 0x6f, 0x0b],
            &[
                0, 0x02, 0x64, 0x6f, 0x20, 0, 0xD6, 0, 0x23, 2, 0xD4, 0x0b, 0x0b,
            ],
        ])?,
    ]);
    let token = Value::ExternRef(Some(u64::MAX));
    let other = Value::ExternRef(Some(0));
    let null = Value::ExternRef(None);
    let mut instance = Instance::instantiate(
        &Module::parse(&bytes)?,
        vec![
            ImportValue::Func(Box::new(|values| Ok(values.to_vec()))),
            ImportValue::Global(token),
        ],
    )?;
    assert_eq!(instance.global("slot")?, null);
    assert_eq!(instance.global("copy")?, token);
    assert_eq!(instance.invoke("local_default", &[])?, [null]);
    assert_eq!(instance.invoke("literal", &[])?, [null]);
    assert_eq!(instance.invoke("store", &[token])?, [token]);
    assert_eq!(instance.global("slot")?, token);
    assert_eq!(instance.invoke("store", &[other])?, [other]);
    assert_eq!(instance.global("slot")?, other);
    assert_eq!(instance.invoke("is_null", &[token])?, [i32(0)]);
    assert_eq!(instance.invoke("is_null", &[null])?, [i32(1)]);
    assert_eq!(instance.invoke("non_null", &[other])?, [other]);
    expect_trap(instance.invoke("non_null", &[null]), Trap::NullReference)?;
    assert_eq!(instance.invoke("select", &[other])?, [other]);
    assert_eq!(instance.invoke("branch", &[other])?, [other]);
    assert_eq!(instance.invoke("branch", &[null])?, [token]);
    assert!(instance.invoke("store", &[Value::FuncRef(None)]).is_err());
    assert_eq!(instance.global("slot")?, other);
    Ok(())
}

#[test]
fn nonnull_external_global_requires_a_host_identity() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(2, &[1, 1, b'e', 1, b'g', 3, 0x64, 0x6f, 0])?,
        section(6, &[1, 0x64, 0x6f, 0, 0x23, 0, 0x0b])?,
        exports(&[("copy", 3, 1)])?,
    ]);
    let module = Module::parse(&bytes)?;
    let identity = Value::ExternRef(Some(42));
    let instance = Instance::instantiate(&module, vec![ImportValue::Global(identity)])?;
    assert_eq!(instance.global("copy")?, identity);
    for wrong in [Value::ExternRef(None), Value::FuncRef(Some(42))] {
        assert!(matches!(
            Instance::instantiate(&module, vec![ImportValue::Global(wrong)]),
            Err(Error::Link {
                detail: "global import"
            })
        ));
    }
    Ok(())
}

#[test]
fn funcref_and_externref_tables_keep_separate_slots() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 0, 0x60, 1, 0x6f, 0])?,
        func_section(&[0, 0, 1])?,
        section(4, &[2, 0x70, 0x00, 1, 0x6f, 0x00, 1])?,
        exports(&[
            ("funcs", 1, 0),
            ("hosts", 1, 1),
            ("set_func", 0, 1),
            ("set_host", 0, 2),
        ])?,
        code(&[
            &[0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0xD2, 0x00, 0x26, 0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0x20, 0x00, 0x26, 0x01, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.table("funcs")?, &[None]);
    assert_eq!(instance.extern_table("hosts")?, &[None]);
    assert!(matches!(
        instance.table("hosts"),
        Err(Error::Invalid {
            detail: "table export"
        })
    ));
    assert!(matches!(
        instance.extern_table("funcs"),
        Err(Error::Invalid {
            detail: "table export"
        })
    ));
    instance.invoke("set_func", &[])?;
    assert_eq!(instance.table("funcs")?, &[Some(0)]);
    assert_eq!(instance.extern_table("hosts")?, &[None]);
    instance.invoke("set_host", &[Value::ExternRef(Some(42))])?;
    assert_eq!(instance.table("funcs")?, &[Some(0)]);
    assert_eq!(instance.extern_table("hosts")?, &[Some(42)]);
    Ok(())
}

#[test]
fn externref_table_get_set_grow_fill_and_copy() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(
            1,
            &[
                7, 0x60, 2, 0x7f, 0x6f, 0, 0x60, 1, 0x7f, 1, 0x6f, 0x60, 2, 0x6f, 0x7f, 1, 0x7f,
                0x60, 3, 0x7f, 0x6f, 0x7f, 0, 0x60, 3, 0x7f, 0x7f, 0x7f, 0, 0x60, 0, 1, 0x7f, 0x60,
                1, 0x7f, 0,
            ],
        )?,
        func_section(&[0, 1, 2, 3, 4, 5, 6])?,
        section(4, &[1, 0x6F, 0x00, 4])?,
        exports(&[
            ("t", 1, 0),
            ("set", 0, 0),
            ("get", 0, 1),
            ("grow", 0, 2),
            ("fill", 0, 3),
            ("copy", 0, 4),
            ("size", 0, 5),
            ("setnull", 0, 6),
        ])?,
        code(&[
            &[0x00, 0x20, 0x00, 0x20, 0x01, 0x26, 0x00, 0x0b],
            &[0x00, 0x20, 0x00, 0x25, 0x00, 0x0b],
            &[0x00, 0x20, 0x00, 0x20, 0x01, 0xFC, 0x0F, 0x00, 0x0b],
            &[
                0x00, 0x20, 0x00, 0x20, 0x01, 0x20, 0x02, 0xFC, 0x11, 0x00, 0x0b,
            ],
            &[
                0x00, 0x20, 0x00, 0x20, 0x01, 0x20, 0x02, 0xFC, 0x0E, 0x00, 0x00, 0x0b,
            ],
            &[0x00, 0xFC, 0x10, 0x00, 0x0b],
            &[0x00, 0x20, 0x00, 0xD0, 0x6F, 0x26, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert!(matches!(
        instance.table("t"),
        Err(Error::Invalid {
            detail: "table export"
        })
    ));
    assert_eq!(instance.extern_table("t")?, &[None, None, None, None]);
    let wide = Value::ExternRef(Some(u64::MAX));
    instance.invoke("set", &[i32(0), wide])?;
    assert_eq!(instance.invoke("get", &[i32(0)])?, [wide]);
    assert_eq!(instance.invoke("get", &[i32(1)])?, [Value::ExternRef(None)]);
    instance.invoke("set", &[i32(0), Value::ExternRef(Some(1))])?;
    instance.invoke("set", &[i32(1), Value::ExternRef(Some(2))])?;
    instance.invoke("set", &[i32(2), Value::ExternRef(Some(3))])?;
    assert_eq!(
        instance.extern_table("t")?,
        &[Some(1), Some(2), Some(3), None]
    );
    instance.invoke("copy", &[i32(0), i32(1), i32(2)])?;
    assert_eq!(
        instance.extern_table("t")?,
        &[Some(2), Some(3), Some(3), None]
    );
    instance.invoke("set", &[i32(0), Value::ExternRef(Some(1))])?;
    instance.invoke("set", &[i32(1), Value::ExternRef(Some(2))])?;
    instance.invoke("setnull", &[i32(2)])?;
    assert_eq!(instance.extern_table("t")?, &[Some(1), Some(2), None, None]);
    instance.invoke("copy", &[i32(1), i32(0), i32(2)])?;
    assert_eq!(
        instance.extern_table("t")?,
        &[Some(1), Some(1), Some(2), None]
    );
    instance.invoke("setnull", &[i32(0)])?;
    assert_eq!(instance.invoke("get", &[i32(0)])?, [Value::ExternRef(None)]);
    instance.invoke("set", &[i32(0), Value::ExternRef(Some(1))])?;
    instance.invoke("fill", &[i32(0), Value::ExternRef(None), i32(2)])?;
    assert_eq!(instance.extern_table("t")?, &[None, None, Some(2), None]);
    instance.invoke("fill", &[i32(0), Value::ExternRef(Some(9)), i32(1)])?;
    assert_eq!(instance.extern_table("t")?, &[Some(9), None, Some(2), None]);
    assert_eq!(
        only_i32(instance.invoke("grow", &[Value::ExternRef(Some(1)), i32(1)])?)?,
        4
    );
    assert_eq!(
        instance.extern_table("t")?,
        &[Some(9), None, Some(2), None, Some(1)]
    );
    assert_eq!(only_i32(instance.invoke("size", &[])?)?, 5);
    assert_eq!(
        only_i32(instance.invoke("grow", &[Value::ExternRef(None), i32(1)])?)?,
        5
    );
    assert_eq!(
        instance.extern_table("t")?,
        &[Some(9), None, Some(2), None, Some(1), None]
    );

    let across = module_bytes(&[
        section(1, &[2, 0x60, 1, 0x6f, 0, 0x60, 0, 0])?,
        func_section(&[0, 1])?,
        section(4, &[2, 0x6F, 0x00, 1, 0x6F, 0x00, 1])?,
        exports(&[("a", 1, 0), ("b", 1, 1), ("set", 0, 0), ("copy", 0, 1)])?,
        code(&[
            &[0x00, 0x41, 0x00, 0x20, 0x00, 0x26, 0x00, 0x0b],
            &[
                0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0E, 0x01, 0x00, 0x0b,
            ],
        ])?,
    ]);
    let mut across = instantiate(&across)?;
    across.invoke("set", &[Value::ExternRef(Some(4))])?;
    across.invoke("copy", &[])?;
    assert_eq!(across.extern_table("a")?, &[Some(4)]);
    assert_eq!(across.extern_table("b")?, &[Some(4)]);
    Ok(())
}

#[test]
fn call_indirect_rejects_an_externref_table() -> Result<(), Error> {
    for opcode in [0x11_u8, 0x13] {
        let bytes = module_bytes(&[
            section(1, &[1, 0x60, 0, 0])?,
            func_section(&[0])?,
            section(4, &[1, 0x6F, 0x00, 1])?,
            exports(&[("run", 0, 0)])?,
            code(&[&[0x00, 0x41, 0x00, opcode, 0x00, 0x00, 0x0b]])?,
        ]);
        assert!(matches!(
            Module::parse(&bytes),
            Err(Error::Invalid {
                detail: "type mismatch"
            })
        ));
    }
    Ok(())
}

#[test]
fn imported_externref_table_round_trips_and_grow_stops_at_host_maximum() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 1, 0x7f, 1, 0x6f, 0x60, 0, 1, 0x7f])?,
        section(2, &[1, 1, b'e', 1, b't', 0x01, 0x6F, 0x01, 2, 4])?,
        func_section(&[0, 1, 1])?,
        exports(&[("t", 1, 0), ("get", 0, 0), ("grow1", 0, 1), ("grow2", 0, 2)])?,
        code(&[
            &[0x00, 0x20, 0x00, 0x25, 0x00, 0x0b],
            &[0x00, 0xD0, 0x6F, 0x41, 0x01, 0xFC, 0x0F, 0x00, 0x0b],
            &[0x00, 0xD0, 0x6F, 0x41, 0x02, 0xFC, 0x0F, 0x00, 0x0b],
        ])?,
    ]);
    let module = Module::parse(&bytes)?;
    let mut instance = Instance::instantiate(
        &module,
        vec![ImportValue::ExternTable {
            slots: vec![Some(u64::MAX), None],
            maximum: Some(3),
        }],
    )?;
    assert_eq!(instance.extern_table("t")?, &[Some(u64::MAX), None]);
    assert!(matches!(
        instance.table("t"),
        Err(Error::Invalid {
            detail: "table export"
        })
    ));
    assert_eq!(
        instance.invoke("get", &[i32(0)])?,
        [Value::ExternRef(Some(u64::MAX))]
    );
    assert_eq!(instance.invoke("get", &[i32(1)])?, [Value::ExternRef(None)]);
    assert_eq!(only_i32(instance.invoke("grow1", &[])?)?, 2);
    assert_eq!(instance.extern_table("t")?, &[Some(u64::MAX), None, None]);
    assert_eq!(only_i32(instance.invoke("grow1", &[])?)?, u32::MAX);
    assert_eq!(instance.extern_table("t")?, &[Some(u64::MAX), None, None]);
    let mut fresh = Instance::instantiate(
        &module,
        vec![ImportValue::ExternTable {
            slots: vec![Some(u64::MAX), None],
            maximum: Some(3),
        }],
    )?;
    assert_eq!(only_i32(fresh.invoke("grow2", &[])?)?, u32::MAX);
    assert_eq!(fresh.extern_table("t")?, &[Some(u64::MAX), None]);

    assert!(matches!(
        Instance::instantiate(
            &module,
            vec![ImportValue::Table {
                slots: vec![None, None],
                maximum: Some(3),
            }],
        ),
        Err(Error::Link {
            detail: "import kind"
        })
    ));
    for import in [
        ImportValue::ExternTable {
            slots: vec![Some(1)],
            maximum: Some(3),
        },
        ImportValue::ExternTable {
            slots: vec![Some(1), None],
            maximum: None,
        },
        ImportValue::ExternTable {
            slots: vec![Some(1), None],
            maximum: Some(5),
        },
        ImportValue::ExternTable {
            slots: vec![Some(1), None],
            maximum: Some(1),
        },
    ] {
        assert!(matches!(
            Instance::instantiate(&module, vec![import]),
            Err(Error::Link {
                detail: "table import"
            })
        ));
    }

    let funcref = Module::parse(&module_bytes(&[section(
        2,
        &[1, 1, b'e', 1, b't', 0x01, 0x70, 0x00, 0],
    )?]))?;
    assert!(matches!(
        Instance::instantiate(
            &funcref,
            vec![ImportValue::ExternTable {
                slots: Vec::new(),
                maximum: None,
            }],
        ),
        Err(Error::Link {
            detail: "import kind"
        })
    ));
    Ok(())
}

#[test]
fn table_copy_between_funcref_and_externref_is_rejected() -> Result<(), Error> {
    for (dst, src) in [(0_u8, 1_u8), (1, 0)] {
        let bytes = module_bytes(&[
            section(1, &[1, 0x60, 0, 0])?,
            func_section(&[0])?,
            section(4, &[2, 0x70, 0x00, 1, 0x6F, 0x00, 1])?,
            exports(&[("run", 0, 0)])?,
            code(&[&[
                0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0E, dst, src, 0x0b,
            ]])?,
        ]);
        assert!(matches!(
            Module::parse(&bytes),
            Err(Error::Invalid {
                detail: "type mismatch"
            })
        ));
    }
    let same = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[2, 0x6F, 0x00, 1, 0x6F, 0x00, 1])?,
        exports(&[("run", 0, 0)])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0E, 0x00, 0x01, 0x0b,
        ]])?,
    ]);
    assert!(Module::parse(&same).is_ok());
    Ok(())
}

#[test]
fn active_externref_element_writes_null_and_rejects_ref_func() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(
            2,
            &[
                2, 1, b'e', 1, b't', 0x01, 0x6F, 0x00, 2, 1, b'e', 1, b'g', 0x03, 0x6F, 0x00,
            ],
        )?,
        exports(&[("t", 1, 0)])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x6F, 2, 0xD0, 0x6F, 0x0b, 0x23, 0x00, 0x0b,
            ],
        )?,
    ]);
    let instance = Instance::instantiate(
        &Module::parse(&bytes)?,
        vec![
            ImportValue::ExternTable {
                slots: vec![Some(11), Some(12)],
                maximum: None,
            },
            ImportValue::Global(Value::ExternRef(Some(7))),
        ],
    )?;
    assert_eq!(instance.extern_table("t")?, &[None, Some(7)]);

    let ref_func = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x6F, 0x00, 1])?,
        section(
            9,
            &[1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x6F, 1, 0xD2, 0x00, 0x0b],
        )?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&ref_func),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));

    let active_mismatches: [&[u8]; 4] = [
        &[1, 0x00, 0x41, 0x00, 0x0b, 1, 0],
        &[1, 0x02, 0x00, 0x41, 0x00, 0x0b, 0x00, 1, 0],
        &[1, 0x04, 0x41, 0x00, 0x0b, 1, 0xD2, 0x00, 0x0b],
        &[1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x70, 1, 0xD2, 0x00, 0x0b],
    ];
    for element in active_mismatches {
        let bytes = module_bytes(&[
            section(1, &[1, 0x60, 0, 0])?,
            func_section(&[0])?,
            section(4, &[1, 0x6F, 0x00, 1])?,
            section(9, element)?,
            code(&[&[0x00, 0x0b]])?,
        ]);
        assert!(matches!(
            Module::parse(&bytes),
            Err(Error::Invalid {
                detail: "type mismatch"
            })
        ));
    }
    let extern_on_funcref = module_bytes(&[
        section(4, &[1, 0x70, 0x00, 1])?,
        section(
            9,
            &[1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x6F, 1, 0xD0, 0x6F, 0x0b],
        )?,
    ]);
    assert!(matches!(
        Module::parse(&extern_on_funcref),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));

    let passive = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        section(2, &[1, 1, b'e', 1, b'g', 0x03, 0x6F, 0x00])?,
        func_section(&[0])?,
        section(4, &[1, 0x6F, 0x00, 1])?,
        exports(&[("t", 1, 0), ("init", 0, 0)])?,
        section(9, &[1, 0x05, 0x6F, 1, 0x23, 0x00, 0x0b])?,
        code(&[&[
            0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
        ]])?,
    ]);
    let mut passive = Instance::instantiate(
        &Module::parse(&passive)?,
        vec![ImportValue::Global(Value::ExternRef(Some(7)))],
    )?;
    assert_eq!(passive.extern_table("t")?, &[None]);
    passive.invoke("init", &[])?;
    assert_eq!(passive.extern_table("t")?, &[Some(7)]);

    let init = &[
        0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0C, 0x00, 0x00, 0x0b,
    ];
    let passive_extern_on_funcref = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x70, 0x00, 1])?,
        exports(&[("init", 0, 0)])?,
        section(9, &[1, 0x05, 0x6F, 1, 0xD0, 0x6F, 0x0b])?,
        code(&[init])?,
    ]);
    let passive_funcref_on_extern = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x6F, 0x00, 1])?,
        exports(&[("init", 0, 0)])?,
        section(9, &[1, 0x01, 0x00, 1, 0])?,
        code(&[init])?,
    ]);
    for bytes in [passive_extern_on_funcref, passive_funcref_on_extern] {
        assert!(matches!(
            Module::parse(&bytes),
            Err(Error::Invalid {
                detail: "type mismatch"
            })
        ));
    }
    Ok(())
}

#[test]
fn nonnull_funcref_table_returns_funcs_and_calls_indirect() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(
            1,
            &[3, 0x60, 0, 1, 0x7f, 0x60, 0, 1, 0x64, 0x70, 0x60, 0, 0],
        )?,
        func_section(&[0, 0, 1, 1, 0, 0, 2, 0, 2])?,
        section(4, &[1, 0x64, 0x70, 0x01, 2, 3])?,
        exports(&[
            ("t", 1, 0),
            ("get0", 0, 2),
            ("get1", 0, 3),
            ("call0", 0, 4),
            ("call1", 0, 5),
            ("set", 0, 6),
            ("grow", 0, 7),
            ("fill", 0, 8),
        ])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x64, 0x70, 2, 0xD2, 0x00, 0x0b, 0xD2, 0x01, 0x0b,
            ],
        )?,
        code(&[
            &[0x00, 0x41, 0x07, 0x0b],
            &[0x00, 0x41, 0x09, 0x0b],
            &[0x00, 0x41, 0x00, 0x25, 0x00, 0x0b],
            &[0x00, 0x41, 0x01, 0x25, 0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
            &[0x00, 0x41, 0x01, 0x11, 0x00, 0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0xD2, 0x01, 0xD4, 0x26, 0x00, 0x0b],
            &[
                0x00, 0x41, 0x00, 0x25, 0x00, 0x41, 0x01, 0xFC, 0x0F, 0x00, 0x0b,
            ],
            &[
                0x00, 0x41, 0x01, 0x41, 0x00, 0x25, 0x00, 0x41, 0x01, 0xFC, 0x11, 0x00, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.table("t")?, &[Some(0), Some(1)]);
    assert_eq!(instance.invoke("get0", &[])?, [Value::FuncRef(Some(0))]);
    assert_eq!(instance.invoke("get1", &[])?, [Value::FuncRef(Some(1))]);
    assert_eq!(only_i32(instance.invoke("call0", &[])?)?, 7);
    assert_eq!(only_i32(instance.invoke("call1", &[])?)?, 9);
    instance.invoke("set", &[])?;
    assert_eq!(instance.table("t")?, &[Some(1), Some(1)]);
    assert_eq!(only_i32(instance.invoke("call0", &[])?)?, 9);
    instance.invoke("fill", &[])?;
    assert_eq!(instance.table("t")?, &[Some(1), Some(1)]);
    assert_eq!(only_i32(instance.invoke("grow", &[])?)?, 2);
    assert_eq!(instance.table("t")?, &[Some(1), Some(1), Some(1)]);
    assert_eq!(only_i32(instance.invoke("grow", &[])?)?, u32::MAX);
    assert_eq!(instance.table("t")?, &[Some(1), Some(1), Some(1)]);

    let from_global = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x64, 0x70, 0x00, 2])?,
        section(6, &[1, 0x64, 0x70, 0x00, 0xD2, 0x01, 0x0b])?,
        exports(&[("t", 1, 0)])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x64, 0x70, 2, 0xD2, 0x00, 0x0b, 0x23, 0x00, 0x0b,
            ],
        )?,
        code(&[&[0x00, 0x0b], &[0x00, 0x0b]])?,
    ]);
    let from_global = instantiate(&from_global)?;
    assert_eq!(from_global.table("t")?, &[Some(0), Some(1)]);
    Ok(())
}

#[test]
fn nonnull_funcref_table_rejects_a_partial_initializer() -> Result<(), Error> {
    let hole = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x64, 0x70, 0x00, 2])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x64, 0x70, 1, 0xD2, 0x00, 0x0b,
            ],
        )?,
        code(&[&[0x00, 0x0b], &[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&hole),
        Err(Error::Invalid {
            detail: "uninitialized table"
        })
    ));
    assert!(matches!(
        instantiate(&hole),
        Err(Error::Invalid {
            detail: "uninitialized table"
        })
    ));

    let legacy = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x64, 0x70, 0x00, 2])?,
        section(9, &[1, 0x00, 0x41, 0x00, 0x0b, 2, 0, 1])?,
        code(&[&[0x00, 0x0b], &[0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&legacy),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));

    let shifted = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x64, 0x70, 0x00, 2])?,
        section(6, &[1, 0x7f, 0x00, 0x41, 0x01, 0x0b])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x23, 0x00, 0x0b, 0x64, 0x70, 1, 0xD2, 0x00, 0x0b,
            ],
        )?,
        code(&[&[0x00, 0x0b]])?,
    ]);
    let shifted = Module::parse(&shifted)?;
    assert!(matches!(
        Instance::instantiate(&shifted, Vec::new()),
        Err(Error::Trap(Trap::UninitializedElement))
    ));

    let covered = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x64, 0x70, 0x00, 2])?,
        section(6, &[1, 0x7f, 0x00, 0x41, 0x00, 0x0b])?,
        exports(&[("t", 1, 0)])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x23, 0x00, 0x0b, 0x64, 0x70, 2, 0xD2, 0x00, 0x0b, 0xD2, 0x01, 0x0b,
            ],
        )?,
        code(&[&[0x00, 0x0b], &[0x00, 0x0b]])?,
    ]);
    assert_eq!(instantiate(&covered)?.table("t")?, &[Some(0), Some(1)]);

    let overlap = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x64, 0x70, 0x00, 2])?,
        exports(&[("t", 1, 0)])?,
        section(
            9,
            &[
                2, 0x06, 0x00, 0x41, 0x01, 0x0b, 0x64, 0x70, 1, 0xD2, 0x01, 0x0b, 0x06, 0x00, 0x41,
                0x00, 0x0b, 0x64, 0x70, 1, 0xD2, 0x00, 0x0b,
            ],
        )?,
        code(&[&[0x00, 0x0b], &[0x00, 0x0b]])?,
    ]);
    assert_eq!(instantiate(&overlap)?.table("t")?, &[Some(0), Some(1)]);
    Ok(())
}

#[test]
fn nonnull_table_rejects_a_null_operand() -> Result<(), Error> {
    let init = section(
        9,
        &[
            1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x64, 0x70, 1, 0xD2, 0x00, 0x0b,
        ],
    )?;
    let set_null = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x64, 0x70, 0x00, 1])?,
        init.clone(),
        code(&[
            &[0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0xD0, 0x70, 0x26, 0x00, 0x0b],
        ])?,
    ]);
    let grow_null = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x64, 0x70, 0x00, 1])?,
        init.clone(),
        code(&[
            &[0x00, 0x0b],
            &[0x00, 0xD0, 0x70, 0x41, 0x01, 0xFC, 0x0F, 0x00, 0x0b],
        ])?,
    ]);
    let fill_null = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(4, &[1, 0x64, 0x70, 0x00, 1])?,
        init,
        code(&[
            &[0x00, 0x0b],
            &[
                0x00, 0x41, 0x00, 0xD0, 0x70, 0x41, 0x01, 0xFC, 0x11, 0x00, 0x0b,
            ],
        ])?,
    ]);
    for bytes in [set_null, grow_null, fill_null] {
        assert!(matches!(
            Module::parse(&bytes),
            Err(Error::Invalid {
                detail: "type mismatch"
            })
        ));
        assert!(matches!(
            instantiate(&bytes),
            Err(Error::Invalid {
                detail: "type mismatch"
            })
        ));
    }
    Ok(())
}

#[test]
fn imported_nonnull_funcref_table_rejects_null_and_round_trips() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 0, 0x60, 0, 1, 0x64, 0x70])?,
        section(2, &[1, 1, b'e', 1, b't', 0x01, 0x64, 0x70, 0x00, 2])?,
        func_section(&[0, 0, 1, 1])?,
        exports(&[("t", 1, 0), ("get0", 0, 2), ("get1", 0, 3)])?,
        code(&[
            &[0x00, 0x0b],
            &[0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0x25, 0x00, 0x0b],
            &[0x00, 0x41, 0x01, 0x25, 0x00, 0x0b],
        ])?,
    ]);
    let module = Module::parse(&bytes)?;
    for slots in [
        vec![Some(0), None],
        vec![None, Some(1)],
        vec![Some(0), Some(1), None],
    ] {
        assert!(matches!(
            Instance::instantiate(
                &module,
                vec![ImportValue::Table {
                    slots,
                    maximum: None,
                }],
            ),
            Err(Error::Link {
                detail: "table import"
            })
        ));
    }
    assert!(matches!(
        Instance::instantiate(
            &module,
            vec![ImportValue::Table {
                slots: vec![Some(0)],
                maximum: None,
            }],
        ),
        Err(Error::Link {
            detail: "table import"
        })
    ));
    let mut instance = Instance::instantiate(
        &module,
        vec![ImportValue::Table {
            slots: vec![Some(0), Some(1)],
            maximum: None,
        }],
    )?;
    assert_eq!(instance.table("t")?, &[Some(0), Some(1)]);
    assert_eq!(instance.invoke("get0", &[])?, [Value::FuncRef(Some(0))]);
    assert_eq!(instance.invoke("get1", &[])?, [Value::FuncRef(Some(1))]);
    Ok(())
}

#[test]
fn nonnull_externref_table_reads_an_immutable_global() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x64, 0x6F])?,
        section(2, &[1, 1, b'e', 1, b'g', 0x03, 0x64, 0x6F, 0x00])?,
        func_section(&[0])?,
        section(4, &[1, 0x64, 0x6F, 0x00, 1])?,
        exports(&[("t", 1, 0), ("get", 0, 0)])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x64, 0x6F, 1, 0x23, 0x00, 0x0b,
            ],
        )?,
        code(&[&[0x00, 0x41, 0x00, 0x25, 0x00, 0x0b]])?,
    ]);
    let identity = Value::ExternRef(Some(u64::MAX));
    let mut instance =
        Instance::instantiate(&Module::parse(&bytes)?, vec![ImportValue::Global(identity)])?;
    assert_eq!(instance.extern_table("t")?, &[Some(u64::MAX)]);
    assert_eq!(instance.invoke("get", &[])?, [identity]);

    let null_item = module_bytes(&[
        section(4, &[1, 0x64, 0x6F, 0x00, 1])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x64, 0x6F, 1, 0xD0, 0x6F, 0x0b,
            ],
        )?,
    ]);
    assert!(matches!(
        Module::parse(&null_item),
        Err(Error::Unsupported {
            detail: "constant expression"
        })
    ));
    let from_nullable = module_bytes(&[
        section(6, &[1, 0x6F, 0x00, 0xD0, 0x6F, 0x0b])?,
        section(9, &[1, 0x05, 0x64, 0x6F, 1, 0x23, 0x00, 0x0b])?,
    ]);
    assert!(matches!(
        Module::parse(&from_nullable),
        Err(Error::Invalid {
            detail: "constant global"
        })
    ));
    let declarative_func = module_bytes(&[section(9, &[1, 0x07, 0x64, 0x6F, 0])?]);
    assert!(Module::parse(&declarative_func).is_ok());
    let declarative_extern = module_bytes(&[section(9, &[1, 0x07, 0x63, 0x6F, 0])?]);
    assert!(Module::parse(&declarative_extern).is_ok());

    let indirect = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0])?,
        section(4, &[1, 0x64, 0x6F, 0x00, 0])?,
        code(&[&[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b]])?,
    ]);
    assert!(matches!(
        Module::parse(&indirect),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn ref_null_encoding_keeps_a_nullable_funcref_table() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 1, 0x7f, 0x60, 0, 0])?,
        func_section(&[0, 0, 1])?,
        section(4, &[1, 0x63, 0x70, 0x00, 1])?,
        exports(&[
            ("t", 1, 0),
            ("isnull", 0, 0),
            ("call", 0, 1),
            ("setnull", 0, 2),
        ])?,
        code(&[
            &[0x00, 0x41, 0x00, 0x25, 0x00, 0xD1, 0x0b],
            &[0x00, 0x41, 0x00, 0x11, 0x00, 0x00, 0x0b],
            &[0x00, 0x41, 0x00, 0xD0, 0x70, 0x26, 0x00, 0x0b],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.table("t")?, &[None]);
    assert_eq!(only_i32(instance.invoke("isnull", &[])?)?, 1);
    instance.invoke("setnull", &[])?;
    assert_eq!(instance.table("t")?, &[None]);
    expect_trap(instance.invoke("call", &[]), Trap::UninitializedElement)?;

    let explicit_null = module_bytes(&[
        section(4, &[1, 0x63, 0x70, 0x00, 1])?,
        exports(&[("t", 1, 0)])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x63, 0x70, 1, 0xD0, 0x70, 0x0b,
            ],
        )?,
    ]);
    assert_eq!(instantiate(&explicit_null)?.table("t")?, &[None]);

    let extern_null = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x6F])?,
        func_section(&[0])?,
        section(4, &[1, 0x63, 0x6F, 0x00, 1])?,
        exports(&[("t", 1, 0), ("get", 0, 0)])?,
        section(
            9,
            &[
                1, 0x06, 0x00, 0x41, 0x00, 0x0b, 0x63, 0x6F, 1, 0xD0, 0x6F, 0x0b,
            ],
        )?,
        code(&[&[0x00, 0x41, 0x00, 0x25, 0x00, 0x0b]])?,
    ]);
    let mut extern_null = instantiate(&extern_null)?;
    assert_eq!(extern_null.extern_table("t")?, &[None]);
    assert_eq!(extern_null.invoke("get", &[])?, [Value::ExternRef(None)]);

    for payload in [
        &[1, 0x64, 0x6D, 0x00, 0][..],
        &[1, 0x64, 0x6B, 0x00, 0],
        &[1, 0x64, 0x6A, 0x00, 0],
        &[1, 0x64, 0x69, 0x00, 0],
        &[1, 0x63, 0x6D, 0x00, 0],
        &[1, 0x64, 0x00],
    ] {
        let bytes = module_bytes(&[section(4, payload)?]);
        assert!(matches!(
            Module::parse(&bytes),
            Err(Error::Unsupported {
                detail: "table type"
            })
        ));
    }
    Ok(())
}

#[test]
fn nonnull_table_copy_fills_a_nullable_table() -> Result<(), Error> {
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(4, &[2, 0x70, 0x00, 1, 0x64, 0x70, 0x00, 1])?,
        exports(&[("dst", 1, 0), ("src", 1, 1), ("copy", 0, 1)])?,
        section(
            9,
            &[
                1, 0x06, 0x01, 0x41, 0x00, 0x0b, 0x64, 0x70, 1, 0xD2, 0x00, 0x0b,
            ],
        )?,
        code(&[
            &[0x00, 0x0b],
            &[
                0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x01, 0xFC, 0x0E, 0x00, 0x01, 0x0b,
            ],
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.table("dst")?, &[None]);
    assert_eq!(instance.table("src")?, &[Some(0)]);
    instance.invoke("copy", &[])?;
    assert_eq!(instance.table("dst")?, &[Some(0)]);
    assert_eq!(instance.table("src")?, &[Some(0)]);

    let backward = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0])?,
        section(4, &[2, 0x70, 0x00, 1, 0x64, 0x70, 0x00, 1])?,
        section(
            9,
            &[
                1, 0x06, 0x01, 0x41, 0x00, 0x0b, 0x64, 0x70, 1, 0xD2, 0x00, 0x0b,
            ],
        )?,
        code(&[
            &[0x00, 0x0b],
            &[
                0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xFC, 0x0E, 0x01, 0x00, 0x0b,
            ],
        ])?,
    ]);
    assert!(matches!(
        Module::parse(&backward),
        Err(Error::Invalid {
            detail: "type mismatch"
        })
    ));
    Ok(())
}

#[test]
fn multiple_memories_data_and_memargs_are_independent() -> Result<(), Error> {
    let store = test_body(|body| {
        push_i32_const(body, 3);
        push_i32_const(body, 42);
        push_load_store(body, 0x36, Some(1), 2, 0);
    });
    let load1 = test_body(|body| {
        push_i32_const(body, 1);
        push_load_store(body, 0x28, Some(1), 2, 2);
    });
    let load0_explicit = test_body(|body| {
        push_i32_const(body, 3);
        push_load_store(body, 0x28, Some(0), 2, 0);
    });
    let load0_default = test_body(|body| {
        push_i32_const(body, 3);
        push_load_store(body, 0x28, None, 2, 0);
    });
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 0, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 1, 1, 1])?,
        section(5, &[2, 0x00, 1, 0x00, 1])?,
        exports(&[
            ("store", 0, 0),
            ("load1", 0, 1),
            ("load0_explicit", 0, 2),
            ("load0_default", 0, 3),
            ("mem0", 2, 0),
            ("mem1", 2, 1),
        ])?,
        code(&[
            store.as_slice(),
            load1.as_slice(),
            load0_explicit.as_slice(),
            load0_default.as_slice(),
        ])?,
        section(
            11,
            &[
                2, 0x00, 0x41, 0x00, 0x0b, 1, 0x11, 0x02, 0x81, 0x80, 0x80, 0x00, 0x41, 0x01, 0x0b,
                1, 0x22,
            ],
        )?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(instance.memory("mem0")?[0], 0x11);
    assert_eq!(instance.memory("mem0")?[1], 0);
    assert_eq!(instance.memory("mem1")?[0], 0);
    assert_eq!(instance.memory("mem1")?[1], 0x22);

    instance.invoke("store", &[])?;
    assert_eq!(only_i32(instance.invoke("load1", &[])?)?, 42);
    assert_eq!(only_i32(instance.invoke("load0_explicit", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("load0_default", &[])?)?, 0);
    assert_eq!(&instance.memory("mem1")?[3..7], &42i32.to_le_bytes());
    assert_eq!(&instance.memory("mem0")?[3..7], &[0, 0, 0, 0]);
    assert_eq!(instance.memory("mem1")?[1], 0x22);
    Ok(())
}

#[test]
fn memory_size_and_grow_use_the_selected_memory() -> Result<(), Error> {
    let size0: &[u8] = &[0x00, 0x3F, 0x00, 0x0B];
    let size1: &[u8] = &[0x00, 0x3F, 0x01, 0x0B];
    let grow0 = test_body(|body| {
        push_i32_const(body, 1);
        body.extend([0x40, 0x00]);
    });
    let grow1 = test_body(|body| {
        push_i32_const(body, 1);
        body.extend([0x40, 0x01]);
    });
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 1, 0x7f])?,
        func_section(&[0, 0, 0, 0])?,
        section(5, &[2, 0x01, 1, 2, 0x01, 0, 1])?,
        exports(&[
            ("size0", 0, 0),
            ("size1", 0, 1),
            ("grow0", 0, 2),
            ("grow1", 0, 3),
        ])?,
        code(&[size0, size1, grow0.as_slice(), grow1.as_slice()])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(only_i32(instance.invoke("size0", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("size1", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("grow0", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("size0", &[])?)?, 2);
    assert_eq!(only_i32(instance.invoke("size1", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("grow1", &[])?)?, 0);
    assert_eq!(only_i32(instance.invoke("size0", &[])?)?, 2);
    assert_eq!(only_i32(instance.invoke("size1", &[])?)?, 1);
    assert_eq!(only_i32(instance.invoke("grow0", &[])?)?, u32::MAX);
    assert_eq!(only_i32(instance.invoke("grow1", &[])?)?, u32::MAX);
    assert_eq!(only_i32(instance.invoke("size0", &[])?)?, 2);
    assert_eq!(only_i32(instance.invoke("size1", &[])?)?, 1);
    Ok(())
}

#[test]
fn memory_fill_and_copy_cross_independent_memories() -> Result<(), Error> {
    let copy_forward = test_body(|body| push_memory_copy(body, 0, 1, 5, 1, 3));
    let copy_back = test_body(|body| push_memory_copy(body, 1, 0, 10, 5, 3));
    let fill = test_body(|body| push_memory_fill(body, 1, 20, 0x1AB, 3));
    let copy_oob = test_body(|body| push_memory_copy(body, 0, 1, 65_535, 0, 2));
    let copy_zero_end = test_body(|body| push_memory_copy(body, 0, 1, 65_536, 0, 0));
    let copy_zero_oob_src = test_body(|body| push_memory_copy(body, 0, 1, 0, 65_537, 0));
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0, 0, 0, 0, 0])?,
        section(5, &[2, 0x00, 1, 0x00, 1])?,
        exports(&[
            ("copy_forward", 0, 0),
            ("copy_back", 0, 1),
            ("fill", 0, 2),
            ("copy_oob", 0, 3),
            ("copy_zero_end", 0, 4),
            ("copy_zero_oob_src", 0, 5),
            ("mem0", 2, 0),
            ("mem1", 2, 1),
        ])?,
        code(&[
            copy_forward.as_slice(),
            copy_back.as_slice(),
            fill.as_slice(),
            copy_oob.as_slice(),
            copy_zero_end.as_slice(),
            copy_zero_oob_src.as_slice(),
        ])?,
        section(11, &[1, 0x02, 0x01, 0x41, 0x00, 0x0b, 4, 1, 2, 3, 4])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    instance.invoke("copy_forward", &[])?;
    assert_eq!(&instance.memory("mem0")?[5..8], &[2, 3, 4]);
    assert_eq!(&instance.memory("mem1")?[5..8], &[0, 0, 0]);
    instance.invoke("copy_back", &[])?;
    assert_eq!(&instance.memory("mem1")?[10..13], &[2, 3, 4]);
    instance.invoke("fill", &[])?;
    assert_eq!(&instance.memory("mem1")?[20..23], &[0xAB, 0xAB, 0xAB]);
    assert_eq!(&instance.memory("mem0")?[20..23], &[0, 0, 0]);

    expect_trap(instance.invoke("copy_oob", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(instance.memory("mem0")?[65_535], 0);
    assert_eq!(instance.invoke("copy_zero_end", &[])?, Vec::<Value>::new());
    expect_trap(
        instance.invoke("copy_zero_oob_src", &[]),
        Trap::OutOfBoundsMemory,
    )?;
    assert_eq!(&instance.memory("mem0")?[5..8], &[2, 3, 4]);
    Ok(())
}

#[test]
fn memory_init_targets_a_nonzero_memory() -> Result<(), Error> {
    let init0 = test_body(|body| push_memory_init(body, 0, 0, 4, 0, 2));
    let init1 = test_body(|body| push_memory_init(body, 1, 0, 1, 1, 2));
    let init_oob = test_body(|body| push_memory_init(body, 1, 0, 65_535, 0, 2));
    let init_src_oob = test_body(|body| push_memory_init(body, 1, 0, 0, 4, 1));
    let init_zero_end = test_body(|body| push_memory_init(body, 1, 0, 65_536, 0, 0));
    let init_zero_src_end = test_body(|body| push_memory_init(body, 1, 0, 0, 4, 0));
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 0, 0])?,
        func_section(&[0, 0, 0, 0, 0, 0])?,
        section(5, &[2, 0x00, 1, 0x00, 1])?,
        exports(&[
            ("init0", 0, 0),
            ("init1", 0, 1),
            ("init_oob", 0, 2),
            ("init_src_oob", 0, 3),
            ("init_zero_end", 0, 4),
            ("init_zero_src_end", 0, 5),
            ("mem0", 2, 0),
            ("mem1", 2, 1),
        ])?,
        code(&[
            init0.as_slice(),
            init1.as_slice(),
            init_oob.as_slice(),
            init_src_oob.as_slice(),
            init_zero_end.as_slice(),
            init_zero_src_end.as_slice(),
        ])?,
        section(11, &[1, 0x01, 4, 0xAA, 0xBB, 0xCC, 0xDD])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    instance.invoke("init1", &[])?;
    assert_eq!(&instance.memory("mem1")?[1..3], &[0xBB, 0xCC]);
    assert_eq!(&instance.memory("mem0")?[1..3], &[0, 0]);
    instance.invoke("init0", &[])?;
    assert_eq!(&instance.memory("mem0")?[4..6], &[0xAA, 0xBB]);
    assert_eq!(&instance.memory("mem1")?[4..6], &[0, 0]);
    expect_trap(instance.invoke("init_oob", &[]), Trap::OutOfBoundsMemory)?;
    assert_eq!(instance.memory("mem1")?[65_535], 0);
    expect_trap(
        instance.invoke("init_src_oob", &[]),
        Trap::OutOfBoundsMemory,
    )?;
    assert_eq!(instance.memory("mem1")?[0], 0);
    assert_eq!(instance.invoke("init_zero_end", &[])?, Vec::<Value>::new());
    assert_eq!(
        instance.invoke("init_zero_src_end", &[])?,
        Vec::<Value>::new()
    );
    Ok(())
}

#[test]
fn multiple_memory_imports_and_exports_use_their_indices() -> Result<(), Error> {
    let store1 = test_body(|body| {
        push_i32_const(body, 1);
        push_i32_const(body, 0x33);
        push_load_store(body, 0x3A, Some(1), 0, 0);
    });
    let load0 = test_body(|body| {
        push_i32_const(body, 0);
        push_load_store(body, 0x2D, Some(0), 0, 0);
    });
    let load1 = test_body(|body| {
        push_i32_const(body, 0);
        push_load_store(body, 0x2D, Some(1), 0, 0);
    });
    let load2 = test_body(|body| {
        push_i32_const(body, 0);
        push_load_store(body, 0x2D, Some(2), 0, 0);
    });
    let bytes = module_bytes(&[
        section(1, &[2, 0x60, 0, 0, 0x60, 0, 1, 0x7f])?,
        section(
            2,
            &[
                2, 3, b'e', b'n', b'v', 2, b'm', b'0', 0x02, 0x00, 1, 3, b'e', b'n', b'v', 2, b'm',
                b'1', 0x02, 0x01, 1, 2,
            ],
        )?,
        func_section(&[0, 1, 1, 1])?,
        section(5, &[1, 0x00, 1])?,
        exports(&[
            ("store1", 0, 0),
            ("load0", 0, 1),
            ("load1", 0, 2),
            ("load2", 0, 3),
            ("e0", 2, 0),
            ("e1", 2, 1),
            ("e2", 2, 2),
        ])?,
        code(&[
            store1.as_slice(),
            load0.as_slice(),
            load1.as_slice(),
            load2.as_slice(),
        ])?,
        section(11, &[1, 0x02, 0x01, 0x41, 0x02, 0x0b, 1, 0x44])?,
    ]);
    let module = Module::parse(&bytes)?;
    let mut host0 = vec![0; 65_536];
    host0[0] = 0x11;
    let mut host1 = vec![0; 65_536];
    host1[0] = 0x22;
    let mut instance = Instance::instantiate(
        &module,
        vec![
            ImportValue::Memory {
                bytes: host0,
                maximum: None,
            },
            ImportValue::Memory {
                bytes: host1,
                maximum: Some(2),
            },
        ],
    )?;
    assert_eq!(only_i32(instance.invoke("load0", &[])?)?, 0x11);
    assert_eq!(only_i32(instance.invoke("load1", &[])?)?, 0x22);
    assert_eq!(only_i32(instance.invoke("load2", &[])?)?, 0);
    instance.invoke("store1", &[])?;
    assert_eq!(instance.memory("e0")?[1], 0);
    assert_eq!(instance.memory("e1")?[1], 0x33);
    assert_eq!(instance.memory("e2")?[1], 0);
    assert_eq!(instance.memory("e0")?[0], 0x11);
    assert_eq!(instance.memory("e1")?[0], 0x22);
    assert_eq!(instance.memory("e0")?[2], 0);
    assert_eq!(instance.memory("e1")?[2], 0x44);
    assert_eq!(instance.memory("e2")?[2], 0);

    let mismatch = Instance::instantiate(
        &module,
        vec![
            ImportValue::Memory {
                bytes: vec![0; 65_536],
                maximum: None,
            },
            ImportValue::Memory {
                bytes: vec![0; 65_536],
                maximum: None,
            },
        ],
    );
    assert!(matches!(mismatch, Err(Error::Link { .. })));
    let unaligned = Instance::instantiate(
        &module,
        vec![
            ImportValue::Memory {
                bytes: vec![0; 65_536],
                maximum: None,
            },
            ImportValue::Memory {
                bytes: vec![0; 100],
                maximum: Some(2),
            },
        ],
    );
    assert!(matches!(unaligned, Err(Error::Link { .. })));
    Ok(())
}

#[test]
fn malformed_and_invalid_memargs_are_distinguished() -> Result<(), Error> {
    let module_with_memories = |body: &[u8]| -> Result<Vec<u8>, Error> {
        Ok(module_bytes(&[
            section(1, &[1, 0x60, 0, 1, 0x7f])?,
            func_section(&[0])?,
            section(5, &[2, 0x00, 1, 0x00, 1])?,
            exports(&[("run", 0, 0)])?,
            code(&[body])?,
        ]))
    };

    let flags_128 = test_body(|body| {
        push_i32_const(body, 0);
        body.extend([0x28, 0x80, 0x01, 0x00, 0x00]);
    });
    assert!(matches!(
        Module::parse(&module_with_memories(&flags_128)?),
        Err(Error::Malformed {
            detail: "memory immediate",
            ..
        })
    ));

    let missing_memidx = vec![0x00, 0x41, 0x00, 0x28, 0x40];
    assert!(matches!(
        Module::parse(&module_with_memories(&missing_memidx)?),
        Err(Error::Malformed { .. })
    ));

    let missing_offset_after_bad_memidx = vec![0x00, 0x41, 0x00, 0x28, 0x40, 0x02];
    assert!(matches!(
        Module::parse(&module_with_memories(&missing_offset_after_bad_memidx)?),
        Err(Error::Malformed { .. })
    ));

    let bad_index = test_body(|body| {
        push_i32_const(body, 0);
        push_load_store(body, 0x28, Some(2), 2, 0);
    });
    assert!(matches!(
        Module::parse(&module_with_memories(&bad_index)?),
        Err(Error::Invalid {
            detail: "memory index"
        })
    ));

    let bad_alignment = test_body(|body| {
        push_i32_const(body, 0);
        push_load_store(body, 0x28, Some(1), 63, 0);
    });
    assert!(matches!(
        Module::parse(&module_with_memories(&bad_alignment)?),
        Err(Error::Invalid {
            detail: "alignment"
        })
    ));

    let wide_offset = test_body(|body| {
        push_i32_const(body, 0);
        push_load_store(body, 0x28, Some(1), 2, 1_u64 << 32);
    });
    assert!(matches!(
        Module::parse(&module_with_memories(&wide_offset)?),
        Err(Error::Invalid {
            detail: "memory offset"
        })
    ));

    let bad_size_index: &[u8] = &[0x00, 0x3F, 0x02, 0x0B];
    assert!(matches!(
        Module::parse(&module_with_memories(bad_size_index)?),
        Err(Error::Invalid {
            detail: "memory index"
        })
    ));
    let bad_grow_index: &[u8] = &[0x00, 0x41, 0x00, 0x40, 0x02, 0x0B];
    assert!(matches!(
        Module::parse(&module_with_memories(bad_grow_index)?),
        Err(Error::Invalid {
            detail: "memory index"
        })
    ));
    Ok(())
}

#[test]
fn memory64_is_unsupported_and_non_core_limits_are_malformed() -> Result<(), Error> {
    for flag in [0x04, 0x05] {
        let payload = if flag & 0x01 == 0 {
            vec![1, flag, 0]
        } else {
            vec![1, flag, 0, 0]
        };
        let bytes = module_bytes(&[section(5, &payload)?]);
        assert!(matches!(
            Module::parse(&bytes),
            Err(Error::Unsupported { detail: "memory64" })
        ));
    }
    for flag in [0x02, 0x03, 0x06, 0x07, 0x08] {
        let payload = if flag & 0x01 == 0 {
            vec![1, flag, 0]
        } else {
            vec![1, flag, 0, 0]
        };
        let bytes = module_bytes(&[section(5, &payload)?]);
        assert!(matches!(
            Module::parse(&bytes),
            Err(Error::Malformed {
                detail: "memory limits",
                ..
            })
        ));
    }
    Ok(())
}

#[test]
fn nonzero_memory_bounds_use_unwrapped_effective_addresses() -> Result<(), Error> {
    let load_offset = test_body(|body| {
        body.extend([0x20, 0x00]);
        push_load_store(body, 0x28, Some(1), 2, 1);
    });
    let load_end = test_body(|body| {
        push_i32_const(body, 65_535);
        push_load_store(body, 0x2D, Some(1), 0, 0);
    });
    let load_end_offset = test_body(|body| {
        push_i32_const(body, 65_535);
        push_load_store(body, 0x2D, Some(1), 0, 1);
    });
    let bytes = module_bytes(&[
        section(1, &[1, 0x60, 1, 0x7f, 1, 0x7f])?,
        func_section(&[0, 0, 0])?,
        section(5, &[2, 0x00, 0, 0x00, 1])?,
        exports(&[
            ("load_offset", 0, 0),
            ("load_end", 0, 1),
            ("load_end_offset", 0, 2),
        ])?,
        code(&[
            load_offset.as_slice(),
            load_end.as_slice(),
            load_end_offset.as_slice(),
        ])?,
    ]);
    let mut instance = instantiate(&bytes)?;
    assert_eq!(
        only_i32(instance.invoke("load_offset", &[i32(65_531)])?)?,
        0
    );
    expect_trap(
        instance.invoke("load_offset", &[i32(65_534)]),
        Trap::OutOfBoundsMemory,
    )?;
    expect_trap(
        instance.invoke("load_offset", &[i32(-1)]),
        Trap::OutOfBoundsMemory,
    )?;
    assert_eq!(only_i32(instance.invoke("load_end", &[i32(0)])?)?, 0);
    expect_trap(
        instance.invoke("load_end_offset", &[i32(0)]),
        Trap::OutOfBoundsMemory,
    )?;
    Ok(())
}

#[test]
fn active_data_uses_the_selected_memory_bounds() -> Result<(), Error> {
    let fits = module_bytes(&[
        section(5, &[2, 0x00, 0, 0x00, 1])?,
        exports(&[("mem0", 2, 0), ("mem1", 2, 1)])?,
        section(11, &[1, 0x02, 0x01, 0x41, 0x00, 0x0b, 1, 0x11])?,
    ]);
    let fits = instantiate(&fits)?;
    assert_eq!(fits.memory("mem0")?.len(), 0);
    assert_eq!(fits.memory("mem1")?[0], 0x11);

    let too_small = module_bytes(&[
        section(5, &[2, 0x00, 1, 0x00, 0])?,
        section(11, &[1, 0x02, 0x01, 0x41, 0x00, 0x0b, 1, 0x11])?,
    ]);
    assert!(matches!(
        instantiate(&too_small),
        Err(Error::Trap(Trap::OutOfBoundsMemory))
    ));
    Ok(())
}
