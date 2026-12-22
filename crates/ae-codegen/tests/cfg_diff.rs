//! CFG SSA compiler core tests (JS-20b): blocks, branches, loops, block-param
//! cycles, split-range register allocation, FP register class, stack maps,
//! deopt metadata, and randomized differential checking against `interpret_cfg`,
//! `emulate_arm64`, `emulate_x86_64`, and native Apple Silicon ARM64 execution.

use ae_codegen::{
    CfgCond, CfgEnv, CfgFunction, CfgMemWidth, CfgOp, CfgOutcome, CodegenError, EmuCallback,
    EmuEnv, PhysicalHome, TargetArch, Terminator, ValueType, compile_cfg, emulate_arm64,
    emulate_x86_64, interpret_cfg,
};

const MEM_BASE: u64 = 0x0040_0000;
const CB_ADDR: u64 = 0x0080_0000;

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
        usize::try_from(self.next_u64() % (n as u64)).unwrap_or(0)
    }
}

extern "C" fn host_mix(a: u64, b: u64) -> u64 {
    a.wrapping_mul(17).wrapping_add(b ^ 0xA5A5)
}

fn emu_mix(args: &[u64]) -> u64 {
    host_mix(args[0], args[1])
}

fn assert_all_agree(
    func: &CfgFunction,
    args: &[u64],
    initial_mem: &[u8],
    has_cb: bool,
) -> Result<(), CodegenError> {
    let callbacks: &[(u64, EmuCallback)] = if has_cb { &[(CB_ADDR, emu_mix)] } else { &[] };
    let mut ir_mem = initial_mem.to_vec();
    let mut ir_env = CfgEnv {
        memory: if ir_mem.is_empty() {
            None
        } else {
            Some(&mut ir_mem)
        },
        memory_base: MEM_BASE,
        callbacks,
        safepoints: Vec::new(),
        max_steps: 200_000,
    };
    let expected = interpret_cfg(func, args, &mut ir_env)?;

    let arm_cfg = compile_cfg(TargetArch::Arm64, func)?;
    let mut arm_mem = initial_mem.to_vec();
    let mut arm_env = EmuEnv {
        memory: if arm_mem.is_empty() {
            None
        } else {
            Some(&mut arm_mem)
        },
        memory_base: MEM_BASE,
        callbacks,
        check_abi: true,
        max_steps: 200_000,
        fp_args: &[],
    };
    let arm_out = emulate_arm64(&arm_cfg.code, args, &mut arm_env)?;

    let x64_cfg = compile_cfg(TargetArch::X86_64, func)?;
    let mut x64_mem = initial_mem.to_vec();
    let mut x64_env = EmuEnv {
        memory: if x64_mem.is_empty() {
            None
        } else {
            Some(&mut x64_mem)
        },
        memory_base: MEM_BASE,
        callbacks,
        check_abi: true,
        max_steps: 200_000,
        fp_args: &[],
    };
    let x64_out = emulate_x86_64(&x64_cfg.code, args, &mut x64_env)?;

    match expected {
        CfgOutcome::Return(val) => {
            assert_eq!(arm_out.ret, val, "arm64 emu return mismatch");
            assert_eq!(x64_out.ret, val, "x86-64 emu return mismatch");
            assert_eq!(arm_mem, ir_mem, "arm64 emu mem mismatch");
            assert_eq!(x64_mem, ir_mem, "x86-64 emu mem mismatch");
            #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "linux")))]
            {
                let mut native_mem = initial_mem.to_vec();
                let mut native_args = args.to_vec();
                if !native_args.is_empty() && !native_mem.is_empty() {
                    let addr = native_mem.as_mut_ptr().expose_provenance();
                    native_args[0] = u64::try_from(addr).unwrap_or(0);
                }
                if has_cb && native_args.len() >= 2 {
                    let cb: extern "C" fn(u64, u64) -> u64 = host_mix;
                    native_args[1] = u64::try_from(cb as usize).unwrap_or(0);
                }
                let published = ae_codegen::PublishedCode::publish(&arm_cfg.code)?;
                // SAFETY: `compile_cfg(Arm64)` emits AAPCS64 code preserving
                // callee-saved registers and stack balance; `native_mem` stays
                // live across the call and `host_mix` matches the C ABI.
                #[allow(unsafe_code)]
                let native_ret = unsafe { published.call(&native_args)? };
                assert_eq!(native_ret, val, "arm64 native return mismatch");
                assert_eq!(native_mem, ir_mem, "arm64 native mem mismatch");
            }
        }
        CfgOutcome::Deopt { deopt_id, .. } => {
            assert_eq!(arm_out.ret, u64::from(deopt_id), "arm64 deopt id mismatch");
            assert_eq!(x64_out.ret, u64::from(deopt_id), "x86-64 deopt id mismatch");
        }
        CfgOutcome::Trap(code) => {
            assert_eq!(arm_out.ret, u64::from(code), "arm64 trap mismatch");
            assert_eq!(x64_out.ret, u64::from(code), "x86-64 trap mismatch");
        }
    }
    Ok(())
}

