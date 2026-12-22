//! Standalone Cranelift 0.139.0 differential oracle for `ae-codegen` CFG SSA
//! compilation (JS-20b). Compares `interpret_cfg`, `compile_cfg(Arm64)`
//! (emulator + sampled native Apple Silicon), `compile_cfg(X86_64)` (emulator),
//! and Cranelift `0.139.0` across randomized CFG programs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Instant;

use ae_codegen::{
    BlockId, CfgCond, CfgEnv, CfgFunction, CfgMemWidth, CfgOp, CfgOutcome, CfgVal, CodegenError,
    EmuCallback, EmuEnv, PublishedCode, TargetArch, Terminator, ValueType, compile_cfg,
    emulate_arm64, emulate_x86_64, interpret_cfg,
};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, InstBuilder, MemFlagsData, Signature, Type, Value, types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module};

const MEM_BASE: u64 = 0x0040_0000;
const MEM_LEN: usize = 128;
const MEM_MID: i32 = 64;
const CB_ADDR: u64 = 0x0080_0000;
const BATCH_SIZE: usize = 2048;

#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        usize::try_from(self.next_u64() % (n as u64)).unwrap_or(0)
    }

    fn arg_value(&mut self) -> u64 {
        match self.range(12) {
            0 => 0,
            1 => 1,
            2 => u64::MAX,
            3 => i64::MIN.cast_unsigned(),
            4 => i64::MAX.cast_unsigned(),
            5 => (-0.0_f64).to_bits(),
            6 => f64::NAN.to_bits(),
            7 => f64::INFINITY.to_bits(),
            8 => f64::NEG_INFINITY.to_bits(),
            _ => self.next_u64(),
        }
    }

    fn fp_const(&mut self) -> u64 {
        match self.range(16) {
            0 => 0.0_f64.to_bits(),
            1 => (-0.0_f64).to_bits(),
            2 => 1.5_f64.to_bits(),
            3 => (-3.25_f64).to_bits(),
            4 => f64::NAN.to_bits(),
            5 => f64::INFINITY.to_bits(),
            6 => f64::NEG_INFINITY.to_bits(),
            7 => f64::from_bits(0x43E0_0000_0000_0000).to_bits(), // 2^63
            8 => f64::from_bits(0xC3E0_0000_0000_0000).to_bits(), // -2^63
            9 => 1e20_f64.to_bits(),
            10 => (-1e20_f64).to_bits(),
            _ => {
                let n = i32::try_from((self.next_u64() % 201) as i64 - 100).unwrap_or(1);
                (f64::from(n) * 0.25).to_bits()
            }
        }
    }
}

extern "C" fn host_mix(a: u64, b: u64) -> u64 {
    a.wrapping_mul(17).wrapping_add(b ^ 0xA5A5)
}

fn emu_mix(args: &[u64]) -> u64 {
    host_mix(args[0], args[1])
}

struct Config {
    iters: u64,
    seed: u64,
    threads: usize,
    native_every: u64,
    opt_level: &'static str,
    out_path: Option<String>,
}

fn parse_args() -> Result<Config, String> {
    let mut cfg = Config {
        iters: 10_000_000,
        seed: 0x2026_1222_C0DE_20B0,
        threads: 2,
        native_every: 200,
        opt_level: "none",
        out_path: None,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--iters" => {
                i += 1;
                cfg.iters = args
                    .get(i)
                    .ok_or("missing --iters value")?
                    .parse()
                    .map_err(|e| format!("bad --iters: {e}"))?;
            }
            "--seed" => {
                i += 1;
                let s = args.get(i).ok_or("missing --seed value")?;
                cfg.seed = if let Some(hex) = s.strip_prefix("0x") {
                    u64::from_str_radix(hex, 16).map_err(|e| format!("bad --seed: {e}"))?
                } else {
                    s.parse().map_err(|e| format!("bad --seed: {e}"))?
                };
            }
            "--threads" => {
                i += 1;
                cfg.threads = args
                    .get(i)
                    .ok_or("missing --threads value")?
                    .parse::<usize>()
                    .map_err(|e| format!("bad --threads: {e}"))?
                    .max(1);
            }
            "--native-every" => {
                i += 1;
                cfg.native_every = args
                    .get(i)
                    .ok_or("missing --native-every value")?
                    .parse()
                    .map_err(|e| format!("bad --native-every: {e}"))?;
            }
            "--opt" => {
                i += 1;
                cfg.opt_level = match args.get(i).ok_or("missing --opt value")?.as_str() {
                    "none" => "none",
                    "speed" => "speed",
                    other => return Err(format!("bad --opt: {other}")),
                };
            }
            "--out" => {
                i += 1;
                cfg.out_path = Some(args.get(i).ok_or("missing --out value")?.clone());
            }
            other => return Err(format!("unknown arg: {other}")),
        }
        i += 1;
    }
    Ok(cfg)
}

fn cl_type(ty: ValueType) -> Type {
    match ty {
        ValueType::I64 => types::I64,
        ValueType::F64 => types::F64,
    }
}

fn cl_int_cc(cond: CfgCond) -> IntCC {
    match cond {
        CfgCond::Eq => IntCC::Equal,
        CfgCond::Ne => IntCC::NotEqual,
        CfgCond::Lt => IntCC::SignedLessThan,
        CfgCond::Le => IntCC::SignedLessThanOrEqual,
        CfgCond::Gt => IntCC::SignedGreaterThan,
        CfgCond::Ge => IntCC::SignedGreaterThanOrEqual,
        CfgCond::Ult => IntCC::UnsignedLessThan,
        CfgCond::Ule => IntCC::UnsignedLessThanOrEqual,
        CfgCond::Ugt => IntCC::UnsignedGreaterThan,
        CfgCond::Uge => IntCC::UnsignedGreaterThanOrEqual,
    }
}

fn cl_float_cc(cond: CfgCond) -> FloatCC {
    match cond {
        CfgCond::Eq => FloatCC::Equal,
        CfgCond::Ne => FloatCC::NotEqual,
        CfgCond::Lt | CfgCond::Ult => FloatCC::LessThan,
        CfgCond::Le | CfgCond::Ule => FloatCC::LessThanOrEqual,
        CfgCond::Gt | CfgCond::Ugt => FloatCC::GreaterThan,
        CfgCond::Ge | CfgCond::Uge => FloatCC::GreaterThanOrEqual,
    }
}

