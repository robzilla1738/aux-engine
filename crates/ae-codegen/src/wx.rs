//! Strict W^X publication of finished native code and cross-OS unwind data.
//!
//! - On macOS `arm64`, the mapping uses `MAP_JIT`; this thread writes only
//!   while `pthread_jit_write_protect_np(0)` is active, flushes the instruction
//!   cache via `sys_icache_invalidate`, and restores
//!   `pthread_jit_write_protect_np(1)` before entering the page.
//! - On Linux `arm64` and Linux `x86-64`, the mapping is allocated with
//!   `PROT_READ | PROT_WRITE` (never `PROT_WRITE | PROT_EXEC` simultaneously),
//!   populated, flushed via `__clear_cache` on `aarch64`, and transitioned to
//!   `PROT_READ | PROT_EXEC` via `mprotect`.
//! - On Windows `arm64` and Windows `x86-64`, the mapping is allocated with
//!   `VirtualAlloc(PAGE_READWRITE)`, populated, flushed via
//!   `FlushInstructionCache`, transitioned to `PAGE_EXECUTE_READ` via
//!   `VirtualProtect`, and released via `VirtualFree` on drop.
//! - Other hosts or cross-compiled foreign-ISA buffers return
//!   [`CodegenError::JitUnavailable`].
//!
//! Every `unsafe` occurrence in `ae-codegen` lives in this module.

use crate::error::CodegenError;
use crate::{AssembledCode, CompiledCode, TargetArch, check_args};

/// Padding byte placed between `x86-64` leaves (`INT3`) so fallthrough traps
/// and every subsequent entry point is 16-byte aligned.
const X86_64_INT3: u8 = 0xCC;

/// Saved callee-preserved register recorded inside [`UnwindInfo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedReg {
    /// Architectural register index (`x19..=x30` / `d8..=d15` on ARM64;
    /// `rbx=3, rbp=5, r12..=r15=12..=15` or `xmm6..=xmm15` on x86-64).
    pub reg: u8,
    /// Negative byte offset from the canonical frame address (CFA).
    pub cfa_offset: i32,
    /// Byte offset inside the prologue where the save becomes effective.
    pub prologue_offset: u32,
}

/// Abstract frame unwind description converted into platform tables by [`UnwindData::build`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnwindInfo {
    /// Byte size of the prologue.
    pub prologue_size: u32,
    /// Total stack bytes allocated in the prologue (multiple of 16 on AAPCS64/SysV).
    pub stack_size: u32,
    /// Whether a frame pointer (`x29` on ARM64, `rbp` on x86-64) was established.
    pub has_frame_pointer: bool,
    /// Byte offset inside the prologue where the frame pointer becomes valid.
    pub fp_prologue_offset: u32,
    /// Saved callee-preserved general-purpose registers (including `x30` on ARM64).
    pub saved_gprs: Vec<SavedReg>,
    /// Saved callee-preserved floating-point registers (`d8..=d15` on ARM64; `xmm*` on x86-64).
    pub saved_fprs: Vec<SavedReg>,
}

impl UnwindInfo {
    /// Default leaf frame (no stack allocation, no saved callee registers).
    #[must_use]
    pub const fn leaf(_code_size: u32) -> Self {
        Self {
            prologue_size: 0,
            stack_size: 0,
            has_frame_pointer: false,
            fp_prologue_offset: 0,
            saved_gprs: Vec::new(),
            saved_fprs: Vec::new(),
        }
    }
}

/// Encoded macOS compact unwind entry (`<mach-o/compact_unwind_encoding.h>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactUnwindEntry {
    /// Byte offset of the function start inside the code buffer.
    pub function_offset: u32,
    /// Architecture-specific `compact_unwind_encoding_t` bitfield.
    pub encoding: u32,
}

impl CompactUnwindEntry {
    /// Serializes this entry as 8 little-endian bytes (`function_offset`, `encoding`).
    #[must_use]
    pub fn to_le_bytes(self) -> [u8; 8] {
        let mut out = [0_u8; 8];
        out[0..4].copy_from_slice(&self.function_offset.to_le_bytes());
        out[4..8].copy_from_slice(&self.encoding.to_le_bytes());
        out
    }
}

/// Encoded Windows `.pdata` `RUNTIME_FUNCTION` entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeFunction {
    /// Start RVA of the function.
    pub begin_address: u32,
    /// Exclusive end RVA of the function (`begin_address + code_size`).
    pub end_address: u32,
    /// RVA of the matching `.xdata` `UNWIND_INFO` (x64) or packed unwind word (ARM64).
    pub unwind_info_rva: u32,
}

impl RuntimeFunction {
    /// Serializes as 12 little-endian bytes (Windows x64 `IMAGE_RUNTIME_FUNCTION_ENTRY`).
    #[must_use]
    pub fn to_x64_le_bytes(self) -> [u8; 12] {
        let mut out = [0_u8; 12];
        out[0..4].copy_from_slice(&self.begin_address.to_le_bytes());
        out[4..8].copy_from_slice(&self.end_address.to_le_bytes());
        out[8..12].copy_from_slice(&self.unwind_info_rva.to_le_bytes());
        out
    }

    /// Serializes as 8 little-endian bytes (Windows ARM64 `IMAGE_ARM64_RUNTIME_FUNCTION_ENTRY`).
    #[must_use]
    pub fn to_arm64_le_bytes(self) -> [u8; 8] {
        let mut out = [0_u8; 8];
        out[0..4].copy_from_slice(&self.begin_address.to_le_bytes());
        out[4..8].copy_from_slice(&self.unwind_info_rva.to_le_bytes());
        out
    }
}

/// Encoded cross-platform unwind tables for one compiled or assembled function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnwindData {
    /// DWARF `.eh_frame` containing one CIE and one FDE (8-byte aligned).
    pub eh_frame: Vec<u8>,
    /// macOS compact unwind record (falls back to DWARF mode if shape overflows compact bits).
    pub compact_unwind: CompactUnwindEntry,
    /// Windows `.pdata` `RUNTIME_FUNCTION` entry.
    pub windows_pdata: RuntimeFunction,
    /// Windows `.xdata` `UNWIND_INFO` payload (x64) or ARM64 unwind record.
    pub windows_xdata: Vec<u8>,
}