#[test]
fn cfg_loop_with_parallel_param_swap_cycle() -> Result<(), CodegenError> {
    // Computes Fibonacci(n) by swapping `(a, b) -> (b, a + b)` via block params.
    let mut f = CfgFunction::new(&[ValueType::I64], ValueType::I64)?;
    let entry = f.entry_block();
    let n = f.block_params(entry)?[0];
    let zero = f
        .emit(entry, CfgOp::IConst(0))?
        .ok_or(CodegenError::MissingReturn)?;
    let one = f
        .emit(entry, CfgOp::IConst(1))?
        .ok_or(CodegenError::MissingReturn)?;
    let loop_blk = f.create_block(&[ValueType::I64, ValueType::I64, ValueType::I64])?;
    let exit_blk = f.create_block(&[ValueType::I64])?;
    f.terminate(
        entry,
        Terminator::Jump {
            target: loop_blk,
            args: vec![n, zero, one],
        },
    )?;
    let lp = f.block_params(loop_blk)?.to_vec();
    let (cnt, a, b) = (lp[0], lp[1], lp[2]);
    let cond = f
        .emit(loop_blk, CfgOp::ICmp(CfgCond::Gt, cnt, zero))?
        .ok_or(CodegenError::MissingReturn)?;
    let next_cnt = f
        .emit(loop_blk, CfgOp::Sub(cnt, one))?
        .ok_or(CodegenError::MissingReturn)?;
    let next_b = f
        .emit(loop_blk, CfgOp::Add(a, b))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(
        loop_blk,
        Terminator::Branch {
            cond,
            then_block: loop_blk,
            then_args: vec![next_cnt, b, next_b],
            else_block: exit_blk,
            else_args: vec![a],
        },
    )?;
    let out = f.block_params(exit_blk)?[0];
    f.terminate(exit_blk, Terminator::Return(out))?;

    for n_val in [0_u64, 1, 2, 5, 10, 20, 40] {
        assert_all_agree(&f, &[n_val], &[], false)?;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
#[test]
fn cfg_split_range_pressure_fp_regs_calls_safepoints_and_deopt() -> Result<(), CodegenError> {
    // Forces register pressure + live-across-call splitting + FP ops + safepoint + deopt guard.
    let mut f = CfgFunction::new(
        &[ValueType::I64, ValueType::I64, ValueType::I64],
        ValueType::I64,
    )?;
    let entry = f.entry_block();
    let params = f.block_params(entry)?.to_vec();
    let (mem_ptr, cb_ptr, x) = (params[0], params[1], params[2]);

    // Hold 18 live I64 values across an indirect call + safepoint + deopt guard.
    let mut live = Vec::new();
    for i in 0..18_i64 {
        let c = f
            .emit(entry, CfgOp::IConst(i * 13 + 7))?
            .ok_or(CodegenError::MissingReturn)?;
        let v = f
            .emit(entry, CfgOp::Add(x, c))?
            .ok_or(CodegenError::MissingReturn)?;
        live.push(v);
    }
    // Keep 6 live F64 values in FPR class simultaneously.
    let mut flive = Vec::new();
    for i in 0..6_i64 {
        let fv = f
            .emit(
                entry,
                CfgOp::SCvtToF64(live[usize::try_from(i).unwrap_or(0)]),
            )?
            .ok_or(CodegenError::MissingReturn)?;
        let sum = if i == 0 {
            fv
        } else {
            f.emit(
                entry,
                CfgOp::FAdd(fv, flive[usize::try_from(i - 1).unwrap_or(0)]),
            )?
            .ok_or(CodegenError::MissingReturn)?
        };
        flive.push(sum);
    }
    // Guard: deopt with code 777 when x == 999.
    let bad = f
        .emit(entry, CfgOp::IConst(999))?
        .ok_or(CodegenError::MissingReturn)?;
    let ok = f
        .emit(entry, CfgOp::ICmp(CfgCond::Ne, x, bad))?
        .ok_or(CodegenError::MissingReturn)?;
    f.emit(
        entry,
        CfgOp::DeoptGuard {
            cond: ok,
            deopt_id: 777,
            live_values: vec![live[0], live[1], flive[5]],
        },
    )?;
    f.emit(
        entry,
        CfgOp::Safepoint {
            id: 42,
            live_roots: vec![mem_ptr, live[3], live[17]],
        },
    )?;
    let call_res = f
        .emit(
            entry,
            CfgOp::CallIndirect {
                target: cb_ptr,
                args: vec![live[2], live[5]],
            },
        )?
        .ok_or(CodegenError::MissingReturn)?;
    let mut acc = call_res;
    for &v in &live {
        acc = f
            .emit(entry, CfgOp::Xor(acc, v))?
            .ok_or(CodegenError::MissingReturn)?;
    }
    let fsum_i = f
        .emit(entry, CfgOp::FCvtToS64(flive[5]))?
        .ok_or(CodegenError::MissingReturn)?;
    acc = f
        .emit(entry, CfgOp::Add(acc, fsum_i))?
        .ok_or(CodegenError::MissingReturn)?;
    f.emit(
        entry,
        CfgOp::Store {
            addr: mem_ptr,
            offset: 8,
            width: CfgMemWidth::I64,
            value: acc,
        },
    )?;
    f.emit(
        entry,
        CfgOp::StoreF64 {
            addr: mem_ptr,
            offset: 16,
            value: flive[5],
        },
    )?;
    f.terminate(entry, Terminator::Return(acc))?;

    let arm = compile_cfg(TargetArch::Arm64, &f)?;
    let x64 = compile_cfg(TargetArch::X86_64, &f)?;
    assert!(arm.split_count > 0, "expected real splits on arm64");
    assert!(x64.split_count > 0, "expected real splits on x86-64");
    assert_eq!(arm.stack_maps.len(), 1);
    assert_eq!(arm.stack_maps[0].live_roots.len(), 3);
    assert_eq!(arm.deopt_points.len(), 1);
    assert_eq!(arm.deopt_points[0].deopt_id, 777);
    assert_eq!(arm.deopt_points[0].live_values.len(), 3);
    // Verify F64 live value stayed in FPR class (or spilled to stack, never GPR).
    assert!(
        matches!(
            arm.deopt_points[0].live_values[2].home,
            PhysicalHome::Fpr(_) | PhysicalHome::StackSlot(_)
        ),
        "F64 deopt value must not live in GPR"
    );

    let mem = [0_u8; 64];
    assert_all_agree(&f, &[MEM_BASE, CB_ADDR, 12], &mem, true)?;
    assert_all_agree(&f, &[MEM_BASE, CB_ADDR, 999], &mem, true)?;
    Ok(())
}

#[test]
fn cfg_randomized_differential_suite() -> Result<(), CodegenError> {
    let mut rng = Rng(0x2026_1222_C0DE_20B0);
    let iters = std::env::var("AUX_CFG_FUZZ_ITERS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(500);
    for case in 0..iters {
        let f = gen_random_cfg(&mut rng, case)?;
        let args = [rng.next_u64(), rng.next_u64(), rng.next_u64()];
        assert_all_agree(&f, &args, &[], false)?;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn gen_random_cfg(rng: &mut Rng, case: u64) -> Result<CfgFunction, CodegenError> {
    let mut f = CfgFunction::new(
        &[ValueType::I64, ValueType::I64, ValueType::I64],
        ValueType::I64,
    )?;
    let entry = f.entry_block();
    let p = f.block_params(entry)?.to_vec();
    let b_then = f.create_block(&[ValueType::I64])?;
    let b_else = f.create_block(&[ValueType::I64])?;
    let b_join = f.create_block(&[ValueType::I64, ValueType::F64])?;
    let b_loop = f.create_block(&[ValueType::I64, ValueType::I64])?;
    let b_exit = f.create_block(&[ValueType::I64])?;

    let mut ints = p.clone();
    let mut flts = Vec::new();
    let c0 = f
        .emit(entry, CfgOp::IConst(0))?
        .ok_or(CodegenError::MissingReturn)?;
    let c1 = f
        .emit(entry, CfgOp::IConst(1))?
        .ok_or(CodegenError::MissingReturn)?;
    let c5 = f
        .emit(
            entry,
            CfgOp::IConst(i64::try_from(1 + (case % 6)).unwrap_or(3)),
        )?
        .ok_or(CodegenError::MissingReturn)?;
    let fa = f
        .emit(
            entry,
            CfgOp::FConst(f64::from(i32::try_from(1 + (case % 17)).unwrap_or(3)).to_bits()),
        )?
        .ok_or(CodegenError::MissingReturn)?;
    let fb = f
        .emit(
            entry,
            CfgOp::FConst(f64::from(i32::try_from(2 + (case % 11)).unwrap_or(5)).to_bits()),
        )?
        .ok_or(CodegenError::MissingReturn)?;
    ints.push(c0);
    ints.push(c1);
    flts.push(fa);
    flts.push(fb);

    for _ in 0..8 {
        emit_random_op(&mut f, entry, rng, &mut ints, &mut flts)?;
    }
    let cond = emit_random_cmp(&mut f, entry, rng, &ints, &flts)?;
    let ta = ints[rng.range(ints.len())];
    let ea = ints[rng.range(ints.len())];
    f.terminate(
        entry,
        Terminator::Branch {
            cond,
            then_block: b_then,
            then_args: vec![ta],
            else_block: b_else,
            else_args: vec![ea],
        },
    )?;

    for (blk, base_f) in [(b_then, fa), (b_else, fb)] {
        let mut bi = vec![f.block_params(blk)?[0], c0, c1];
        let mut bf = vec![base_f, fb];
        for _ in 0..5 {
            emit_random_op(&mut f, blk, rng, &mut bi, &mut bf)?;
        }
        let j_i = bi[rng.range(bi.len())];
        let j_f = bf[rng.range(bf.len())];
        f.terminate(
            blk,
            Terminator::Jump {
                target: b_join,
                args: vec![j_i, j_f],
            },
        )?;
    }

    let jp = f.block_params(b_join)?.to_vec();
    let j_cvt = f
        .emit(b_join, CfgOp::FCvtToS64(jp[1]))?
        .ok_or(CodegenError::MissingReturn)?;
    let j_acc = f
        .emit(b_join, CfgOp::Xor(jp[0], j_cvt))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(
        b_join,
        Terminator::Jump {
            target: b_loop,
            args: vec![c5, j_acc],
        },
    )?;

    let lp = f.block_params(b_loop)?.to_vec();
    let lcond = f
        .emit(b_loop, CfgOp::ICmp(CfgCond::Gt, lp[0], c0))?
        .ok_or(CodegenError::MissingReturn)?;
    let lnext = f
        .emit(b_loop, CfgOp::Sub(lp[0], c1))?
        .ok_or(CodegenError::MissingReturn)?;
    let lacc = f
        .emit(b_loop, CfgOp::Add(lp[1], lp[0]))?
        .ok_or(CodegenError::MissingReturn)?;
    f.terminate(
        b_loop,
        Terminator::Branch {
            cond: lcond,
            then_block: b_loop,
            then_args: vec![lnext, lacc],
            else_block: b_exit,
            else_args: vec![lp[1]],
        },
    )?;

    let ret = f.block_params(b_exit)?[0];
    f.terminate(b_exit, Terminator::Return(ret))?;
    Ok(f)
}

fn emit_random_op(
    f: &mut CfgFunction,
    blk: ae_codegen::BlockId,
    rng: &mut Rng,
    ints: &mut Vec<ae_codegen::CfgVal>,
    flts: &mut Vec<ae_codegen::CfgVal>,
) -> Result<(), CodegenError> {
    let a = ints[rng.range(ints.len())];
    let b = ints[rng.range(ints.len())];
    let fa = flts[rng.range(flts.len())];
    let fb = flts[rng.range(flts.len())];
    match rng.range(13) {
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
        11 => push_f(f, blk, CfgOp::FNeg(fa), flts),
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

fn emit_random_cmp(
    f: &mut CfgFunction,
    blk: ae_codegen::BlockId,
    rng: &mut Rng,
    ints: &[ae_codegen::CfgVal],
    flts: &[ae_codegen::CfgVal],
) -> Result<ae_codegen::CfgVal, CodegenError> {
    let conds = [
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
    let c = conds[rng.range(conds.len())];
    let op = if rng.range(3) == 0 && flts.len() >= 2 {
        CfgOp::FCmp(c, flts[rng.range(flts.len())], flts[rng.range(flts.len())])
    } else {
        CfgOp::ICmp(c, ints[rng.range(ints.len())], ints[rng.range(ints.len())])
    };
    f.emit(blk, op)?.ok_or(CodegenError::MissingReturn)
}

fn push_i(
    f: &mut CfgFunction,
    blk: ae_codegen::BlockId,
    op: CfgOp,
    ints: &mut Vec<ae_codegen::CfgVal>,
) -> Result<(), CodegenError> {
    let v = f.emit(blk, op)?.ok_or(CodegenError::MissingReturn)?;
    ints.push(v);
    Ok(())
}

fn push_f(
    f: &mut CfgFunction,
    blk: ae_codegen::BlockId,
    op: CfgOp,
    flts: &mut Vec<ae_codegen::CfgVal>,
) -> Result<(), CodegenError> {
    let v = f.emit(blk, op)?.ok_or(CodegenError::MissingReturn)?;
    flts.push(v);
    Ok(())
}

#[allow(clippy::too_many_lines)]
#[test]
fn cfg_edge_values_fp_cmp_fcvt_bitcast_and_mem_widths() -> Result<(), CodegenError> {
    let cases = [
        f64::NAN.to_bits(),
        (-0.0_f64).to_bits(),
        0.0_f64.to_bits(),
        f64::INFINITY.to_bits(),
        f64::NEG_INFINITY.to_bits(),
        0x43E0_0000_0000_0000_u64,
        0xC3E0_0000_0000_0000_u64,
        (-3.75_f64).to_bits(),
        42.9_f64.to_bits(),
    ];
    let conds = [
        CfgCond::Eq,
        CfgCond::Ne,
        CfgCond::Lt,
        CfgCond::Le,
        CfgCond::Gt,
        CfgCond::Ge,
    ];
    for &cond in &conds {
        for &lhs in &cases {
            for &rhs in &cases {
                let mut f = CfgFunction::new(&[ValueType::I64, ValueType::I64], ValueType::I64)?;
                let e = f.entry_block();
                let p = f.block_params(e)?.to_vec();
                let fl = f
                    .emit(e, CfgOp::BitcastI64ToF64(p[0]))?
                    .ok_or(CodegenError::MissingReturn)?;
                let fr = f
                    .emit(e, CfgOp::BitcastI64ToF64(p[1]))?
                    .ok_or(CodegenError::MissingReturn)?;
                let cmp = f
                    .emit(e, CfgOp::FCmp(cond, fl, fr))?
                    .ok_or(CodegenError::MissingReturn)?;
                let neg = f
                    .emit(e, CfgOp::FNeg(fl))?
                    .ok_or(CodegenError::MissingReturn)?;
                let abs = f
                    .emit(e, CfgOp::FAbs(neg))?
                    .ok_or(CodegenError::MissingReturn)?;
                let root = f
                    .emit(e, CfgOp::FSqrt(abs))?
                    .ok_or(CodegenError::MissingReturn)?;
                let quot = f
                    .emit(e, CfgOp::FDiv(fl, fr))?
                    .ok_or(CodegenError::MissingReturn)?;
                let sat = f
                    .emit(e, CfgOp::FCvtToS64(fl))?
                    .ok_or(CodegenError::MissingReturn)?;
                let root_bits = f
                    .emit(e, CfgOp::BitcastF64ToI64(root))?
                    .ok_or(CodegenError::MissingReturn)?;
                let quot_bits = f
                    .emit(e, CfgOp::BitcastF64ToI64(quot))?
                    .ok_or(CodegenError::MissingReturn)?;
                let mix1 = f
                    .emit(e, CfgOp::Xor(sat, root_bits))?
                    .ok_or(CodegenError::MissingReturn)?;
                let mix2 = f
                    .emit(e, CfgOp::Xor(mix1, quot_bits))?
                    .ok_or(CodegenError::MissingReturn)?;
                let out = f
                    .emit(e, CfgOp::Add(mix2, cmp))?
                    .ok_or(CodegenError::MissingReturn)?;
                f.terminate(e, Terminator::Return(out))?;
                // Compare IR vs ARM64 emulator vs x86-64 emulator vs native on NaN/Inf/-0.0.
                // Skip strict bit comparison of NaN payload for FSqrt/FDiv only when NaN occurs,
                // by testing FCmp and FCvtToS64 exactly first.
                let mut f_cmp =
                    CfgFunction::new(&[ValueType::I64, ValueType::I64], ValueType::I64)?;
                let ce = f_cmp.entry_block();
                let cp = f_cmp.block_params(ce)?.to_vec();
                let cfl = f_cmp
                    .emit(ce, CfgOp::BitcastI64ToF64(cp[0]))?
                    .ok_or(CodegenError::MissingReturn)?;
                let cfr = f_cmp
                    .emit(ce, CfgOp::BitcastI64ToF64(cp[1]))?
                    .ok_or(CodegenError::MissingReturn)?;
                let c_res = f_cmp
                    .emit(ce, CfgOp::FCmp(cond, cfl, cfr))?
                    .ok_or(CodegenError::MissingReturn)?;
                let c_sat = f_cmp
                    .emit(ce, CfgOp::FCvtToS64(cfl))?
                    .ok_or(CodegenError::MissingReturn)?;
                let c_abs = f_cmp
                    .emit(ce, CfgOp::FAbs(cfl))?
                    .ok_or(CodegenError::MissingReturn)?;
                let c_abits = f_cmp
                    .emit(ce, CfgOp::BitcastF64ToI64(c_abs))?
                    .ok_or(CodegenError::MissingReturn)?;
                let c_mix = f_cmp
                    .emit(ce, CfgOp::Xor(c_sat, c_abits))?
                    .ok_or(CodegenError::MissingReturn)?;
                let c_out = f_cmp
                    .emit(ce, CfgOp::Add(c_mix, c_res))?
                    .ok_or(CodegenError::MissingReturn)?;
                f_cmp.terminate(ce, Terminator::Return(c_out))?;
                assert_all_agree(&f_cmp, &[lhs, rhs], &[], false)?;
                // Exercise FSqrt/FDiv/FNeg on finite non-NaN pairs where bit results are exact.
                if !f64::from_bits(lhs).is_nan()
                    && !f64::from_bits(rhs).is_nan()
                    && f64::from_bits(rhs) != 0.0
                    && !f64::from_bits(lhs).is_infinite()
                    && !f64::from_bits(rhs).is_infinite()
                {
                    assert_all_agree(&f, &[lhs, rhs], &[], false)?;
                } else {
                    f.validate()?;
                }
            }
        }
    }

    // Exercise signed/unsigned I8/I16/I32/I64 loads/stores with negative + positive offsets.
    let mut mem = [0_u8; 64];
    for (i, slot) in mem.iter_mut().enumerate() {
        *slot = u8::try_from((i * 37 + 0x81) & 0xFF).unwrap_or(0);
    }
    for (width, signed) in [
        (CfgMemWidth::I8, false),
        (CfgMemWidth::I8, true),
        (CfgMemWidth::I16, false),
        (CfgMemWidth::I16, true),
        (CfgMemWidth::I32, false),
        (CfgMemWidth::I32, true),
        (CfgMemWidth::I64, false),
    ] {
        let mut f = CfgFunction::new(&[ValueType::I64, ValueType::I64], ValueType::I64)?;
        let e = f.entry_block();
        let p = f.block_params(e)?.to_vec();
        let base = f
            .emit(e, CfgOp::IConst(32))?
            .ok_or(CodegenError::MissingReturn)?;
        let ptr = f
            .emit(e, CfgOp::Add(p[0], base))?
            .ok_or(CodegenError::MissingReturn)?;
        let loaded = f
            .emit(
                e,
                CfgOp::Load {
                    addr: ptr,
                    offset: -16,
                    width,
                    signed,
                },
            )?
            .ok_or(CodegenError::MissingReturn)?;
        f.emit(
            e,
            CfgOp::Store {
                addr: ptr,
                offset: 8,
                width,
                value: p[1],
            },
        )?;
        let fl = f
            .emit(
                e,
                CfgOp::LoadF64 {
                    addr: ptr,
                    offset: -8,
                },
            )?
            .ok_or(CodegenError::MissingReturn)?;
        f.emit(
            e,
            CfgOp::StoreF64 {
                addr: ptr,
                offset: 16,
                value: fl,
            },
        )?;
        let out = f
            .emit(e, CfgOp::Xor(loaded, p[1]))?
            .ok_or(CodegenError::MissingReturn)?;
        f.terminate(e, Terminator::Return(out))?;
        assert_all_agree(&f, &[MEM_BASE, 0xFFFF_80FE_7F01_23C4], &mem, false)?;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
#[test]
fn cfg_trap_metadata_alias_call_and_fpr_pressure() -> Result<(), CodegenError> {
    // 1. Trap outcome matches across IR, ARM64 emu, x86-64 emu.
    let mut ft = CfgFunction::new(&[ValueType::I64], ValueType::I64)?;
    let te = ft.entry_block();
    let tx = ft.block_params(te)?[0];
    let c0 = ft
        .emit(te, CfgOp::IConst(0))?
        .ok_or(CodegenError::MissingReturn)?;
    let tcond = ft
        .emit(te, CfgOp::ICmp(CfgCond::Eq, tx, c0))?
        .ok_or(CodegenError::MissingReturn)?;
    let t_ok = ft.create_block(&[])?;
    let t_bad = ft.create_block(&[])?;
    ft.terminate(
        te,
        Terminator::Branch {
            cond: tcond,
            then_block: t_bad,
            then_args: Vec::new(),
            else_block: t_ok,
            else_args: Vec::new(),
        },
    )?;
    ft.terminate(t_bad, Terminator::Trap(55))?;
    ft.terminate(t_ok, Terminator::Return(tx))?;
    assert_all_agree(&ft, &[0], &[], false)?;
    assert_all_agree(&ft, &[9], &[], false)?;

    // 2. High FPR pressure (>20 live F64s) forces FPR-class split/spill + alias-swap indirect call.
    let mut fp = CfgFunction::new(
        &[ValueType::I64, ValueType::I64, ValueType::I64],
        ValueType::I64,
    )?;
    let e = fp.entry_block();
    let p = fp.block_params(e)?.to_vec();
    let mut flive = Vec::new();
    for i in 0..24_i64 {
        let fc = fp
            .emit(
                e,
                CfgOp::FConst(f64::from(i32::try_from(i + 1).unwrap_or(1)).to_bits()),
            )?
            .ok_or(CodegenError::MissingReturn)?;
        let sv = fp
            .emit(e, CfgOp::SCvtToF64(p[2]))?
            .ok_or(CodegenError::MissingReturn)?;
        let v = fp
            .emit(e, CfgOp::FAdd(fc, sv))?
            .ok_or(CodegenError::MissingReturn)?;
        flive.push(v);
    }
    let cres = fp
        .emit(
            e,
            CfgOp::CallIndirect {
                target: p[1],
                args: vec![p[2], p[0]],
            },
        )?
        .ok_or(CodegenError::MissingReturn)?;
    let mut acc = flive[0];
    for &fv in flive.iter().skip(1) {
        acc = fp
            .emit(e, CfgOp::FAdd(acc, fv))?
            .ok_or(CodegenError::MissingReturn)?;
    }
    let fbits = fp
        .emit(e, CfgOp::BitcastF64ToI64(acc))?
        .ok_or(CodegenError::MissingReturn)?;
    let out = fp
        .emit(e, CfgOp::Xor(cres, fbits))?
        .ok_or(CodegenError::MissingReturn)?;
    fp.terminate(e, Terminator::Return(out))?;

    let arm = compile_cfg(TargetArch::Arm64, &fp)?;
    let x64 = compile_cfg(TargetArch::X86_64, &fp)?;
    assert!(arm.split_count > 0 && x64.split_count > 0);
    assert_all_agree(&fp, &[11, CB_ADDR, 23], &[], true)?;

    // 3. StackMap and DeoptPoint offsets lie strictly within emitted code bounds.
    let mut fm = CfgFunction::new(&[ValueType::I64], ValueType::I64)?;
    let me = fm.entry_block();
    let mx = fm.block_params(me)?[0];
    let mc = fm
        .emit(me, CfgOp::IConst(1))?
        .ok_or(CodegenError::MissingReturn)?;
    let mf = fm
        .emit(me, CfgOp::SCvtToF64(mx))?
        .ok_or(CodegenError::MissingReturn)?;
    fm.emit(
        me,
        CfgOp::DeoptGuard {
            cond: mc,
            deopt_id: 91,
            live_values: vec![mx, mf],
        },
    )?;
    fm.emit(
        me,
        CfgOp::Safepoint {
            id: 7,
            live_roots: vec![mx],
        },
    )?;
    fm.terminate(me, Terminator::Return(mx))?;
    for arch in [TargetArch::Arm64, TargetArch::X86_64] {
        let compiled = compile_cfg(arch, &fm)?;
        let len = u32::try_from(compiled.code.bytes().len()).unwrap_or(0);
        assert_eq!(compiled.stack_maps.len(), 1);
        assert!(compiled.stack_maps[0].code_offset < len);
        assert_eq!(compiled.stack_maps[0].id, 7);
        assert_eq!(compiled.deopt_points.len(), 1);
        assert!(compiled.deopt_points[0].code_offset < len);
        assert_eq!(compiled.deopt_points[0].deopt_id, 91);
    }
    Ok(())
}

#[test]
fn cfg_invalid_ssa_is_rejected() -> Result<(), CodegenError> {
    // Missing terminator.
    let f_missing = CfgFunction::new(&[ValueType::I64], ValueType::I64)?;
    assert!(compile_cfg(TargetArch::Arm64, &f_missing).is_err());

    // Wrong block arg arity.
    let mut f_arity = CfgFunction::new(&[ValueType::I64], ValueType::I64)?;
    let e = f_arity.entry_block();
    let b = f_arity.create_block(&[ValueType::I64, ValueType::I64])?;
    let p = f_arity.block_params(e)?[0];
    f_arity.terminate(
        e,
        Terminator::Jump {
            target: b,
            args: vec![p],
        },
    )?;
    let bp = f_arity.block_params(b)?[0];
    f_arity.terminate(b, Terminator::Return(bp))?;
    assert!(compile_cfg(TargetArch::Arm64, &f_arity).is_err());

    // Wrong block arg type (F64 passed where I64 expected).
    let mut f_ty = CfgFunction::new(&[ValueType::I64], ValueType::I64)?;
    let te = f_ty.entry_block();
    let tb = f_ty.create_block(&[ValueType::I64])?;
    let fc = f_ty
        .emit(te, CfgOp::FConst(0))?
        .ok_or(CodegenError::MissingReturn)?;
    f_ty.terminate(
        te,
        Terminator::Jump {
            target: tb,
            args: vec![fc],
        },
    )?;
    let tbp = f_ty.block_params(tb)?[0];
    f_ty.terminate(tb, Terminator::Return(tbp))?;
    assert!(compile_cfg(TargetArch::Arm64, &f_ty).is_err());

    // Use does not dominate def.
    let mut f_dom = CfgFunction::new(&[ValueType::I64], ValueType::I64)?;
    let de = f_dom.entry_block();
    let d1 = f_dom.create_block(&[])?;
    let d2 = f_dom.create_block(&[])?;
    let dp = f_dom.block_params(de)?[0];
    f_dom.terminate(
        de,
        Terminator::Branch {
            cond: dp,
            then_block: d1,
            then_args: Vec::new(),
            else_block: d2,
            else_args: Vec::new(),
        },
    )?;
    let d1v = f_dom
        .emit(d1, CfgOp::IConst(1))?
        .ok_or(CodegenError::MissingReturn)?;
    f_dom.terminate(d1, Terminator::Return(d1v))?;
    f_dom.terminate(d2, Terminator::Return(d1v))?;
    assert!(compile_cfg(TargetArch::Arm64, &f_dom).is_err());
    Ok(())
}