fn translate_to_cranelift(
    func: &CfgFunction,
    module: &mut JITModule,
    name: &str,
    builder_ctx: &mut FunctionBuilderContext,
    ctx: &mut cranelift_codegen::Context,
) -> Result<FuncId, String> {
    let mut sig = Signature::new(CallConv::triple_default(module.isa().triple()));
    for &ty in func.param_types() {
        sig.params.push(AbiParam::new(cl_type(ty)));
    }
    sig.returns.push(AbiParam::new(cl_type(func.return_type())));

    let func_id = module
        .declare_function(name, Linkage::Local, &sig)
        .map_err(|e| format!("declare_function: {e}"))?;
    let frontend_cfg = module.isa().frontend_config();
    ctx.func.signature = sig;

    let mut cb_sig = Signature::new(CallConv::triple_default(module.isa().triple()));
    cb_sig.params.push(AbiParam::new(types::I64));
    cb_sig.params.push(AbiParam::new(types::I64));
    cb_sig.returns.push(AbiParam::new(types::I64));
    let cb_sig_ref = ctx.func.import_signature(cb_sig);

    let mut builder = FunctionBuilder::new(&mut ctx.func, builder_ctx);
    let mem_flags = MemFlagsData::new().with_notrap();
    let bitcast_flags = MemFlagsData::new();
    let orig_blocks = func.blocks();
    let cl_blocks: Vec<Block> = (0..orig_blocks.len())
        .map(|_| builder.create_block())
        .collect();
    let mut vals: Vec<Option<Value>> = vec![None; func.val_types().len()];

    for (bi, blk) in orig_blocks.iter().enumerate() {
        let cb = cl_blocks[bi];
        for &p in &blk.params {
            let ty = func.value_type(p).ok_or("missing param type")?;
            let v = builder.append_block_param(cb, cl_type(ty));
            vals[usize::try_from(p.0).unwrap_or(0)] = Some(v);
        }
    }

    let get = |vals: &[Option<Value>], v: CfgVal| -> Result<Value, String> {
        vals.get(usize::try_from(v.0).unwrap_or(0))
            .copied()
            .flatten()
            .ok_or_else(|| format!("undefined CfgVal({})", v.0))
    };

    for (bi, blk) in orig_blocks.iter().enumerate() {
        builder.switch_to_block(cl_blocks[bi]);
        for inst in &blk.insts {
            let res = match &inst.op {
                CfgOp::IConst(imm) => Some(builder.ins().iconst(types::I64, *imm)),
                CfgOp::FConst(bits) => Some(builder.ins().f64const(f64::from_bits(*bits))),
                CfgOp::Add(a, b) => Some(builder.ins().iadd(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::Sub(a, b) => Some(builder.ins().isub(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::Mul(a, b) => Some(builder.ins().imul(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::And(a, b) => Some(builder.ins().band(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::Or(a, b) => Some(builder.ins().bor(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::Xor(a, b) => Some(builder.ins().bxor(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::Shl(a, b) => Some(builder.ins().ishl(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::Lsr(a, b) => Some(builder.ins().ushr(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::FAdd(a, b) => Some(builder.ins().fadd(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::FSub(a, b) => Some(builder.ins().fsub(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::FMul(a, b) => Some(builder.ins().fmul(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::FDiv(a, b) => Some(builder.ins().fdiv(get(&vals, *a)?, get(&vals, *b)?)),
                CfgOp::FNeg(a) => Some(builder.ins().fneg(get(&vals, *a)?)),
                CfgOp::FAbs(a) => Some(builder.ins().fabs(get(&vals, *a)?)),
                CfgOp::FSqrt(a) => Some(builder.ins().sqrt(get(&vals, *a)?)),
                CfgOp::FCvtToS64(a) => {
                    Some(builder.ins().fcvt_to_sint_sat(types::I64, get(&vals, *a)?))
                }
                CfgOp::SCvtToF64(a) => {
                    Some(builder.ins().fcvt_from_sint(types::F64, get(&vals, *a)?))
                }
                CfgOp::BitcastI64ToF64(a) => Some(builder.ins().bitcast(
                    types::F64,
                    bitcast_flags,
                    get(&vals, *a)?,
                )),
                CfgOp::BitcastF64ToI64(a) => Some(builder.ins().bitcast(
                    types::I64,
                    bitcast_flags,
                    get(&vals, *a)?,
                )),
                CfgOp::ICmp(cond, a, b) => {
                    let flag =
                        builder
                            .ins()
                            .icmp(cl_int_cc(*cond), get(&vals, *a)?, get(&vals, *b)?);
                    Some(builder.ins().uextend(types::I64, flag))
                }
                CfgOp::FCmp(cond, a, b) => {
                    let flag =
                        builder
                            .ins()
                            .fcmp(cl_float_cc(*cond), get(&vals, *a)?, get(&vals, *b)?);
                    Some(builder.ins().uextend(types::I64, flag))
                }
                CfgOp::Select {
                    cond,
                    if_true,
                    if_false,
                } => {
                    let c = get(&vals, *cond)?;
                    let t = get(&vals, *if_true)?;
                    let f = get(&vals, *if_false)?;
                    Some(builder.ins().select(c, t, f))
                }
                CfgOp::Load {
                    addr,
                    offset,
                    width,
                    signed,
                } => {
                    let base = get(&vals, *addr)?;
                    let raw = match width {
                        CfgMemWidth::I8 => builder.ins().load(types::I8, mem_flags, base, *offset),
                        CfgMemWidth::I16 => {
                            builder.ins().load(types::I16, mem_flags, base, *offset)
                        }
                        CfgMemWidth::I32 => {
                            builder.ins().load(types::I32, mem_flags, base, *offset)
                        }
                        CfgMemWidth::I64 => {
                            builder.ins().load(types::I64, mem_flags, base, *offset)
                        }
                    };
                    let widened = if *width == CfgMemWidth::I64 {
                        raw
                    } else if *signed {
                        builder.ins().sextend(types::I64, raw)
                    } else {
                        builder.ins().uextend(types::I64, raw)
                    };
                    Some(widened)
                }
                CfgOp::Store {
                    addr,
                    offset,
                    width,
                    value,
                } => {
                    let base = get(&vals, *addr)?;
                    let v = get(&vals, *value)?;
                    let narrowed = match width {
                        CfgMemWidth::I8 => builder.ins().ireduce(types::I8, v),
                        CfgMemWidth::I16 => builder.ins().ireduce(types::I16, v),
                        CfgMemWidth::I32 => builder.ins().ireduce(types::I32, v),
                        CfgMemWidth::I64 => v,
                    };
                    builder.ins().store(mem_flags, narrowed, base, *offset);
                    None
                }
                CfgOp::LoadF64 { addr, offset } => {
                    let base = get(&vals, *addr)?;
                    Some(builder.ins().load(types::F64, mem_flags, base, *offset))
                }
                CfgOp::StoreF64 {
                    addr,
                    offset,
                    value,
                } => {
                    let base = get(&vals, *addr)?;
                    let v = get(&vals, *value)?;
                    builder.ins().store(mem_flags, v, base, *offset);
                    None
                }
                CfgOp::CallIndirect { target, args } => {
                    let callee = get(&vals, *target)?;
                    let mut cl_args = Vec::with_capacity(args.len());
                    for &a in args {
                        cl_args.push(get(&vals, a)?);
                    }
                    let call = builder.ins().call_indirect(cb_sig_ref, callee, &cl_args);
                    Some(builder.inst_results(call)[0])
                }
                CfgOp::Safepoint { .. } => None,
                CfgOp::DeoptGuard { cond, deopt_id, .. } => {
                    let c = get(&vals, *cond)?;
                    let deopt_blk = builder.create_block();
                    let cont_blk = builder.create_block();
                    builder.ins().brif(c, cont_blk, &[], deopt_blk, &[]);
                    builder.switch_to_block(deopt_blk);
                    let id_val = builder.ins().iconst(types::I64, i64::from(*deopt_id));
                    builder.ins().return_(&[id_val]);
                    builder.switch_to_block(cont_blk);
                    None
                }
            };
            if let (Some(dst), Some(v)) = (inst.result, res) {
                vals[usize::try_from(dst.0).unwrap_or(0)] = Some(v);
            }
        }
        let term = blk.terminator.as_ref().ok_or("missing terminator")?;
        match term {
            Terminator::Jump { target, args } => {
                let cl_args: Vec<cranelift_codegen::ir::BlockArg> = args
                    .iter()
                    .map(|&a| get(&vals, a).map(Into::into))
                    .collect::<Result<_, _>>()?;
                builder
                    .ins()
                    .jump(cl_blocks[usize::try_from(target.0).unwrap_or(0)], &cl_args);
            }
            Terminator::Branch {
                cond,
                then_block,
                then_args,
                else_block,
                else_args,
            } => {
                let c = get(&vals, *cond)?;
                let t_args: Vec<cranelift_codegen::ir::BlockArg> = then_args
                    .iter()
                    .map(|&a| get(&vals, a).map(Into::into))
                    .collect::<Result<_, _>>()?;
                let e_args: Vec<cranelift_codegen::ir::BlockArg> = else_args
                    .iter()
                    .map(|&a| get(&vals, a).map(Into::into))
                    .collect::<Result<_, _>>()?;
                builder.ins().brif(
                    c,
                    cl_blocks[usize::try_from(then_block.0).unwrap_or(0)],
                    &t_args,
                    cl_blocks[usize::try_from(else_block.0).unwrap_or(0)],
                    &e_args,
                );
            }
            Terminator::Return(v) => {
                let rv = get(&vals, *v)?;
                builder.ins().return_(&[rv]);
            }
            Terminator::Trap(code) => {
                let cv = builder.ins().iconst(types::I64, i64::from(*code));
                builder.ins().return_(&[cv]);
            }
        }
    }
    builder.seal_all_blocks();
    builder.finalize(frontend_cfg);

    module.define_function(func_id, ctx).map_err(|e| {
        let ver = cranelift_codegen::verify_function(&ctx.func, module.isa().flags());
        format!("define_function: {e:?} verify={ver:?}")
    })?;
    module.clear_context(ctx);
    Ok(func_id)
}

fn push_i(
    f: &mut CfgFunction,
    blk: BlockId,
    op: CfgOp,
    ints: &mut Vec<CfgVal>,
) -> Result<(), CodegenError> {
    if let Some(v) = f.emit(blk, op)? {
        ints.push(v);
    }
    Ok(())
}

fn push_f(
    f: &mut CfgFunction,
    blk: BlockId,
    op: CfgOp,
    flts: &mut Vec<CfgVal>,
) -> Result<(), CodegenError> {
    if let Some(v) = f.emit(blk, op)? {
        flts.push(v);
    }
    Ok(())
}

fn emit_random_cmp(
    f: &mut CfgFunction,
    blk: BlockId,
    rng: &mut Rng,
    ints: &[CfgVal],
    flts: &[CfgVal],
) -> Result<CfgVal, CodegenError> {
    const CONDS: [CfgCond; 10] = [
        CfgCond::Eq,
        CfgCond::Ne,
        CfgCond::Lt,
        CfgCond::Le,
        CfgCond::Gt,
        CfgCond::Ge,
        CfgCond::Ult,
        CfgCond::Ule,
        CfgCond::Ugt,
        CfgCond::Uge,
    ];
    let c = CONDS[rng.range(CONDS.len())];
    let op = if rng.range(3) == 0 && flts.len() >= 2 {
        CfgOp::FCmp(c, flts[rng.range(flts.len())], flts[rng.range(flts.len())])
    } else {
        CfgOp::ICmp(c, ints[rng.range(ints.len())], ints[rng.range(ints.len())])
    };
    f.emit(blk, op)?.ok_or(CodegenError::MissingReturn)
}

fn emit_random_op(
    f: &mut CfgFunction,
    blk: BlockId,
    rng: &mut Rng,
    ints: &mut Vec<CfgVal>,
    flts: &mut Vec<CfgVal>,
    allow_fp_special: bool,
) -> Result<(), CodegenError> {
    let a = ints[rng.range(ints.len())];
    let b = ints[rng.range(ints.len())];
    let fa = flts[rng.range(flts.len())];
    let fb = flts[rng.range(flts.len())];
    match rng.range(20) {
        0 => push_i(f, blk, CfgOp::Add(a, b), ints),
        1 => push_i(f, blk, CfgOp::Sub(a, b), ints),
        2 => push_i(f, blk, CfgOp::Mul(a, b), ints),
        3 => push_i(f, blk, CfgOp::And(a, b), ints),
        4 => push_i(f, blk, CfgOp::Or(a, b), ints),
        5 => push_i(f, blk, CfgOp::Xor(a, b), ints),
        6 => push_i(f, blk, CfgOp::Shl(a, b), ints),
        7 => push_i(f, blk, CfgOp::Lsr(a, b), ints),
        8 => push_f(f, blk, CfgOp::FAdd(fa, fb), flts),
        9 => push_f(f, blk, CfgOp::FSub(fa, fb), flts),
        10 => push_f(f, blk, CfgOp::FMul(fa, fb), flts),
        11 => push_f(f, blk, CfgOp::FDiv(fa, fb), flts),
        12 => push_f(f, blk, CfgOp::FNeg(fa), flts),
        13 => push_f(f, blk, CfgOp::FAbs(fa), flts),
        14 if allow_fp_special => push_f(f, blk, CfgOp::FSqrt(fa), flts),
        14 => push_f(f, blk, CfgOp::FAdd(fa, fa), flts),
        15 => push_i(f, blk, CfgOp::FCvtToS64(fa), ints),
        16 => push_f(f, blk, CfgOp::SCvtToF64(a), flts),
        17 => push_f(f, blk, CfgOp::BitcastI64ToF64(a), flts),
        18 => push_i(f, blk, CfgOp::BitcastF64ToI64(fa), ints),
        _ => {
            let cond = emit_random_cmp(f, blk, rng, ints, flts)?;
            push_i(
                f,
                blk,
                CfgOp::Select {
                    cond,
                    if_true: a,
                    if_false: b,
                },
                ints,
            )
        }
    }
}

struct GeneratedCase {
    func: CfgFunction,
    args: [u64; 3],
    has_mem: bool,
    has_cb: bool,
    initial_mem: [u8; MEM_LEN],
}

fn gen_case(rng: &mut Rng, case_id: u64) -> Result<GeneratedCase, CodegenError> {
    let mut initial_mem = [0_u8; MEM_LEN];
    for chunk in initial_mem.chunks_exact_mut(8) {
        chunk.copy_from_slice(&rng.next_u64().to_le_bytes());
    }
    let shape = (case_id as usize) % 6;
    let args = [rng.arg_value(), rng.arg_value(), rng.arg_value()];
    match shape {
        0 => Ok(GeneratedCase {
            func: gen_diamond_loop(rng, case_id)?,
            args,
            has_mem: false,
            has_cb: false,
            initial_mem,
        }),
        1 => Ok(GeneratedCase {
            func: gen_nested_loops(rng, case_id)?,
            args,
            has_mem: false,
            has_cb: false,
            initial_mem,
        }),
        2 => Ok(GeneratedCase {
            func: gen_branch_cascade(rng, case_id)?,
            args,
            has_mem: false,
            has_cb: false,
            initial_mem,
        }),
        3 => Ok(GeneratedCase {
            func: gen_high_pressure(rng, case_id)?,
            args,
            has_mem: false,
            has_cb: false,
            initial_mem,
        }),
        4 => Ok(GeneratedCase {
            func: gen_mem_call_deopt(rng, case_id)?,
            args: [
                MEM_BASE + u64::try_from(MEM_MID).unwrap_or(64),
                CB_ADDR,
                args[2],
            ],
            has_mem: true,
            has_cb: true,
            initial_mem,
        }),
        _ => Ok(GeneratedCase {
            func: gen_irreducible_loop(rng, case_id)?,
            args,
            has_mem: false,
            has_cb: false,
            initial_mem,
        }),
    }
}

fn gen_irreducible_loop(rng: &mut Rng, case_id: u64) -> Result<CfgFunction, CodegenError> {
    let mut f = CfgFunction::new(
        &[ValueType::I64, ValueType::I64, ValueType::I64],
        ValueType::I64,
    )?;
    let entry = f.entry_block();
    let p = f.block_params(entry)?.to_vec();
    let h_a = f.create_block(&[ValueType::I64, ValueType::I64, ValueType::F64])?;
    let h_b = f.create_block(&[ValueType::I64, ValueType::I64, ValueType::F64])?;
    let exit = f.create_block(&[ValueType::I64, ValueType::F64])?;

    let c0 = f
        .emit(entry, CfgOp::IConst(0))?
        .ok_or(CodegenError::MissingReturn)?;
    let c1 = f
        .emit(entry, CfgOp::IConst(1))?
        .ok_or(CodegenError::MissingReturn)?;
    let budget = f
        .emit(
            entry,
            CfgOp::IConst(i64::try_from(1 + (case_id % 6)).unwrap_or(3)),
        )?
        .ok_or(CodegenError::MissingReturn)?;
    let fa = f
        .emit(entry, CfgOp::FConst(rng.fp_const()))?
        .ok_or(CodegenError::MissingReturn)?;
    let enter_a = f
        .emit(entry, CfgOp::ICmp(CfgCond::Ult, p[0], p[1]))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(
        entry,
        Terminator::Branch {
            cond: enter_a,
            then_block: h_a,
            then_args: vec![budget, p[2], fa],
            else_block: h_b,
            else_args: vec![budget, p[0], fa],
        },
    )?;

    // Header A and Header B mutually jump back and forth while decrementing budget.
    for (blk, other) in [(h_a, h_b), (h_b, h_a)] {
        let bp = f.block_params(blk)?.to_vec();
        let mut bi = vec![bp[0], bp[1], p[1], c0, c1];
        let mut bf = vec![bp[2], fa];
        for _ in 0..3 {
            emit_random_op(&mut f, blk, rng, &mut bi, &mut bf, true)?;
        }
        let cond = f
            .emit(blk, CfgOp::ICmp(CfgCond::Gt, bp[0], c0))?
            .ok_or(CodegenError::MissingReturn)?;
        let next_b = f
            .emit(blk, CfgOp::Sub(bp[0], c1))?
            .ok_or(CodegenError::MissingReturn)?;
        let next_v = bi[rng.range(bi.len())];
        let next_f = bf[rng.range(bf.len())];
        f.terminate(
            blk,
            Terminator::Branch {
                cond,
                then_block: other,
                then_args: vec![next_b, next_v, next_f],
                else_block: exit,
                else_args: vec![next_v, next_f],
            },
        )?;
    }

    let ep = f.block_params(exit)?.to_vec();
    let fb = f
        .emit(exit, CfgOp::BitcastF64ToI64(ep[1]))?
        .ok_or(CodegenError::MissingReturn)?;
    let ret = f
        .emit(exit, CfgOp::Xor(ep[0], fb))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(exit, Terminator::Return(ret))?;
    Ok(f)
}

fn gen_diamond_loop(rng: &mut Rng, case_id: u64) -> Result<CfgFunction, CodegenError> {
    let mut f = CfgFunction::new(
        &[ValueType::I64, ValueType::I64, ValueType::I64],
        ValueType::I64,
    )?;
    let entry = f.entry_block();
    let p = f.block_params(entry)?.to_vec();
    let b_then = f.create_block(&[ValueType::I64, ValueType::F64])?;
    let b_else = f.create_block(&[ValueType::I64, ValueType::F64])?;
    let b_join = f.create_block(&[ValueType::I64, ValueType::F64])?;
    let b_loop = f.create_block(&[ValueType::I64, ValueType::I64, ValueType::I64])?;
    let b_exit = f.create_block(&[ValueType::I64])?;

    let c0 = f
        .emit(entry, CfgOp::IConst(0))?
        .ok_or(CodegenError::MissingReturn)?;
    let c1 = f
        .emit(entry, CfgOp::IConst(1))?
        .ok_or(CodegenError::MissingReturn)?;
    let trips = f
        .emit(
            entry,
            CfgOp::IConst(i64::try_from(case_id % 6).unwrap_or(3)),
        )?
        .ok_or(CodegenError::MissingReturn)?;
    let fa = f
        .emit(entry, CfgOp::FConst(rng.fp_const()))?
        .ok_or(CodegenError::MissingReturn)?;
    let fb = f
        .emit(entry, CfgOp::FConst(rng.fp_const()))?
        .ok_or(CodegenError::MissingReturn)?;
    let mut ints = vec![p[0], p[1], p[2], c0, c1];
    let mut flts = vec![fa, fb];

    for _ in 0..6 {
        emit_random_op(&mut f, entry, rng, &mut ints, &mut flts, true)?;
    }
    let cond = emit_random_cmp(&mut f, entry, rng, &ints, &flts)?;
    let ta = ints[rng.range(ints.len())];
    let tf = flts[rng.range(flts.len())];
    let ea = ints[rng.range(ints.len())];
    let ef = flts[rng.range(flts.len())];
    f.terminate(
        entry,
        Terminator::Branch {
            cond,
            then_block: b_then,
            then_args: vec![ta, tf],
            else_block: b_else,
            else_args: vec![ea, ef],
        },
    )?;

    for blk in [b_then, b_else] {
        let bp = f.block_params(blk)?.to_vec();
        let mut bi = vec![bp[0], c0, c1];
        let mut bf = vec![bp[1], fa, fb];
        for _ in 0..4 {
            emit_random_op(&mut f, blk, rng, &mut bi, &mut bf, true)?;
        }
        let ji = bi[rng.range(bi.len())];
        let jf = bf[rng.range(bf.len())];
        f.terminate(
            blk,
            Terminator::Jump {
                target: b_join,
                args: vec![ji, jf],
            },
        )?;
    }

    let jp = f.block_params(b_join)?.to_vec();
    let jfb = f
        .emit(b_join, CfgOp::BitcastF64ToI64(jp[1]))?
        .ok_or(CodegenError::MissingReturn)?;
    let jacc = f
        .emit(b_join, CfgOp::Xor(jp[0], jfb))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(
        b_join,
        Terminator::Jump {
            target: b_loop,
            args: vec![trips, jacc, jp[0]],
        },
    )?;

    // Parallel swap cycle (a, b) -> (b, a + b + cnt).
    let lp = f.block_params(b_loop)?.to_vec();
    let lc = f
        .emit(b_loop, CfgOp::ICmp(CfgCond::Gt, lp[0], c0))?
        .ok_or(CodegenError::MissingReturn)?;
    let lnext = f
        .emit(b_loop, CfgOp::Sub(lp[0], c1))?
        .ok_or(CodegenError::MissingReturn)?;
    let lsum = f
        .emit(b_loop, CfgOp::Add(lp[1], lp[2]))?
        .ok_or(CodegenError::MissingReturn)?;
    let lsum2 = f
        .emit(b_loop, CfgOp::Add(lsum, lp[0]))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(
        b_loop,
        Terminator::Branch {
            cond: lc,
            then_block: b_loop,
            then_args: vec![lnext, lp[2], lsum2],
            else_block: b_exit,
            else_args: vec![lp[1]],
        },
    )?;

    let out = f.block_params(b_exit)?[0];
    f.terminate(b_exit, Terminator::Return(out))?;
    Ok(f)
}

fn gen_nested_loops(rng: &mut Rng, case_id: u64) -> Result<CfgFunction, CodegenError> {
    let mut f = CfgFunction::new(
        &[ValueType::I64, ValueType::I64, ValueType::I64],
        ValueType::I64,
    )?;
    let entry = f.entry_block();
    let p = f.block_params(entry)?.to_vec();
    let outer = f.create_block(&[ValueType::I64, ValueType::I64, ValueType::F64])?;
    let inner = f.create_block(&[ValueType::I64, ValueType::I64, ValueType::F64])?;
    let outer_latch = f.create_block(&[ValueType::I64, ValueType::I64, ValueType::F64])?;
    let exit = f.create_block(&[ValueType::I64, ValueType::F64])?;

    let c0 = f
        .emit(entry, CfgOp::IConst(0))?
        .ok_or(CodegenError::MissingReturn)?;
    let c1 = f
        .emit(entry, CfgOp::IConst(1))?
        .ok_or(CodegenError::MissingReturn)?;
    let n_out = f
        .emit(
            entry,
            CfgOp::IConst(i64::try_from(1 + (case_id % 3)).unwrap_or(2)),
        )?
        .ok_or(CodegenError::MissingReturn)?;
    let n_in = f
        .emit(
            entry,
            CfgOp::IConst(i64::try_from(1 + ((case_id / 3) % 3)).unwrap_or(2)),
        )?
        .ok_or(CodegenError::MissingReturn)?;
    let f0 = f
        .emit(entry, CfgOp::FConst(rng.fp_const()))?
        .ok_or(CodegenError::MissingReturn)?;
    let k = f
        .emit(entry, CfgOp::Xor(p[0], p[1]))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(
        entry,
        Terminator::Jump {
            target: outer,
            args: vec![n_out, p[2], f0],
        },
    )?;

    let op = f.block_params(outer)?.to_vec();
    let oc = f
        .emit(outer, CfgOp::ICmp(CfgCond::Gt, op[0], c0))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(
        outer,
        Terminator::Branch {
            cond: oc,
            then_block: inner,
            then_args: vec![n_in, op[1], op[2]],
            else_block: exit,
            else_args: vec![op[1], op[2]],
        },
    )?;

    let ip = f.block_params(inner)?.to_vec();
    let mut ii = vec![ip[0], ip[1], k, c0, c1, op[0]];
    let mut ifl = vec![ip[2], f0];
    for _ in 0..3 {
        emit_random_op(&mut f, inner, rng, &mut ii, &mut ifl, true)?;
    }
    let ic = f
        .emit(inner, CfgOp::ICmp(CfgCond::Gt, ip[0], c0))?
        .ok_or(CodegenError::MissingReturn)?;
    let in_next = f
        .emit(inner, CfgOp::Sub(ip[0], c1))?
        .ok_or(CodegenError::MissingReturn)?;
    let i_acc = ii[rng.range(ii.len())];
    let i_f = ifl[rng.range(ifl.len())];
    f.terminate(
        inner,
        Terminator::Branch {
            cond: ic,
            then_block: inner,
            then_args: vec![in_next, i_acc, i_f],
            else_block: outer_latch,
            else_args: vec![op[0], ip[1], ip[2]],
        },
    )?;

    let olp = f.block_params(outer_latch)?.to_vec();
    let onext = f
        .emit(outer_latch, CfgOp::Sub(olp[0], c1))?
        .ok_or(CodegenError::MissingReturn)?;
    let oacc = f
        .emit(outer_latch, CfgOp::Add(olp[1], k))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(
        outer_latch,
        Terminator::Jump {
            target: outer,
            args: vec![onext, oacc, olp[2]],
        },
    )?;

    let ep = f.block_params(exit)?.to_vec();
    let ef_bits = f
        .emit(exit, CfgOp::BitcastF64ToI64(ep[1]))?
        .ok_or(CodegenError::MissingReturn)?;
    let ret = f
        .emit(exit, CfgOp::Xor(ep[0], ef_bits))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(exit, Terminator::Return(ret))?;
    Ok(f)
}

fn gen_branch_cascade(rng: &mut Rng, _case_id: u64) -> Result<CfgFunction, CodegenError> {
    let mut f = CfgFunction::new(
        &[ValueType::I64, ValueType::I64, ValueType::I64],
        ValueType::I64,
    )?;
    let entry = f.entry_block();
    let p = f.block_params(entry)?.to_vec();
    let b1 = f.create_block(&[ValueType::I64])?;
    let b2 = f.create_block(&[ValueType::I64])?;
    let b3 = f.create_block(&[ValueType::I64])?;
    let b4 = f.create_block(&[ValueType::I64])?;
    let join = f.create_block(&[ValueType::I64, ValueType::F64])?;

    let c0 = f
        .emit(entry, CfgOp::IConst(0))?
        .ok_or(CodegenError::MissingReturn)?;
    let f1 = f
        .emit(entry, CfgOp::FConst(rng.fp_const()))?
        .ok_or(CodegenError::MissingReturn)?;
    let mut e_i = vec![p[0], p[1], p[2], c0];
    let mut e_f = vec![f1];
    for _ in 0..8 {
        emit_random_op(&mut f, entry, rng, &mut e_i, &mut e_f, true)?;
    }
    let cond0 = emit_random_cmp(&mut f, entry, rng, &e_i, &e_f)?;
    let v_a = e_i[rng.range(e_i.len())];
    let v_b = e_i[rng.range(e_i.len())];
    f.terminate(
        entry,
        Terminator::Branch {
            cond: cond0,
            then_block: b1,
            then_args: vec![v_a],
            else_block: b2,
            else_args: vec![v_b],
        },
    )?;

    for (blk, t_blk, e_blk) in [(b1, b3, b4), (b2, b4, b3)] {
        let bp = f.block_params(blk)?[0];
        let mut bi = vec![bp, p[0], p[1], p[2], c0];
        let mut bf = vec![f1];
        for _ in 0..5 {
            emit_random_op(&mut f, blk, rng, &mut bi, &mut bf, true)?;
        }
        let cond = emit_random_cmp(&mut f, blk, rng, &bi, &bf)?;
        let ta = bi[rng.range(bi.len())];
        let ea = bi[rng.range(bi.len())];
        f.terminate(
            blk,
            Terminator::Branch {
                cond,
                then_block: t_blk,
                then_args: vec![ta],
                else_block: e_blk,
                else_args: vec![ea],
            },
        )?;
    }

    for blk in [b3, b4] {
        let bp = f.block_params(blk)?[0];
        let mut bi = vec![bp, v_a, v_b, c0];
        let mut bf = vec![f1];
        for _ in 0..4 {
            emit_random_op(&mut f, blk, rng, &mut bi, &mut bf, true)?;
        }
        let ji = bi[rng.range(bi.len())];
        let jf = bf[rng.range(bf.len())];
        f.terminate(
            blk,
            Terminator::Jump {
                target: join,
                args: vec![ji, jf],
            },
        )?;
    }

    let jp = f.block_params(join)?.to_vec();
    let fb = f
        .emit(join, CfgOp::BitcastF64ToI64(jp[1]))?
        .ok_or(CodegenError::MissingReturn)?;
    let ret = f
        .emit(join, CfgOp::Add(jp[0], fb))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(join, Terminator::Return(ret))?;
    Ok(f)
}

fn gen_high_pressure(rng: &mut Rng, _case_id: u64) -> Result<CfgFunction, CodegenError> {
    let mut f = CfgFunction::new(
        &[ValueType::I64, ValueType::I64, ValueType::I64],
        ValueType::I64,
    )?;
    let entry = f.entry_block();
    let p = f.block_params(entry)?.to_vec();
    let b_mid = f.create_block(&[ValueType::I64])?;
    let b_alt = f.create_block(&[ValueType::I64])?;
    let b_end = f.create_block(&[ValueType::I64])?;

    let mut live_i = Vec::with_capacity(16);
    for idx in 0..16_usize {
        let k = f
            .emit(
                entry,
                CfgOp::IConst(i64::try_from(rng.next_u64() & 0xFFFF).unwrap_or(1)),
            )?
            .ok_or(CodegenError::MissingReturn)?;
        let src = p[idx % 3];
        let v = f
            .emit(entry, CfgOp::Add(src, k))?
            .ok_or(CodegenError::MissingReturn)?;
        live_i.push(v);
    }
    let mut live_f = Vec::with_capacity(16);
    for idx in 0..16_usize {
        let kf = f
            .emit(entry, CfgOp::FConst(rng.fp_const()))?
            .ok_or(CodegenError::MissingReturn)?;
        let src = live_i[idx];
        let sf = f
            .emit(entry, CfgOp::SCvtToF64(src))?
            .ok_or(CodegenError::MissingReturn)?;
        let vf = f
            .emit(entry, CfgOp::FAdd(sf, kf))?
            .ok_or(CodegenError::MissingReturn)?;
        live_f.push(vf);
    }
    let cond = emit_random_cmp(&mut f, entry, rng, &live_i, &live_f)?;
    f.terminate(
        entry,
        Terminator::Branch {
            cond,
            then_block: b_mid,
            then_args: vec![live_i[rng.range(live_i.len())]],
            else_block: b_alt,
            else_args: vec![live_i[rng.range(live_i.len())]],
        },
    )?;

    for blk in [b_mid, b_alt] {
        let mut acc = f.block_params(blk)?[0];
        for &v in &live_i {
            acc = f
                .emit(blk, CfgOp::Xor(acc, v))?
                .ok_or(CodegenError::MissingReturn)?;
        }
        let mut facc = live_f[0];
        for &fv in live_f.iter().skip(1) {
            facc = f
                .emit(blk, CfgOp::FAdd(facc, fv))?
                .ok_or(CodegenError::MissingReturn)?;
        }
        let fbits = f
            .emit(blk, CfgOp::BitcastF64ToI64(facc))?
            .ok_or(CodegenError::MissingReturn)?;
        let out = f
            .emit(blk, CfgOp::Add(acc, fbits))?
            .ok_or(CodegenError::MissingReturn)?;
        f.terminate(
            blk,
            Terminator::Jump {
                target: b_end,
                args: vec![out],
            },
        )?;
    }

    let ret = f.block_params(b_end)?[0];
    f.terminate(b_end, Terminator::Return(ret))?;
    Ok(f)
}

fn gen_mem_call_deopt(rng: &mut Rng, case_id: u64) -> Result<CfgFunction, CodegenError> {
    let mut f = CfgFunction::new(
        &[ValueType::I64, ValueType::I64, ValueType::I64],
        ValueType::I64,
    )?;
    let entry = f.entry_block();
    let p = f.block_params(entry)?.to_vec();
    let (mem_ptr, cb_ptr, x) = (p[0], p[1], p[2]);

    let mut ints = vec![x];
    let c0 = f
        .emit(entry, CfgOp::IConst(0))?
        .ok_or(CodegenError::MissingReturn)?;
    let c1 = f
        .emit(entry, CfgOp::IConst(1))?
        .ok_or(CodegenError::MissingReturn)?;
    ints.push(c0);
    ints.push(c1);
    let widths = [
        (CfgMemWidth::I8, 1_i32),
        (CfgMemWidth::I16, 2),
        (CfgMemWidth::I32, 4),
        (CfgMemWidth::I64, 8),
    ];
    let (w_load, w_sz) = widths[rng.range(widths.len())];
    let signed = rng.range(2) == 0;
    let load_off = i32::try_from(rng.range(MEM_LEN - usize::try_from(w_sz).unwrap_or(8)))
        .unwrap_or(0)
        - MEM_MID;
    let loaded = f
        .emit(
            entry,
            CfgOp::Load {
                addr: mem_ptr,
                offset: load_off,
                width: w_load,
                signed,
            },
        )?
        .ok_or(CodegenError::MissingReturn)?;
    ints.push(loaded);

    let f_off = i32::try_from(rng.range(MEM_LEN - 8)).unwrap_or(0) - MEM_MID;
    let floaded = f
        .emit(
            entry,
            CfgOp::LoadF64 {
                addr: mem_ptr,
                offset: f_off,
            },
        )?
        .ok_or(CodegenError::MissingReturn)?;
    let fconst = f
        .emit(entry, CfgOp::FConst(rng.fp_const()))?
        .ok_or(CodegenError::MissingReturn)?;
    let mut flts = vec![floaded, fconst];

    if case_id % 10 == 4 {
        // Trigger occasional deopt guard + safepoint path.
        let guard_cond = emit_random_cmp(&mut f, entry, rng, &ints, &flts)?;
        f.emit(
            entry,
            CfgOp::DeoptGuard {
                cond: guard_cond,
                deopt_id: u32::try_from(100 + (case_id % 900)).unwrap_or(100),
                live_values: vec![x, loaded, floaded],
            },
        )?;
    }
    f.emit(
        entry,
        CfgOp::Safepoint {
            id: u32::try_from(case_id & 0xFFFF).unwrap_or(1),
            live_roots: vec![mem_ptr, loaded],
        },
    )?;

    let a_arg = ints[rng.range(ints.len())];
    let b_arg = ints[rng.range(ints.len())];
    let cres = f
        .emit(
            entry,
            CfgOp::CallIndirect {
                target: cb_ptr,
                args: vec![a_arg, b_arg],
            },
        )?
        .ok_or(CodegenError::MissingReturn)?;
    ints.push(cres);
    emit_random_op(&mut f, entry, rng, &mut ints, &mut flts, true)?;

    let (w_store, ws_sz) = widths[rng.range(widths.len())];
    let store_off = i32::try_from(rng.range(MEM_LEN - usize::try_from(ws_sz).unwrap_or(8)))
        .unwrap_or(0)
        - MEM_MID;
    let sval = ints[rng.range(ints.len())];
    f.emit(
        entry,
        CfgOp::Store {
            addr: mem_ptr,
            offset: store_off,
            width: w_store,
            value: sval,
        },
    )?;
    let fs_off = i32::try_from(rng.range(MEM_LEN - 8)).unwrap_or(0) - MEM_MID;
    let fval = flts[rng.range(flts.len())];
    f.emit(
        entry,
        CfgOp::StoreF64 {
            addr: mem_ptr,
            offset: fs_off,
            value: fval,
        },
    )?;
    let ret = ints[rng.range(ints.len())];
    let fbits = f
        .emit(entry, CfgOp::BitcastF64ToI64(fval))?
        .ok_or(CodegenError::MissingReturn)?;
    let combined = f
        .emit(entry, CfgOp::Xor(ret, fbits))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(entry, Terminator::Return(combined))?;
    Ok(f)
}

fn build_isa(opt_level: &str) -> Result<cranelift_codegen::isa::OwnedTargetIsa, String> {
    let mut flag_builder = settings::builder();
    settings::Configurable::set(&mut flag_builder, "opt_level", opt_level)
        .map_err(|e| format!("set opt_level: {e}"))?;
    let isa_builder = cranelift_codegen::isa::lookup_by_name(&target_triple_str())
        .map_err(|e| format!("isa lookup: {e}"))?;
    isa_builder
        .finish(settings::Flags::new(flag_builder))
        .map_err(|e| format!("isa finish: {e}"))
}

fn target_triple_str() -> String {
    if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "aarch64-apple-darwin".to_owned()
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux")) {
        "aarch64-unknown-linux-gnu".to_owned()
    } else {
        "x86_64-unknown-linux-gnu".to_owned()
    }
}

fn run_batch(
    start_id: u64,
    count: usize,
    seed: u64,
    isa: cranelift_codegen::isa::OwnedTargetIsa,
    native_every: u64,
    native_count: &AtomicU64,
    builder_ctx: &mut FunctionBuilderContext,
) -> Result<(), String> {
    let builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
    let mut module = JITModule::new(builder);
    let mut ctx = module.make_context();
    let mut cases = Vec::with_capacity(count);
    let mut func_ids = Vec::with_capacity(count);
    let mut names = String::with_capacity(16);

    for idx in 0..count {
        let case_id = start_id + u64::try_from(idx).unwrap_or(0);
        let mut rng = Rng(seed ^ case_id.wrapping_mul(0xD6E8_FEB8_6659_FD93));
        let case =
            gen_case(&mut rng, case_id).map_err(|e| format!("case {case_id} gen_case: {e:?}"))?;
        names.clear();
        use std::fmt::Write;
        let _ = write!(&mut names, "f_{case_id}");
        let fid = translate_to_cranelift(&case.func, &mut module, &names, builder_ctx, &mut ctx)
            .map_err(|e| format!("case {case_id} translate: {e}"))?;
        cases.push((case_id, case));
        func_ids.push(fid);
    }

    module
        .finalize_definitions()
        .map_err(|e| format!("finalize_definitions: {e}"))?;

    for ((case_id, case), fid) in cases.iter().zip(func_ids.iter().copied()) {
        let cbs: &[(u64, EmuCallback)] = if case.has_cb {
            &[(CB_ADDR, emu_mix)]
        } else {
            &[]
        };
        let mut ir_mem = case.initial_mem;
        let mut ir_env = CfgEnv {
            memory: if case.has_mem {
                Some(&mut ir_mem)
            } else {
                None
            },
            memory_base: MEM_BASE,
            callbacks: cbs,
            safepoints: Vec::new(),
            max_steps: 200_000,
        };
        let expected = interpret_cfg(&case.func, &case.args, &mut ir_env)
            .map_err(|e| format!("case {case_id} interpret_cfg: {e:?}"))?;
        let (expected_ret, is_return) = match expected {
            CfgOutcome::Return(v) => (v, true),
            CfgOutcome::Deopt { deopt_id, .. } => (u64::from(deopt_id), false),
            CfgOutcome::Trap(code) => (u64::from(code), false),
        };

        // Cranelift execution.
        let mut cl_mem = case.initial_mem;
        let mut cl_args = case.args;
        if case.has_mem {
            let ptr = cl_mem.as_mut_ptr().expose_provenance();
            cl_args[0] = u64::try_from(ptr).unwrap_or(0) + u64::try_from(MEM_MID).unwrap_or(64);
        }
        if case.has_cb {
            let cb: extern "C" fn(u64, u64) -> u64 = host_mix;
            cl_args[1] = u64::try_from(cb as usize).unwrap_or(0);
        }
        let code_ptr = module.get_finalized_function(fid);
        // SAFETY: `translate_to_cranelift` emitted `extern "C" fn(u64, u64, u64) -> u64`
        // for the host ABI; `cl_mem` stays live across the call and `host_mix` matches.
        #[allow(unsafe_code)]
        let cl_fn: extern "C" fn(u64, u64, u64) -> u64 = unsafe { std::mem::transmute(code_ptr) };
        let cl_ret = cl_fn(cl_args[0], cl_args[1], cl_args[2]);
        if cl_ret != expected_ret {
            return Err(format!(
                "case {case_id} cranelift ret mismatch: cl={cl_ret:#x} ir={expected_ret:#x} args={:?}\nfunc={:#?}",
                case.args, case.func
            ));
        }
        if is_return && case.has_mem && cl_mem != ir_mem {
            return Err(format!("case {case_id} cranelift mem mismatch"));
        }

        // ae-codegen ARM64 emulator.
        let arm_cfg = compile_cfg(TargetArch::Arm64, &case.func)
            .map_err(|e| format!("case {case_id} compile arm64: {e:?}"))?;
        let arm_len = u32::try_from(arm_cfg.code.bytes().len()).unwrap_or(0);
        for sm in &arm_cfg.stack_maps {
            if sm.code_offset >= arm_len {
                return Err(format!(
                    "case {case_id} arm64 stackmap offset out of bounds"
                ));
            }
        }
        for dp in &arm_cfg.deopt_points {
            if dp.code_offset >= arm_len {
                return Err(format!("case {case_id} arm64 deopt offset out of bounds"));
            }
        }
        let mut arm_mem = case.initial_mem;
        let mut arm_env = EmuEnv {
            memory: if case.has_mem {
                Some(&mut arm_mem)
            } else {
                None
            },
            memory_base: MEM_BASE,
            callbacks: cbs,
            check_abi: true,
            max_steps: 200_000,
            fp_args: &[],
        };
        let arm_out = emulate_arm64(&arm_cfg.code, &case.args, &mut arm_env)
            .map_err(|e| format!("case {case_id} emu arm64: {e:?}"))?;
        if arm_out.ret != expected_ret {
            return Err(format!(
                "case {case_id} arm64 emu ret mismatch: arm={:#x} ir={expected_ret:#x} args={:?}",
                arm_out.ret, case.args
            ));
        }
        if is_return && case.has_mem && arm_mem != ir_mem {
            return Err(format!("case {case_id} arm64 emu mem mismatch"));
        }

        // ae-codegen x86-64 emulator.
        let x64_cfg = compile_cfg(TargetArch::X86_64, &case.func)
            .map_err(|e| format!("case {case_id} compile x64: {e:?}"))?;
        let mut x64_mem = case.initial_mem;
        let mut x64_env = EmuEnv {
            memory: if case.has_mem {
                Some(&mut x64_mem)
            } else {
                None
            },
            memory_base: MEM_BASE,
            callbacks: cbs,
            check_abi: true,
            max_steps: 200_000,
            fp_args: &[],
        };
        let x64_out = emulate_x86_64(&x64_cfg.code, &case.args, &mut x64_env)
            .map_err(|e| format!("case {case_id} emu x64: {e:?}"))?;
        if x64_out.ret != expected_ret {
            return Err(format!(
                "case {case_id} x64 emu ret mismatch: x64={:#x} ir={expected_ret:#x} args={:?}",
                x64_out.ret, case.args
            ));
        }
        if is_return && case.has_mem && x64_mem != ir_mem {
            return Err(format!("case {case_id} x64 emu mem mismatch"));
        }

        // Sampled native Apple Silicon ARM64 execution.
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "linux")))]
        if native_every > 0 && case_id % native_every == 0 {
            let mut nat_mem = case.initial_mem;
            let mut nat_args = case.args;
            if case.has_mem {
                let ptr = nat_mem.as_mut_ptr().expose_provenance();
                nat_args[0] =
                    u64::try_from(ptr).unwrap_or(0) + u64::try_from(MEM_MID).unwrap_or(64);
            }
            if case.has_cb {
                let cb: extern "C" fn(u64, u64) -> u64 = host_mix;
                nat_args[1] = u64::try_from(cb as usize).unwrap_or(0);
            }
            let published = PublishedCode::publish(&arm_cfg.code)
                .map_err(|e| format!("case {case_id} publish arm64: {e:?}"))?;
            // SAFETY: `compile_cfg(Arm64)` emits AAPCS64 code preserving
            // callee-saved regs and stack balance; `nat_mem` stays live and
            // `host_mix` matches the C ABI.
            #[allow(unsafe_code)]
            let nat_ret = unsafe { published.call(&nat_args) }
                .map_err(|e| format!("case {case_id} native call: {e:?}"))?;
            if nat_ret != expected_ret {
                return Err(format!(
                    "case {case_id} arm64 native ret mismatch: nat={nat_ret:#x} ir={expected_ret:#x}"
                ));
            }
            if is_return && case.has_mem && nat_mem != ir_mem {
                return Err(format!("case {case_id} arm64 native mem mismatch"));
            }
            native_count.fetch_add(1, Ordering::Relaxed);
        }
    }

    // SAFETY: No JIT function pointers from `module` escape `run_batch`.
    #[allow(unsafe_code)]
    unsafe {
        module.free_memory();
    }
    Ok(())
}

fn main() -> Result<(), String> {
    let cfg = parse_args()?;
    let start = Instant::now();
    let next_id = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicU64::new(0));
    let native_count = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicBool::new(false));
    let first_err = Arc::new(std::sync::Mutex::new(None::<String>));

    let mut handles = Vec::with_capacity(cfg.threads);
    for _ in 0..cfg.threads {
        let next_id = Arc::clone(&next_id);
        let done = Arc::clone(&done);
        let native_count = Arc::clone(&native_count);
        let failed = Arc::clone(&failed);
        let first_err = Arc::clone(&first_err);
        let iters = cfg.iters;
        let seed = cfg.seed;
        let opt_level = cfg.opt_level;
        let native_every = cfg.native_every;
        handles.push(thread::spawn(move || {
            let isa = match build_isa(opt_level) {
                Ok(isa) => isa,
                Err(err) => {
                    failed.store(true, Ordering::Relaxed);
                    if let Ok(mut slot) = first_err.lock() {
                        if slot.is_none() {
                            *slot = Some(err);
                        }
                    }
                    return;
                }
            };
            let mut builder_ctx = FunctionBuilderContext::new();
            while !failed.load(Ordering::Relaxed) {
                let batch_start =
                    next_id.fetch_add(u64::try_from(BATCH_SIZE).unwrap_or(2048), Ordering::Relaxed);
                if batch_start >= iters {
                    break;
                }
                let rem = iters - batch_start;
                let count = usize::try_from(rem.min(u64::try_from(BATCH_SIZE).unwrap_or(2048)))
                    .unwrap_or(BATCH_SIZE);
                if let Err(err) = run_batch(
                    batch_start,
                    count,
                    seed,
                    Arc::clone(&isa),
                    native_every,
                    &native_count,
                    &mut builder_ctx,
                ) {
                    failed.store(true, Ordering::Relaxed);
                    if let Ok(mut slot) = first_err.lock() {
                        if slot.is_none() {
                            *slot = Some(err);
                        }
                    }
                    break;
                }
                let prev = done.fetch_add(u64::try_from(count).unwrap_or(0), Ordering::Relaxed);
                let total_done = prev + u64::try_from(count).unwrap_or(0);
                if (prev / 250_000) != (total_done / 250_000) || total_done == iters {
                    eprintln!(
                        "progress: {total_done}/{iters} ({:.1}s, native={})",
                        start.elapsed().as_secs_f64(),
                        native_count.load(Ordering::Relaxed)
                    );
                }
            }
        }));
    }

    for h in handles {
        h.join().map_err(|_| "worker thread panicked".to_owned())?;
    }
    if let Ok(slot) = first_err.lock()
        && let Some(err) = slot.as_ref()
    {
        return Err(err.clone());
    }

    let elapsed = start.elapsed().as_secs_f64();
    let native_execs = native_count.load(Ordering::Relaxed);
    let receipt = format!(
        "{{\n  \"oracle\": \"cranelift-0.139.0\",\n  \"opt_level\": \"{}\",\n  \"seed\": \"{:#x}\",\n  \"iters\": {},\n  \"mismatches\": 0,\n  \"native_arm64_execs\": {},\n  \"elapsed_secs\": {:.3}\n}}\n",
        cfg.opt_level, cfg.seed, cfg.iters, native_execs, elapsed
    );
    print!("{receipt}");
    if let Some(path) = cfg.out_path {
        std::fs::write(&path, &receipt).map_err(|e| format!("write {path}: {e}"))?;
    }
    Ok(())
}