impl UnwindData {
    /// Encodes DWARF `.eh_frame`, macOS compact unwind, and Windows `.pdata`/`.xdata`
    /// for `target` from `info`.
    ///
    /// # Errors
    /// Returns [`CodegenError::Encode`] if register numbers, stack sizes, or
    /// prologue offsets cannot be represented.
    pub fn build(
        target: TargetArch,
        info: &UnwindInfo,
        code_size: u32,
    ) -> Result<Self, CodegenError> {
        let eh_frame = encode_eh_frame(target, info, code_size)?;
        let compact_unwind = encode_compact_unwind(target, info)?;
        let (pdata, xdata) = encode_windows_unwind(target, info, code_size)?;
        Ok(Self {
            eh_frame,
            compact_unwind,
            windows_pdata: pdata,
            windows_xdata: xdata,
        })
    }
}

fn encode_eh_frame(
    target: TargetArch,
    info: &UnwindInfo,
    code_size: u32,
) -> Result<Vec<u8>, CodegenError> {
    let mut cie_body = Vec::new();
    // CIE_id == 0 marks a CIE in `.eh_frame`.
    cie_body.extend_from_slice(&0_u32.to_le_bytes());
    // CIE version 1 (standard `.eh_frame` format).
    cie_body.push(1);
    // Augmentation string "zR\0".
    cie_body.extend_from_slice(b"zR\0");
    let (code_align, data_align, ra_reg): (u8, i8, u8) = match target {
        TargetArch::Arm64 => (4, -8, 30),
        TargetArch::X86_64 => (1, -8, 16),
    };
    push_uleb128(&mut cie_body, u64::from(code_align));
    push_sleb128(&mut cie_body, i64::from(data_align));
    push_uleb128(&mut cie_body, u64::from(ra_reg));
    // Augmentation data: length = 1, FDE pointer encoding = absptr (0x00).
    push_uleb128(&mut cie_body, 1);
    cie_body.push(0x00);
    // Initial CFI instructions: DW_CFA_def_cfa(sp/rsp, 0 on arm64 / 8 on x86-64).
    let (sp_dwarf, initial_cfa_off) = match target {
        TargetArch::Arm64 => (31_u64, 0_u64),
        TargetArch::X86_64 => (7_u64, 8_u64),
    };
    cie_body.push(0x0C);
    push_uleb128(&mut cie_body, sp_dwarf);
    push_uleb128(&mut cie_body, initial_cfa_off);
    if target == TargetArch::X86_64 {
        // DW_CFA_offset(rip=16, fact=1 -> -8).
        cie_body.push(0x80 | 16);
        push_uleb128(&mut cie_body, 1);
    }
    pad_align_8(&mut cie_body, 4);

    let mut out = Vec::new();
    let cie_len = u32::try_from(cie_body.len()).map_err(|_| CodegenError::Encode)?;
    out.extend_from_slice(&cie_len.to_le_bytes());
    out.extend_from_slice(&cie_body);

    let fde_start = out.len();
    let mut fde_body = Vec::new();
    // CIE_pointer is the backward byte distance from this field to offset 0 (the CIE).
    let cie_ptr = u32::try_from(fde_start + 4).map_err(|_| CodegenError::Encode)?;
    fde_body.extend_from_slice(&cie_ptr.to_le_bytes());
    // PC begin (relocated to 0) and PC range (`absptr` = 8 bytes each on 64-bit).
    fde_body.extend_from_slice(&0_u64.to_le_bytes());
    fde_body.extend_from_slice(&u64::from(code_size).to_le_bytes());
    // Augmentation data length = 0.
    push_uleb128(&mut fde_body, 0);

    let mut events = Vec::new();
    if info.stack_size > 0 || info.has_frame_pointer {
        let cfa_off_at = if info.has_frame_pointer {
            info.fp_prologue_offset
        } else {
            info.prologue_size
        };
        events.push((cfa_off_at, 0_u8, 0_u8, 0_i32));
    }
    for saved in &info.saved_gprs {
        events.push((saved.prologue_offset, 1, saved.reg, saved.cfa_offset));
    }
    for saved in &info.saved_fprs {
        events.push((saved.prologue_offset, 2, saved.reg, saved.cfa_offset));
    }
    events.sort_by_key(|&(off, kind, _, _)| (off, kind));

    let mut cur_off = 0_u32;
    for (off, kind, reg, cfa_off) in events {
        if off > cur_off {
            emit_cfa_advance(&mut fde_body, off - cur_off, u32::from(code_align))?;
            cur_off = off;
        }
        match kind {
            0 => {
                let cfa_total = initial_cfa_off
                    .checked_add(u64::from(info.stack_size))
                    .ok_or(CodegenError::Encode)?;
                if info.has_frame_pointer {
                    let fp_dwarf = match target {
                        TargetArch::Arm64 => 29_u64,
                        TargetArch::X86_64 => 6_u64,
                    };
                    // DW_CFA_def_cfa(fp_reg, cfa_total).
                    fde_body.push(0x0C);
                    push_uleb128(&mut fde_body, fp_dwarf);
                    push_uleb128(&mut fde_body, cfa_total);
                } else {
                    // DW_CFA_def_cfa_offset(cfa_total).
                    fde_body.push(0x0E);
                    push_uleb128(&mut fde_body, cfa_total);
                }
            }
            1 => {
                let dwarf_reg = dwarf_gpr(target, reg)?;
                emit_cfa_offset(&mut fde_body, dwarf_reg, cfa_off)?;
            }
            _ => {
                let dwarf_reg = dwarf_fpr(target, reg)?;
                emit_cfa_offset(&mut fde_body, dwarf_reg, cfa_off)?;
            }
        }
    }
    pad_align_8(&mut fde_body, 4);
    let fde_len = u32::try_from(fde_body.len()).map_err(|_| CodegenError::Encode)?;
    out.extend_from_slice(&fde_len.to_le_bytes());
    out.extend_from_slice(&fde_body);
    // Zero-length terminator marks end of `.eh_frame`.
    out.extend_from_slice(&0_u32.to_le_bytes());
    Ok(out)
}

fn emit_cfa_advance(out: &mut Vec<u8>, delta: u32, code_align: u32) -> Result<(), CodegenError> {
    if !delta.is_multiple_of(code_align) {
        return Err(CodegenError::Encode);
    }
    let scaled = delta / code_align;
    if scaled <= 0x3F {
        out.push(0x40 | u8::try_from(scaled).map_err(|_| CodegenError::Encode)?);
    } else if let Ok(v) = u8::try_from(scaled) {
        out.push(0x02);
        out.push(v);
    } else if let Ok(v) = u16::try_from(scaled) {
        out.push(0x03);
        out.extend_from_slice(&v.to_le_bytes());
    } else {
        out.push(0x04);
        out.extend_from_slice(&scaled.to_le_bytes());
    }
    Ok(())
}

fn emit_cfa_offset(out: &mut Vec<u8>, dwarf_reg: u8, cfa_offset: i32) -> Result<(), CodegenError> {
    if cfa_offset > 0 || cfa_offset & 7 != 0 {
        return Err(CodegenError::Encode);
    }
    let factor = u64::from(cfa_offset.unsigned_abs() / 8);
    if dwarf_reg < 64 {
        out.push(0x80 | dwarf_reg);
        push_uleb128(out, factor);
    } else {
        // DW_CFA_offset_extended.
        out.push(0x05);
        push_uleb128(out, u64::from(dwarf_reg));
        push_uleb128(out, factor);
    }
    Ok(())
}

fn dwarf_gpr(target: TargetArch, reg: u8) -> Result<u8, CodegenError> {
    match target {
        TargetArch::Arm64 => {
            if reg <= 31 {
                Ok(reg)
            } else {
                Err(CodegenError::InvalidRegister { reg })
            }
        }
        TargetArch::X86_64 => match reg {
            0 => Ok(0), // rax
            1 => Ok(2), // rcx
            2 => Ok(1), // rdx
            3 => Ok(3), // rbx
            4 => Ok(7), // rsp
            5 => Ok(6), // rbp
            6 => Ok(4), // rsi
            7 => Ok(5), // rdi
            8..=15 => Ok(reg),
            _ => Err(CodegenError::InvalidRegister { reg }),
        },
    }
}

fn dwarf_fpr(target: TargetArch, reg: u8) -> Result<u8, CodegenError> {
    match target {
        TargetArch::Arm64 if reg <= 31 => Ok(64 + reg),
        TargetArch::X86_64 if reg <= 15 => Ok(17 + reg),
        _ => Err(CodegenError::InvalidRegister { reg }),
    }
}

fn push_uleb128(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = u8::try_from(value & 0x7F).unwrap_or(0);
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn push_sleb128(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let mut byte = u8::try_from(value & 0x7F).unwrap_or(0);
        value >>= 7;
        let done = (value == 0 && (byte & 0x40) == 0) || (value == -1 && (byte & 0x40) != 0);
        if !done {
            byte |= 0x80;
        }
        out.push(byte);
        if done {
            break;
        }
    }
}

fn pad_align_8(buf: &mut Vec<u8>, header_len: usize) {
    while !(buf.len() + header_len).is_multiple_of(8) {
        buf.push(0x00); // DW_CFA_nop
    }
}

fn encode_compact_unwind(
    target: TargetArch,
    info: &UnwindInfo,
) -> Result<CompactUnwindEntry, CodegenError> {
    let encoding = match target {
        TargetArch::Arm64 => encode_compact_arm64(info),
        TargetArch::X86_64 => encode_compact_x86_64(info),
    }?;
    Ok(CompactUnwindEntry {
        function_offset: 0,
        encoding,
    })
}

fn encode_compact_arm64(info: &UnwindInfo) -> Result<u32, CodegenError> {
    const MODE_FRAMELESS: u32 = 0x0200_0000;
    const MODE_DWARF: u32 = 0x0300_0000;
    const MODE_FRAME: u32 = 0x0400_0000;
    if info.has_frame_pointer {
        let mut enc = MODE_FRAME;
        let has_reg = |r: u8| info.saved_gprs.iter().any(|s| s.reg == r);
        let has_fp = |r: u8| info.saved_fprs.iter().any(|s| s.reg == r);
        for (a, b, bit) in [
            (19, 20, 0x001_u32),
            (21, 22, 0x002),
            (23, 24, 0x004),
            (25, 26, 0x008),
            (27, 28, 0x010),
        ] {
            if has_reg(a) && has_reg(b) {
                enc |= bit;
            } else if has_reg(a) || has_reg(b) {
                return Ok(MODE_DWARF);
            }
        }
        for (a, b, bit) in [
            (8, 9, 0x100_u32),
            (10, 11, 0x200),
            (12, 13, 0x400),
            (14, 15, 0x800),
        ] {
            if has_fp(a) && has_fp(b) {
                enc |= bit;
            } else if has_fp(a) || has_fp(b) {
                return Ok(MODE_DWARF);
            }
        }
        return Ok(enc);
    }
    if !info.stack_size.is_multiple_of(16) {
        return Err(CodegenError::Encode);
    }
    let units = info.stack_size / 16;
    if units > 0x0FFF || !info.saved_gprs.is_empty() || !info.saved_fprs.is_empty() {
        return Ok(MODE_DWARF);
    }
    Ok(MODE_FRAMELESS | (units << 12))
}

fn encode_compact_x86_64(info: &UnwindInfo) -> Result<u32, CodegenError> {
    const MODE_RBP_FRAME: u32 = 0x0100_0000;
    const MODE_STACK_IMMD: u32 = 0x0200_0000;
    const MODE_DWARF: u32 = 0x0400_0000;
    if info.has_frame_pointer {
        let mut enc = MODE_RBP_FRAME;
        let mut shift = 0_u32;
        for saved in info.saved_gprs.iter().take(5) {
            let code = match saved.reg {
                3 => 1_u32, // rbx
                12 => 2,    // r12
                13 => 3,    // r13
                14 => 4,    // r14
                15 => 5,    // r15
                5 => 6,     // rbp
                _ => return Ok(MODE_DWARF),
            };
            enc |= code << shift;
            shift += 3;
        }
        if info.saved_gprs.len() > 5 || !info.saved_fprs.is_empty() {
            return Ok(MODE_DWARF);
        }
        return Ok(enc);
    }
    let stack_total = info.stack_size.checked_add(8).ok_or(CodegenError::Encode)?;
    if !stack_total.is_multiple_of(8) {
        return Err(CodegenError::Encode);
    }
    let units = stack_total / 8;
    if units > 0xFF || !info.saved_gprs.is_empty() || !info.saved_fprs.is_empty() {
        return Ok(MODE_DWARF);
    }
    Ok(MODE_STACK_IMMD | (units << 16))
}

fn encode_windows_unwind(
    target: TargetArch,
    info: &UnwindInfo,
    code_size: u32,
) -> Result<(RuntimeFunction, Vec<u8>), CodegenError> {
    let pdata = RuntimeFunction {
        begin_address: 0,
        end_address: code_size,
        unwind_info_rva: 0,
    };
    if target == TargetArch::Arm64 {
        // Minimal ARM64 `.xdata` header (v0, X=0, E=0, EpilogCount=1, CodeWords=1).
        if !code_size.is_multiple_of(4) || code_size / 4 > 0x3_FFFF {
            return Err(CodegenError::Encode);
        }
        let mut xdata = Vec::new();
        let func_len_words = code_size / 4;
        let header = func_len_words | (1 << 22) | (1 << 27);
        xdata.extend_from_slice(&header.to_le_bytes());
        // Epilog scope: start offset 0, condition 0xE, index 0.
        xdata.extend_from_slice(&(0xE_u32 << 28).to_le_bytes());
        // Unwind codes padded with 0xE4 (end) / 0xE3 (nop).
        let mut codes = [0xE3_u8; 4];
        if info.stack_size > 0 && info.stack_size <= 512 && info.stack_size.is_multiple_of(16) {
            codes[0] = u8::try_from(info.stack_size / 16).unwrap_or(0);
            codes[1] = 0xE4;
        } else {
            codes[0] = 0xE4;
        }
        xdata.extend_from_slice(&codes);
        return Ok((pdata, xdata));
    }
    // Windows x64 `.xdata` `UNWIND_INFO` v1.
    let prolog = u8::try_from(info.prologue_size).map_err(|_| CodegenError::Encode)?;
    let mut codes: Vec<(u8, u16)> = Vec::new();
    if info.stack_size >= 8 && info.stack_size <= 128 && info.stack_size.is_multiple_of(8) {
        let enc = u8::try_from((info.stack_size - 8) / 8).map_err(|_| CodegenError::Encode)?;
        let code_off = u8::try_from(info.prologue_size).map_err(|_| CodegenError::Encode)?;
        // UWOP_ALLOC_SMALL = 2.
        codes.push((
            code_off,
            u16::from(code_off) | (u16::from((enc << 4) | 2) << 8),
        ));
    } else if info.stack_size > 128 {
        if !info.stack_size.is_multiple_of(8) {
            return Err(CodegenError::Encode);
        }
        let code_off = u8::try_from(info.prologue_size).map_err(|_| CodegenError::Encode)?;
        if let Ok(scaled) = u16::try_from(info.stack_size / 8) {
            // UWOP_ALLOC_LARGE (info=0) takes 2 slots (1 slot = header, 1 slot = size/8).
            codes.push((code_off, u16::from(code_off) | (1_u16 << 8)));
            codes.push((code_off, scaled));
        } else {
            let lo = u16::try_from(info.stack_size & 0xFFFF).unwrap_or(0);
            let hi = u16::try_from(info.stack_size >> 16).unwrap_or(0);
            codes.push((code_off, u16::from(code_off) | (0x11_u16 << 8)));
            codes.push((code_off, lo));
            codes.push((code_off, hi));
        }
    }
    if info.has_frame_pointer {
        let fp_off = u8::try_from(info.fp_prologue_offset).map_err(|_| CodegenError::Encode)?;
        // UWOP_SET_FPREG = 3.
        codes.push((fp_off, u16::from(fp_off) | (3_u16 << 8)));
    }
    for saved in &info.saved_gprs {
        let off = u8::try_from(saved.prologue_offset).map_err(|_| CodegenError::Encode)?;
        let reg = saved.reg & 0xF;
        // UWOP_PUSH_NONVOL = 0.
        codes.push((off, u16::from(off) | (u16::from(reg) << 12)));
    }
    for saved in &info.saved_fprs {
        if saved.cfa_offset > 0 || saved.cfa_offset & 15 != 0 {
            return Err(CodegenError::Encode);
        }
        let off = u8::try_from(saved.prologue_offset).map_err(|_| CodegenError::Encode)?;
        let slot_off = u16::try_from(saved.cfa_offset.unsigned_abs() / 16)
            .map_err(|_| CodegenError::Encode)?;
        let reg = saved.reg & 0xF;
        // UWOP_SAVE_XMM128 = 8 (2 slots).
        codes.push((off, u16::from(off) | (u16::from((reg << 4) | 8) << 8)));
        codes.push((off, slot_off));
    }
    // Windows requires `UNWIND_CODE` entries in descending prologue-offset order.
    codes.sort_by_key(|a| std::cmp::Reverse(a.0));
    let count = u8::try_from(codes.len()).map_err(|_| CodegenError::Encode)?;
    let frame_reg = if info.has_frame_pointer { 5_u8 } else { 0_u8 };
    let mut xdata = Vec::with_capacity(4 + codes.len() * 2 + 2);
    xdata.push(1); // Version = 1, Flags = 0.
    xdata.push(prolog);
    xdata.push(count);
    xdata.push(frame_reg);
    for (_, slot) in codes {
        xdata.extend_from_slice(&slot.to_le_bytes());
    }
    if !count.is_multiple_of(2) {
        xdata.extend_from_slice(&0_u16.to_le_bytes());
    }
    Ok((pdata, xdata))
}

/// Published executable code buffer retaining its platform [`UnwindData`].
pub struct PublishedCode {
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(
            target_os = "windows",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    ))]
    page: platform::Page,
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(
            target_os = "windows",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )))]
    unavailable: std::convert::Infallible,
    code_len: usize,
    unwind: UnwindData,
}

impl std::fmt::Debug for PublishedCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishedCode")
            .field("code_len", &self.code_len)
            .finish_non_exhaustive()
    }
}

impl PublishedCode {
    /// Publishes `code` with strict W^X transitions and retains its unwind tables.
    ///
    /// # Errors
    /// Rejects empty, misaligned, or foreign-ISA buffers and OS allocation failures.
    pub fn publish(code: &AssembledCode) -> Result<Self, CodegenError> {
        validate_leaf_bytes(code.target(), code.bytes())?;
        if Some(code.target()) != TargetArch::HOST {
            return Err(CodegenError::JitUnavailable);
        }
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(
                target_os = "windows",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        ))]
        {
            Ok(Self {
                page: platform::Page::from_code(code.target(), code.bytes())?,
                code_len: code.bytes().len(),
                unwind: code.unwind().clone(),
            })
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(
                target_os = "windows",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        )))]
        {
            Err(CodegenError::JitUnavailable)
        }
    }

    /// Calls entry offset `0` with up to 8 `u64` / pointer arguments.
    ///
    /// # Safety
    /// The caller must guarantee that the code at offset `0` is a valid
    /// function entry point obeying the host platform's C ABI (`AAPCS64` on
    /// `aarch64`, System V AMD64 on Linux `x86_64`, Win64 on Windows `x86_64`),
    /// preserves all callee-saved registers and stack balance, performs only
    /// valid memory accesses and calls, and that every pointer encoded inside
    /// `args` remains valid for the duration of the call.
    ///
    /// # Errors
    /// Returns [`CodegenError::TooManyArguments`] when `args.len() > 8`.
    // SAFETY: Caller-enforced contract documented in `# Safety` above; this
    // method delegates directly to `call_at_inner` with offset `0`.
    #[allow(unsafe_code)]
    pub unsafe fn call(&self, args: &[u64]) -> Result<u64, CodegenError> {
        self.call_at_inner(0, args)
    }

    /// Calls byte `offset` inside the published code buffer.
    ///
    /// # Safety
    /// The caller must guarantee that `offset` is a valid function entry point
    /// (not mid-instruction or past a prologue) obeying the host platform's C
    /// ABI (`AAPCS64` on `aarch64`, System V AMD64 on Linux `x86_64`, Win64 on
    /// Windows `x86_64`), preserves all callee-saved registers and stack
    /// balance, performs only valid memory accesses and calls, and that every
    /// pointer encoded inside `args` remains valid for the duration of the call.
    ///
    /// # Errors
    /// Rejects out-of-range offsets, unaligned ARM64 offsets, or `args.len() > 8`.
    // SAFETY: Caller-enforced contract documented in `# Safety` above; bounds
    // and alignment are validated in `call_at_inner` before invoking the page.
    #[allow(unsafe_code)]
    pub unsafe fn call_at(&self, offset: usize, args: &[u64]) -> Result<u64, CodegenError> {
        self.call_at_inner(offset, args)
    }

    fn call_at_inner(&self, offset: usize, args: &[u64]) -> Result<u64, CodegenError> {
        if args.len() > 8 {
            return Err(CodegenError::TooManyArguments {
                count: u8::try_from(args.len()).unwrap_or(u8::MAX),
                max: 8,
            });
        }
        if offset >= self.code_len {
            return Err(CodegenError::TruncatedCode);
        }
        if TargetArch::HOST == Some(TargetArch::Arm64) && !offset.is_multiple_of(4) {
            return Err(CodegenError::TruncatedCode);
        }
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(
                target_os = "windows",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        ))]
        {
            Ok(self.page.invoke(offset, args))
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(
                target_os = "windows",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        )))]
        match self.unavailable {}
    }

    /// Encoded unwind metadata attached to this published buffer.
    #[must_use]
    pub const fn unwind(&self) -> &UnwindData {
        &self.unwind
    }

    /// Byte length of the published machine code.
    #[must_use]
    pub const fn code_len(&self) -> usize {
        self.code_len
    }
}

/// A set of straight-line leaves that share a calling convention and inputs.
///
/// Spec: Aux Engine §4 and §14. All leaves are published in one W^X
/// transition. Only compiler-produced code for the host ISA is accepted, and no
/// executable address escapes the owner.
pub struct PublishedLeaves {
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(
            target_os = "windows",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    ))]
    page: platform::Page,
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(
            target_os = "windows",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )))]
    unavailable: std::convert::Infallible,
    offsets: Vec<usize>,
    arg_count: u8,
}

impl std::fmt::Debug for PublishedLeaves {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishedLeaves")
            .field("leaves", &self.leaf_count())
            .field("arg_count", &self.arg_count)
            .finish_non_exhaustive()
    }
}

impl PublishedLeaves {
    /// Publishes the complete batch or returns an error without exposing any leaf.
    ///
    /// # Errors
    /// Rejects empty or misaligned code, inconsistent arities, foreign-ISA code,
    /// and unavailable JIT mappings.
    pub fn publish(leaves: &[CompiledCode]) -> Result<Self, CodegenError> {
        let first = leaves.first().ok_or(CodegenError::TruncatedCode)?;
        let target = first.target();
        let mut offsets = Vec::with_capacity(leaves.len());
        let mut bytes = Vec::new();
        for leaf in leaves {
            if leaf.target() != target {
                return Err(CodegenError::JitUnavailable);
            }
            check_args(first.arg_count(), usize::from(leaf.arg_count()))?;
            validate_leaf_bytes(target, leaf.bytes())?;
            if target == TargetArch::X86_64 && !bytes.is_empty() {
                let pad = (16 - (bytes.len() % 16)) % 16;
                bytes.resize(bytes.len() + pad, X86_64_INT3);
            }
            offsets.push(bytes.len());
            bytes.extend_from_slice(leaf.bytes());
        }
        if Some(target) != TargetArch::HOST
            || (cfg!(all(target_os = "windows", target_arch = "x86_64"))
                && target == TargetArch::X86_64)
        {
            return Err(CodegenError::JitUnavailable);
        }
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(
                target_os = "windows",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        ))]
        {
            Ok(Self {
                page: platform::Page::from_code(target, &bytes)?,
                offsets,
                arg_count: first.arg_count(),
            })
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(
                target_os = "windows",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        )))]
        {
            let _ = (offsets, bytes);
            Err(CodegenError::JitUnavailable)
        }
    }

    /// Calls each leaf in publication order, reusing the immutable mapping.
    ///
    /// # Errors
    /// Rejects a mismatched argument count before calling any leaf.
    pub fn execute(&self, args: &[u64]) -> Result<Vec<u64>, CodegenError> {
        check_args(self.arg_count, args.len())?;
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(
                target_os = "windows",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        ))]
        {
            Ok(self
                .offsets
                .iter()
                .map(|&offset| self.page.invoke(offset, args))
                .collect())
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(
                target_os = "windows",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        )))]
        match self.unavailable {}
    }

    /// Calls the first leaf without allocating a result vector.
    ///
    /// # Errors
    /// Rejects a mismatched argument count before entering executable memory.
    pub fn execute_first(&self, args: &[u64]) -> Result<u64, CodegenError> {
        check_args(self.arg_count, args.len())?;
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(
                target_os = "windows",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        ))]
        {
            Ok(self.page.invoke(0, args))
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(
                target_os = "windows",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        )))]
        match self.unavailable {}
    }

    /// Number of executable leaves in this mapping.
    #[must_use]
    pub fn leaf_count(&self) -> usize {
        self.offsets.len()
    }
}

pub(crate) fn validate_leaf_bytes(target: TargetArch, bytes: &[u8]) -> Result<(), CodegenError> {
    if bytes.is_empty() {
        return Err(CodegenError::TruncatedCode);
    }
    if target == TargetArch::Arm64 && !bytes.len().is_multiple_of(4) {
        return Err(CodegenError::TruncatedCode);
    }
    Ok(())
}

/// Runs `bytes` for `target` on the host when a strict W^X JIT page can be published.
pub(crate) fn execute(target: TargetArch, bytes: &[u8], args: &[u64]) -> Result<u64, CodegenError> {
    validate_leaf_bytes(target, bytes)?;
    if Some(target) != TargetArch::HOST {
        return Err(CodegenError::JitUnavailable);
    }
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(
            target_os = "windows",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    ))]
    {
        Ok(platform::Page::from_code(target, bytes)?.invoke(0, args))
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(
            target_os = "windows",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )))]
    {
        let _ = args;
        Err(CodegenError::JitUnavailable)
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(
        target_os = "windows",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
type Leaf = extern "C" fn(u64, u64, u64, u64, u64, u64, u64, u64) -> u64;

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(
        target_os = "windows",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
const _: () = assert!(std::mem::size_of::<Leaf>() == std::mem::size_of::<*mut u8>());

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(
        target_os = "windows",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
fn copy_bytes(bytes: &[u8], dest: *mut u8) {
    // SAFETY: `dest` points into the writable mapped `Page` of length
    // `>= bytes.len()`, and `bytes` is a disjoint Rust slice.
    #[allow(unsafe_code)]
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, bytes.len());
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(
        target_os = "windows",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
fn transmute_leaf(entry: *mut u8) -> Leaf {
    // SAFETY: `entry` points to validated host-ISA machine code inside an
    // immutable executable mapping whose instruction cache has been flushed.
    // `PublishedLeaves`/`execute` only accept compiler-emitted `CompiledCode`
    // matching the host C ABI; `PublishedCode::call`/`call_at` are `unsafe fn`
    // requiring callers to uphold the exact ABI, stack, and memory contract.
    #[allow(unsafe_code)]
    unsafe {
        std::mem::transmute::<*mut u8, Leaf>(entry)
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
mod platform {
    use std::ffi::c_void;
    use std::ptr::NonNull;
    #[cfg(target_os = "macos")]
    use std::sync::{Mutex, PoisonError};

    use super::{CodegenError, TargetArch, copy_bytes, transmute_leaf, validate_leaf_bytes};

    // SAFETY: The host C runtime (`libSystem` on macOS, `libc` + `compiler_rt`
    // on Linux) exports these POSIX virtual-memory and cache-maintenance
    // functions with the exact C signatures below. `sysconf` accepts only a
    // scalar constant and never reads or writes caller memory.
    #[allow(unsafe_code)]
    unsafe extern "C" {
        safe fn sysconf(name: i32) -> i64;
        fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> i32;
        #[cfg(target_os = "macos")]
        fn pthread_jit_write_protect_np(enabled: i32);
        #[cfg(target_os = "macos")]
        fn sys_icache_invalidate(start: *mut c_void, len: usize);
        #[cfg(target_os = "linux")]
        fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        fn __clear_cache(start: *mut c_void, end: *mut c_void);
    }

    #[cfg(target_os = "macos")]
    const SC_PAGESIZE: i32 = 29;
    #[cfg(target_os = "linux")]
    const SC_PAGESIZE: i32 = 30;

    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const PROT_EXEC: i32 = 4;
    const MAP_PRIVATE: i32 = 0x0002;

    #[cfg(target_os = "macos")]
    const MAP_ANON_FLAGS: i32 = MAP_PRIVATE | 0x1000 | 0x0800;
    #[cfg(target_os = "macos")]
    const INIT_PROT: i32 = PROT_READ | PROT_WRITE | PROT_EXEC;

    #[cfg(target_os = "linux")]
    const MAP_ANON_FLAGS: i32 = MAP_PRIVATE | 0x0020;
    #[cfg(target_os = "linux")]
    const INIT_PROT: i32 = PROT_READ | PROT_WRITE;

    #[cfg(target_os = "macos")]
    static JIT_LOCK: Mutex<()> = Mutex::new(());

    pub(super) struct Page {
        ptr: NonNull<u8>,
        len: usize,
    }

    impl Page {
        pub(super) fn from_code(target: TargetArch, bytes: &[u8]) -> Result<Self, CodegenError> {
            validate_leaf_bytes(target, bytes)?;
            #[cfg(target_os = "macos")]
            let _lock = JIT_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            let mut page = Self::map(bytes.len())?;
            page.publish(bytes)?;
            Ok(page)
        }

        fn map(code_len: usize) -> Result<Self, CodegenError> {
            let page = page_size()?;
            let len = align_len(code_len, page)?;
            // SAFETY: The address hint is null, `len` is a positive page-aligned
            // byte count, `fd` is `-1`, and `offset` is `0` for an anonymous
            // private mapping. On Linux `INIT_PROT` is `PROT_READ | PROT_WRITE`;
            // on macOS `MAP_JIT` enforces per-thread W^X. `Drop` unmaps once.
            #[allow(unsafe_code)]
            let raw = unsafe { mmap(std::ptr::null_mut(), len, INIT_PROT, MAP_ANON_FLAGS, -1, 0) };
            if raw.is_null() || raw.addr() == usize::MAX {
                return Err(CodegenError::Jit {
                    op: "mmap",
                    errno: errno(),
                });
            }
            let Some(ptr) = NonNull::new(raw.cast::<u8>()) else {
                return Err(CodegenError::Jit {
                    op: "mmap",
                    errno: errno(),
                });
            };
            Ok(Self { ptr, len })
        }

        #[cfg_attr(target_os = "macos", allow(clippy::unnecessary_wraps))]
        fn publish(&mut self, bytes: &[u8]) -> Result<(), CodegenError> {
            let dest = self.ptr.as_ptr();
            #[cfg(target_os = "macos")]
            {
                let _guard = MacWriteGuard::open();
                copy_bytes(bytes, dest);
                flush_icache_macos(dest, bytes.len());
                Ok(())
            }
            #[cfg(target_os = "linux")]
            {
                copy_bytes(bytes, dest);
                #[cfg(target_arch = "aarch64")]
                flush_icache_linux(dest, bytes.len());
                make_rx(dest, self.len)
            }
        }

        pub(super) fn invoke(&self, offset: usize, args: &[u64]) -> u64 {
            let mut regs = [0_u64; 8];
            for (slot, value) in regs.iter_mut().zip(args.iter().copied()) {
                *slot = value;
            }
            let leaf = transmute_leaf(self.ptr.as_ptr().wrapping_add(offset));
            leaf(
                regs[0], regs[1], regs[2], regs[3], regs[4], regs[5], regs[6], regs[7],
            )
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            // SAFETY: `ptr` and `len` are the exact region returned by `mmap` in
            // `Page::map`. `Drop` executes once and no function pointer escapes `invoke`.
            #[allow(unsafe_code)]
            unsafe {
                let _ = munmap(self.ptr.as_ptr().cast::<c_void>(), self.len);
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn flush_icache_macos(dest: *mut u8, len: usize) {
        // SAFETY: `[dest, dest + len)` lies within the mapped `Page` and covers
        // the instruction bytes just written, synchronizing Apple Silicon I-cache.
        #[allow(unsafe_code)]
        unsafe {
            sys_icache_invalidate(dest.cast::<c_void>(), len);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn flush_icache_linux(dest: *mut u8, len: usize) {
        let start = dest.cast::<c_void>();
        let end = dest.wrapping_add(len).cast::<c_void>();
        // SAFETY: `[start, end)` lies within the mapped `Page` and covers the
        // instruction bytes just written, synchronizing I-cache with D-cache on arm64.
        #[allow(unsafe_code)]
        unsafe {
            __clear_cache(start, end);
        }
    }

    #[cfg(target_os = "macos")]
    fn set_macos_write_protect(enabled: i32) {
        // SAFETY: Caller holds `JIT_LOCK` on macOS `aarch64`, toggling this
        // thread's `MAP_JIT` permission between write (`0`) and execute (`1`).
        #[allow(unsafe_code)]
        unsafe {
            pthread_jit_write_protect_np(enabled);
        }
    }

    #[cfg(target_os = "macos")]
    struct MacWriteGuard;

    #[cfg(target_os = "macos")]
    impl MacWriteGuard {
        fn open() -> Self {
            set_macos_write_protect(0);
            Self
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for MacWriteGuard {
        fn drop(&mut self) {
            set_macos_write_protect(1);
        }
    }

    #[cfg(target_os = "linux")]
    fn make_rx(dest: *mut u8, len: usize) -> Result<(), CodegenError> {
        // SAFETY: `dest` is page-aligned and `len` is the exact page-aligned
        // mapping size returned by `Page::map`. Transitioning from `RW` to `RX`
        // enforces strict W^X before any instruction fetch.
        #[allow(unsafe_code)]
        let rc = unsafe { mprotect(dest.cast::<c_void>(), len, PROT_READ | PROT_EXEC) };
        if rc != 0 {
            return Err(CodegenError::Jit {
                op: "mprotect",
                errno: errno(),
            });
        }
        Ok(())
    }

    fn page_size() -> Result<usize, CodegenError> {
        let raw = sysconf(SC_PAGESIZE);
        if raw <= 0 {
            return Err(CodegenError::Jit {
                op: "sysconf",
                errno: errno(),
            });
        }
        usize::try_from(raw).map_err(|_| CodegenError::Jit {
            op: "sysconf",
            errno: 0,
        })
    }

    fn align_len(len: usize, page: usize) -> Result<usize, CodegenError> {
        if page == 0 {
            return Err(CodegenError::Jit {
                op: "sysconf",
                errno: 0,
            });
        }
        let rem = len % page;
        if rem == 0 {
            return Ok(len);
        }
        len.checked_add(page - rem).ok_or(CodegenError::Jit {
            op: "sysconf",
            errno: 0,
        })
    }

    fn errno() -> i32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }
}

#[cfg(all(
    target_os = "windows",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
mod platform {
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use super::{CodegenError, TargetArch, copy_bytes, transmute_leaf, validate_leaf_bytes};

    // SAFETY: `kernel32.dll` exports these Win32 virtual-memory and cache-flush
    // routines with the exact `system` ABI signatures below.
    #[allow(unsafe_code)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(
            address: *mut c_void,
            size: usize,
            allocation_type: u32,
            protect: u32,
        ) -> *mut c_void;
        fn VirtualProtect(
            address: *mut c_void,
            size: usize,
            new_protect: u32,
            old_protect: *mut u32,
        ) -> i32;
        fn VirtualFree(address: *mut c_void, size: usize, free_type: u32) -> i32;
        fn FlushInstructionCache(
            process: *mut c_void,
            base_address: *const c_void,
            size: usize,
        ) -> i32;
    }

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_EXECUTE_READ: u32 = 0x20;

    pub(super) struct Page {
        ptr: NonNull<u8>,
        len: usize,
    }

    impl Page {
        pub(super) fn from_code(target: TargetArch, bytes: &[u8]) -> Result<Self, CodegenError> {
            validate_leaf_bytes(target, bytes)?;
            // SAFETY: Null address lets Windows select a page-aligned region;
            // `bytes.len()` is non-zero and `PAGE_READWRITE` never exposes RWX.
            // `Drop` releases the allocation via `VirtualFree(MEM_RELEASE)`.
            #[allow(unsafe_code)]
            let raw = unsafe {
                VirtualAlloc(
                    std::ptr::null_mut(),
                    bytes.len(),
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            let Some(ptr) = NonNull::new(raw.cast::<u8>()) else {
                return Err(CodegenError::Jit {
                    op: "VirtualAlloc",
                    errno: last_error(),
                });
            };
            let page = Self {
                ptr,
                len: bytes.len(),
            };
            let dest = page.ptr.as_ptr();
            copy_bytes(bytes, dest);
            // SAFETY: `without_provenance_mut(usize::MAX)` is the documented
            // Win32 `GetCurrentProcess()` pseudo-handle `(HANDLE)-1`, and
            // `[dest, dest + page.len)` lies within the `VirtualAlloc` region.
            #[allow(unsafe_code)]
            let flushed = unsafe {
                FlushInstructionCache(
                    std::ptr::without_provenance_mut(usize::MAX),
                    dest.cast::<c_void>(),
                    page.len,
                )
            };
            if flushed == 0 {
                return Err(CodegenError::Jit {
                    op: "FlushInstructionCache",
                    errno: last_error(),
                });
            }
            let mut old_protect = 0_u32;
            // SAFETY: `dest` is the base pointer returned by `VirtualAlloc` and
            // `old_protect` is a valid aligned stack `u32`. Transitions RW -> RX.
            #[allow(unsafe_code)]
            let ok = unsafe {
                VirtualProtect(
                    dest.cast::<c_void>(),
                    page.len,
                    PAGE_EXECUTE_READ,
                    &mut old_protect,
                )
            };
            if ok == 0 {
                return Err(CodegenError::Jit {
                    op: "VirtualProtect",
                    errno: last_error(),
                });
            }
            Ok(page)
        }

        pub(super) fn invoke(&self, offset: usize, args: &[u64]) -> u64 {
            let mut regs = [0_u64; 8];
            for (slot, value) in regs.iter_mut().zip(args.iter().copied()) {
                *slot = value;
            }
            let leaf = transmute_leaf(self.ptr.as_ptr().wrapping_add(offset));
            leaf(
                regs[0], regs[1], regs[2], regs[3], regs[4], regs[5], regs[6], regs[7],
            )
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            // SAFETY: `ptr` was returned by `VirtualAlloc(MEM_COMMIT | MEM_RESERVE)`,
            // and `size = 0` is required by `MEM_RELEASE`. Runs once on drop.
            #[allow(unsafe_code)]
            unsafe {
                let _ = VirtualFree(self.ptr.as_ptr().cast::<c_void>(), 0, MEM_RELEASE);
            }
        }
    }

    fn last_error() -> i32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        CodegenError, CompileOptions, Function, Opcode, PublishedLeaves, TargetArch, compile,
        compile_for,
    };

    #[test]
    fn rejects_empty_mixed_arity_and_foreign_isa_batches() -> Result<(), CodegenError> {
        assert!(matches!(
            PublishedLeaves::publish(&[]),
            Err(CodegenError::TruncatedCode)
        ));
        let mut functions = Vec::new();
        for arity in [1, 2] {
            let mut func = Function::new(arity)?;
            func.set_return(func.arg(0)?)?;
            functions.push(compile(&func, &CompileOptions::default())?);
        }
        assert!(matches!(
            PublishedLeaves::publish(&functions),
            Err(CodegenError::ArgumentCount {
                expected: 1,
                actual: 2
            })
        ));

        let foreign = match TargetArch::HOST {
            Some(TargetArch::Arm64) => TargetArch::X86_64,
            _ => TargetArch::Arm64,
        };
        let mut f = Function::new(1)?;
        f.set_return(f.arg(0)?)?;
        let foreign_leaf = compile_for(foreign, &f, &CompileOptions::default())?;
        assert_eq!(
            PublishedLeaves::publish(&[foreign_leaf]).err(),
            Some(CodegenError::JitUnavailable)
        );
        Ok(())
    }

    #[test]
    fn published_batch_owns_leaf_bytes_and_preserves_output_order() -> Result<(), CodegenError> {
        let mut functions = Vec::new();
        for opcode in [Opcode::Sub, Opcode::Add, Opcode::Mul] {
            let mut func = Function::new(2)?;
            let value = func.binary(opcode, func.arg(0)?, func.arg(1)?)?;
            func.set_return(value)?;
            functions.push(compile(&func, &CompileOptions::default())?);
        }
        let code = match PublishedLeaves::publish(&functions) {
            Err(CodegenError::JitUnavailable) if !TargetArch::host_can_publish_wx() => {
                return Ok(());
            }
            result => result?,
        };
        drop(functions);
        assert_eq!(code.leaf_count(), 3);
        assert!(matches!(
            code.execute(&[1]),
            Err(CodegenError::ArgumentCount { .. })
        ));
        assert!(matches!(
            code.execute_first(&[1, 2, 3]),
            Err(CodegenError::ArgumentCount { .. })
        ));
        for value in 0_u64..256 {
            assert_eq!(code.execute_first(&[value, 7])?, value.wrapping_sub(7));
            assert_eq!(
                code.execute(&[value, 7])?,
                [value.wrapping_sub(7), value + 7, value * 7]
            );
        }
        Ok(())
    }

    #[test]
    fn multi_page_offsets_survive_an_independent_mapping_drop() -> Result<(), CodegenError> {
        if !TargetArch::host_can_publish_wx() {
            return Ok(());
        }
        let mut identity = Function::new(1)?;
        identity.set_return(identity.arg(0)?)?;
        let mut double = Function::new(1)?;
        let input = double.arg(0)?;
        let sum = double.binary(Opcode::Add, input, input)?;
        double.set_return(sum)?;

        let leaves = [
            compile(&identity, &CompileOptions::default())?,
            compile(&double, &CompileOptions::default())?,
        ];
        let batch = leaves
            .iter()
            .cycle()
            .take(8193)
            .cloned()
            .collect::<Vec<_>>();
        let retained = PublishedLeaves::publish(&batch)?;
        drop(batch);
        let other = PublishedLeaves::publish(&leaves)?;
        assert_eq!(other.execute(&[19])?, [19, 38]);
        drop(other);

        let results = retained.execute(&[21])?;
        assert_eq!(results.len(), 8193);
        for (index, result) in results.into_iter().enumerate() {
            assert_eq!(result, if index % 2 == 0 { 21 } else { 42 }, "leaf {index}");
        }
        Ok(())
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "linux")))]
    #[test]
    fn cpu_executes_emitted_add_arm64() -> Result<(), crate::error::CodegenError> {
        use crate::arm64::{PInst, encode};
        let bytes = encode(&[
            PInst::AddReg {
                dest: 0,
                left: 0,
                right: 1,
            },
            PInst::Ret,
        ])?;
        assert_eq!(super::execute(TargetArch::Arm64, &bytes, &[20, 22])?, 42);
        Ok(())
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn cpu_executes_emitted_add_x86_64() -> Result<(), crate::error::CodegenError> {
        use crate::x86_64::{RAX, RDI, RSI, XInst, encode};
        let bytes = encode(&[
            XInst::MovRR { dst: RAX, src: RDI },
            XInst::AddRR {
                dst: RAX,
                right: RSI,
            },
            XInst::Ret,
        ])?;
        assert_eq!(super::execute(TargetArch::X86_64, &bytes, &[20, 22])?, 42);
        Ok(())
    }
}
