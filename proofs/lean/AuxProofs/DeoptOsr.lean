/-!
Formal model of Aux Engine speculation guards, safepoint stack maps, moving-GC
root publication, deoptimization frame reconstruction, and loop OSR entry/exit.

Models:
- `crates/ae-jit/src/safepoint.rs` (`FrameLayout`, `StackMap`, `CompiledFrame`,
  `SafepointError`, `publish`, `deopt`)
- `crates/ae-codegen/src/regalloc.rs` (`PhysicalHome`, `RootLocation`,
  `DeoptPoint`)
- `crates/ae-js-vm/src/exec/jit/deopt.rs` (`SnapshotValue`, `SnapshotSlot`,
  `rebuild_frame`, `bail_region`)
- Spec: `SPEC.md` §5, §9, §14.
-/

namespace AuxProofs.DeoptOsr

/-- Mirrors `ae_js_vm::frame::FrameLayout` geometry. -/
structure FrameLayout where
  registers : Nat
  taggedSpills : Nat
  rawSpills : Nat
  deriving Repr, DecidableEq

/-- Total tagged slots (`0 .. registers` always live, then `taggedSpills`). -/
def FrameLayout.taggedSlots (l : FrameLayout) : Nat :=
  l.registers + l.taggedSpills

/-- Mirrors `ae_jit::safepoint::SafepointError`. -/
inductive SafepointError where
  | unlistedRoot (pc slot taggedSpills : Nat)
  | slotCountMismatch (expected got : Nat)
  | registerOutOfRange (reg registers : Nat)
  | missingGuardResult (idx len : Nat)
  | duplicateHome
  | missingHome (valId : Nat)
  | notPublished
  deriving Repr, DecidableEq

/-- Mirrors `ae_jit::safepoint::StackMap`. Registers `0 .. layout.registers`
    are live by definition; `liveSpill` covers `registers .. taggedSlots`. -/
structure StackMap where
  pc : Nat
  layout : FrameLayout
  liveSpill : Nat → Bool

/-- Predicate mirroring `StackMap::is_tagged_live`. -/
def StackMap.isTaggedLive (m : StackMap) (slot : Nat) : Bool :=
  if slot < m.layout.registers then true
  else if slot < m.layout.taggedSlots then m.liveSpill (slot - m.layout.registers)
  else false

/-- Heap capability (abstract object address; `0` represents null / primitive). -/
abbrev Cap := Nat

/-- Tagged JS value carrying cached bits plus authoritative GC capability. -/
structure TaggedVal where
  bits : Nat
  cap : Cap
  deriving Repr, DecidableEq

/-- Rebuilds cached bits deterministically from the authoritative capability
    (mirrors `Registers::refresh_bits`). -/
def refreshBits (decodeBits : Cap → Nat) (c : Cap) : TaggedVal :=
  { bits := decodeBits c, cap := c }

/-- Checks whether a published root list respects `StackMap` liveness:
    every non-zero capability at slot `i` must be marked live by `m`. -/
def checkRoots (m : StackMap) (caps : List Cap) : Except SafepointError Unit :=
  if caps.length != m.layout.taggedSlots then
    .error (.slotCountMismatch m.layout.taggedSlots caps.length)
  else
    let rec go (idx : Nat) : List Cap → Except SafepointError Unit
      | [] => .ok ()
      | c :: rest =>
        if c != 0 && !m.isTaggedLive idx then
          .error (.unlistedRoot m.pc idx m.layout.taggedSpills)
        else
          go (idx + 1) rest
    go 0 caps

/-- Moving-GC root cell publication state: `some c` iff the slot is rooted. -/
def publishSlot (m : StackMap) (idx : Nat) (c : Cap) : Option Cap :=
  if c != 0 && m.isTaggedLive idx then some c else none

/-- Applying a moving-GC forwarding map `fwd` to one published root slot. -/
def forwardPublished (fwd : Cap → Cap) (slot : Option Cap) : Option Cap :=
  slot.map fwd

/-- Deopt reads back the forwarded capability and refreshes cached bits. -/
def deoptSlot (decodeBits : Cap → Nat) (slot : Option Cap) : TaggedVal :=
  match slot with
  | none => refreshBits decodeBits 0
  | some c => refreshBits decodeBits c

/-- Theorem 1: If a capability in a slot is zero or marked live by the stack
    map, publishing it, running a moving GC (`fwd` with `fwd 0 = 0`), and
    deopting reconstructs the exact forwarded capability and refreshed bits. -/
theorem deopt_after_gc_move_preserves_slot
    (m : StackMap) (fwd : Cap → Cap) (decodeBits : Cap → Nat)
    (idx : Nat) (c : Cap)
    (hZero : fwd 0 = 0)
    (hLive : c ≠ 0 → m.isTaggedLive idx = true) :
    deoptSlot decodeBits (forwardPublished fwd (publishSlot m idx c)) =
      refreshBits decodeBits (fwd c) := by
  by_cases hc : c = 0
  · subst hc
    simp [publishSlot, forwardPublished, deoptSlot, hZero]
  · have hl : m.isTaggedLive idx = true := hLive hc
    simp [publishSlot, forwardPublished, deoptSlot, hc, hl]

/-- Theorem 2: Dead slots (not marked live by `StackMap`) are never rooted,
    ensuring publication unroots stale capabilities so dead objects can be
    collected. -/
theorem dead_slot_unrooted (m : StackMap) (idx : Nat) (c : Cap)
    (hDead : m.isTaggedLive idx = false) :
    publishSlot m idx c = none := by
  simp [publishSlot, hDead]

/-- Helper lemma: `checkRoots.go` succeeding implies every element at offset
    `k` is either `0` or marked live at `idx + k`. -/
theorem checkRoots_go_sound (m : StackMap) :
    ∀ (caps : List Cap) (idx k : Nat) (hk : k < caps.length),
      checkRoots.go m idx caps = .ok () →
      caps[k] ≠ 0 →
      m.isTaggedLive (idx + k) = true
  | [], _, k, hk, _, _ => by cases hk
  | c :: rest, idx, 0, _, hOk, hNe => by
    simp only [checkRoots.go] at hOk
    by_cases hBad : (c != 0 && !m.isTaggedLive idx) = true
    · simp [hBad] at hOk
    · simp only [Bool.not_eq_true, Bool.and_eq_false_iff, bne_eq_false_iff_eq,
        Bool.not_eq_false'] at hBad
      rcases hBad with hZero | hLive
      · exact absurd hZero (by simpa using hNe)
      · simpa using hLive
  | c :: rest, idx, k + 1, hk, hOk, hNe => by
    simp only [checkRoots.go] at hOk
    by_cases hBad : (c != 0 && !m.isTaggedLive idx) = true
    · simp [hBad] at hOk
    · simp only [hBad, ↓reduceIte] at hOk
      have hSub := checkRoots_go_sound m rest (idx + 1) k (Nat.lt_of_succ_lt_succ hk) hOk
        (by simpa using hNe)
      have hIdx : idx + 1 + k = idx + (k + 1) := by omega
      rwa [hIdx] at hSub

/-- Theorem 3: Passing `checkRoots` guarantees every non-zero capability in the
    frame image is covered by `StackMap`, so moving-GC + deopt is exact for all
    slots in `0 .. caps.length`. -/
theorem checkRoots_implies_deopt_exact
    (m : StackMap) (fwd : Cap → Cap) (decodeBits : Cap → Nat)
    (caps : List Cap) (hOk : checkRoots m caps = .ok ())
    (hZero : fwd 0 = 0) (k : Nat) (hk : k < caps.length) :
    deoptSlot decodeBits (forwardPublished fwd (publishSlot m k caps[k])) =
      refreshBits decodeBits (fwd caps[k]) := by
  simp only [checkRoots] at hOk
  by_cases hLen : (caps.length != m.layout.taggedSlots) = true
  · simp [hLen] at hOk
  · simp only [hLen, ↓reduceIte] at hOk
    apply deopt_after_gc_move_preserves_slot m fwd decodeBits k caps[k] hZero
    intro hNe
    have h := checkRoots_go_sound m caps 0 k hk hOk hNe
    simpa using h

/-- Theorem 4: Any non-zero capability in an unlisted spill slot causes
    `checkRoots` to fail closed with `SafepointError.unlistedRoot`. -/
theorem unlisted_root_rejected
    (m : StackMap) (prefixCaps : List Cap) (c : Cap) (suffixCaps : List Cap)
    (hLen : (prefixCaps ++ c :: suffixCaps).length = m.layout.taggedSlots)
    (hPrefixOk : ∀ (i : Nat) (hi : i < prefixCaps.length),
      prefixCaps[i] = 0 ∨ m.isTaggedLive i = true)
    (hNonZero : c ≠ 0)
    (hDead : m.isTaggedLive prefixCaps.length = false) :
    checkRoots m (prefixCaps ++ c :: suffixCaps) =
      .error (.unlistedRoot m.pc prefixCaps.length m.layout.taggedSpills) := by
  have go_append : ∀ (pre : List Cap) (idx : Nat),
      (∀ (i : Nat) (hi : i < pre.length), pre[i] = 0 ∨ m.isTaggedLive (idx + i) = true) →
      m.isTaggedLive (idx + pre.length) = false →
      checkRoots.go m idx (pre ++ c :: suffixCaps) =
        .error (.unlistedRoot m.pc (idx + pre.length) m.layout.taggedSpills) := by
    intro pre
    induction pre with
    | nil =>
      intro idx _ hD
      simp only [List.length_nil, Nat.add_zero] at hD ⊢
      simp only [List.nil_append, checkRoots.go]
      simp [hNonZero, hD]
    | cons p ps ih =>
      intro idx hP hD
      have hHead := hP 0 (Nat.zero_lt_succ _)
      simp only [List.getElem_cons_zero, Nat.add_zero] at hHead
      have hNotBad : (p != 0 && !m.isTaggedLive idx) = false := by
        rcases hHead with hp0 | hpL
        · simp [hp0]
        · simp [hpL]
      simp only [List.cons_append, checkRoots.go, hNotBad, Bool.false_eq_true, ↓reduceIte]
      have hTail : ∀ (i : Nat) (hi : i < ps.length),
          ps[i] = 0 ∨ m.isTaggedLive (idx + 1 + i) = true := by
        intro i hi
        have h := hP (i + 1) (Nat.succ_lt_succ hi)
        have hIdx : idx + (i + 1) = idx + 1 + i := by omega
        simpa [hIdx] using h
      have hD' : m.isTaggedLive (idx + 1 + ps.length) = false := by
        have hIdx : idx + (ps.length + 1) = idx + 1 + ps.length := by omega
        simpa [List.length_cons, hIdx] using hD
      have hRes := ih (idx + 1) hTail hD'
      have hIdx : idx + 1 + ps.length = idx + (ps.length + 1) := by omega
      simpa [List.length_cons, hIdx] using hRes
  simp only [checkRoots, hLen, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte]
  simpa using go_append prefixCaps 0 (by simpa using hPrefixOk) (by simpa using hDead)

/-- Mirrors `ae_js_vm::exec::jit::deopt::SnapshotValue`. -/
inductive SnapshotValue where
  | guard (idx : Nat)
  | num (bits : Nat)
  | bool (v : Bool)
  | undef
  deriving Repr, DecidableEq

/-- Mirrors `ae_js_vm::exec::jit::deopt::SnapshotSlot`. -/
structure SnapshotSlot where
  register : Nat
  value : SnapshotValue
  deriving Repr, DecidableEq

/-- Simplified interpreter frame image for deopt/OSR verification. -/
structure FrameState where
  pc : Nat
  regs : List TaggedVal
  deriving Repr, DecidableEq

def resolveSnapshot (results : List TaggedVal) : SnapshotValue → Except SafepointError TaggedVal
  | .guard idx =>
    match results[idx]? with
    | some v => .ok v
    | none => .error (.missingGuardResult idx results.length)
  | .num bits => .ok { bits := bits, cap := 0 }
  | .bool b => .ok { bits := if b then 1 else 0, cap := 0 }
  | .undef => .ok { bits := 0, cap := 0 }

def applySlot (regs : List TaggedVal) (results : List TaggedVal) (slot : SnapshotSlot) :
    Except SafepointError (List TaggedVal) :=
  if slot.register < regs.length then
    match resolveSnapshot results slot.value with
    | .ok v => .ok (regs.set slot.register v)
    | .error e => .error e
  else
    .error (.registerOutOfRange slot.register regs.length)

def applySlots (regs : List TaggedVal) (results : List TaggedVal) :
    List SnapshotSlot → Except SafepointError (List TaggedVal)
  | [] => .ok regs
  | s :: rest =>
    match applySlot regs results s with
    | .ok regs' => applySlots regs' results rest
    | .error e => .error e

/-- Mirrors `Interp::rebuild_frame` (`crates/ae-js-vm/src/exec/jit/deopt.rs`). -/
def rebuildFrame (entry : FrameState) (targetPc : Nat) (slots : List SnapshotSlot)
    (results : List TaggedVal) : Except SafepointError FrameState :=
  match applySlots entry.regs results slots with
  | .ok regs' => .ok { pc := targetPc, regs := regs' }
  | .error e => .error e

/-- Theorem 5: `applySlot` preserves register file length (never grows or
    shrinks the interpreter frame). -/
theorem applySlot_preserves_length (regs results : List TaggedVal) (slot : SnapshotSlot)
    (regs' : List TaggedVal) (h : applySlot regs results slot = .ok regs') :
    regs'.length = regs.length := by
  unfold applySlot at h
  by_cases hLt : slot.register < regs.length
  · simp [hLt] at h
    cases hRes : resolveSnapshot results slot.value with
    | error e => simp [hRes] at h
    | ok v =>
      simp [hRes] at h
      subst h
      simp
  · simp [hLt] at h

/-- Theorem 6: `rebuildFrame` preserves register count and lands at `targetPc`. -/
theorem rebuildFrame_preserves_geometry (entry : FrameState) (targetPc : Nat)
    (slots : List SnapshotSlot) (results : List TaggedVal) (out : FrameState)
    (h : rebuildFrame entry targetPc slots results = .ok out) :
    out.pc = targetPc ∧ out.regs.length = entry.regs.length := by
  have hGo : ∀ (ss : List SnapshotSlot) (rs rs' : List TaggedVal),
      applySlots rs results ss = .ok rs' → rs'.length = rs.length := by
    intro ss
    induction ss with
    | nil =>
      intro rs rs' hOk
      simp only [applySlots, Except.ok.injEq] at hOk
      subst hOk; rfl
    | cons s rest ih =>
      intro rs rs' hOk
      simp only [applySlots] at hOk
      cases hOne : applySlot rs results s with
      | error e => simp [hOne] at hOk
      | ok mid =>
        simp [hOne] at hOk
        exact (ih mid rs' hOk).trans (applySlot_preserves_length rs results s mid hOne)
  unfold rebuildFrame at h
  cases hAll : applySlots entry.regs results slots with
  | error e => simp [hAll] at h
  | ok rs' =>
    simp [hAll] at h
    subst h
    exact ⟨rfl, hGo slots entry.regs rs' hAll⟩

/-- Theorem 7: Out-of-range snapshot registers fail closed rather than silently
    dropping writes or indexing out of bounds. -/
theorem out_of_range_slot_rejected (entry : FrameState) (targetPc : Nat)
    (slot : SnapshotSlot) (rest : List SnapshotSlot) (results : List TaggedVal)
    (hOob : entry.regs.length ≤ slot.register) :
    rebuildFrame entry targetPc (slot :: rest) results =
      .error (.registerOutOfRange slot.register entry.regs.length) := by
  have hNotLt : ¬ slot.register < entry.regs.length := Nat.not_lt.mpr hOob
  simp [rebuildFrame, applySlots, applySlot, hNotLt]

/-- Theorem 8: Speculative guard-failure reconstruction equals the exact
    reference interpreter state when the snapshot agrees with the interpreter. -/
theorem guard_failure_rebuild_exact (entry interp : FrameState)
    (slots : List SnapshotSlot) (results : List TaggedVal)
    (rebuilt : FrameState)
    (hOk : rebuildFrame entry interp.pc slots results = .ok rebuilt)
    (hAgree : ∀ (rs' : List TaggedVal),
      applySlots entry.regs results slots = .ok rs' → rs' = interp.regs) :
    rebuilt = interp := by
  unfold rebuildFrame at hOk
  cases hAll : applySlots entry.regs results slots with
  | error e => simp [hAll] at hOk
  | ok rs' =>
    simp [hAll] at hOk
    subst hOk
    have hEq := hAgree rs' hAll
    cases interp
    simp at hEq ⊢
    exact hEq

/-- Loop OSR state (mirrors `ae-js-vm` numeric loop OSR entry/exit). -/
structure OsrLoopState where
  headerPc : Nat
  exitPc : Nat
  regs : List TaggedVal
  deriving Repr, DecidableEq

/-- Entering OSR snapshots the interpreter registers at `headerPc`. -/
def osrEnter (frame : FrameState) (exitPc : Nat) : OsrLoopState :=
  { headerPc := frame.pc, exitPc := exitPc, regs := frame.regs }

/-- Exiting OSR via deopt (e.g., overflow/type guard) restores `headerPc` and
    authoritative register slots. -/
def osrDeopt (s : OsrLoopState) (decodeBits : Cap → Nat) (m : StackMap)
    (fwd : Cap → Cap) (caps : List Cap) : FrameState :=
  let refreshed := (List.range caps.length).map fun i =>
    deoptSlot decodeBits (forwardPublished fwd (publishSlot m i (caps.getD i 0)))
  { pc := s.headerPc, regs := refreshed }

/-- Theorem 9: Entering OSR and immediately deopting at the loop header (with
    matching stack map and no GC movement) reproduces the exact interpreter
    `FrameState` bit-for-bit. -/
theorem osr_enter_deopt_identity
    (frame : FrameState) (exitPc : Nat)
    (m : StackMap) (decodeBits : Cap → Nat)
    (caps : List Cap)
    (hLen : caps.length = frame.regs.length)
    (hOk : checkRoots m caps = .ok ())
    (hBits : ∀ (k : Nat), k < caps.length →
      frame.regs.getD k { bits := 0, cap := 0 } = refreshBits decodeBits (caps.getD k 0)) :
    osrDeopt (osrEnter frame exitPc) decodeBits m id caps = frame := by
  have hRegs : (osrDeopt (osrEnter frame exitPc) decodeBits m id caps).regs = frame.regs := by
    apply List.ext_getElem
    · simp [osrDeopt, hLen]
    · intro i hi1 hi2
      have hiCaps : i < caps.length := by simpa [osrDeopt] using hi1
      simp only [osrDeopt, List.getElem_map, List.getElem_range]
      have hGetD : caps.getD i 0 = caps[i] := by simp [List.getD_eq_getElem?_getD, hiCaps]
      rw [hGetD]
      have hExact := checkRoots_implies_deopt_exact m id decodeBits caps hOk rfl i hiCaps
      rw [hExact]
      have hRef := hBits i hiCaps
      rw [hGetD] at hRef
      have hFrameGetD : frame.regs.getD i { bits := 0, cap := 0 } = frame.regs[i] := by
        simp [List.getD_eq_getElem?_getD, hi2]
      rw [hFrameGetD] at hRef
      exact hRef.symm
  cases frame
  simp [osrDeopt, osrEnter] at hRegs ⊢
  exact hRegs

/-- Mirrors `ae_codegen::regalloc::PhysicalHome`. -/
inductive PhysicalHome where
  | gpr (idx : Nat)
  | fpr (idx : Nat)
  | stackSlot (offset : Nat)
  deriving Repr, DecidableEq

/-- Mirrors `ae_codegen::regalloc::RootLocation`. -/
structure RootLocation where
  valId : Nat
  home : PhysicalHome
  deriving Repr, DecidableEq

/-- Reads every live value in a `DeoptPoint` from machine storage. -/
def reconstructFromHomes (machine : PhysicalHome → Nat) (locs : List RootLocation) :
    List (Nat × Nat) :=
  locs.map fun loc => (loc.valId, machine loc.home)

/-- Updates one machine home without disturbing any other home. -/
def writeHome (machine : PhysicalHome → Nat) (h : PhysicalHome) (v : Nat) :
    PhysicalHome → Nat :=
  fun h' => if h' = h then v else machine h'

/-- Theorem 10 (non-aliasing / injectivity of `DeoptPoint` homes):
    Writing a value into a home not listed in `locs` leaves the reconstructed
    snapshot completely unchanged. -/
theorem write_disjoint_home_preserves_deopt
    (machine : PhysicalHome → Nat) (locs : List RootLocation)
    (h : PhysicalHome) (v : Nat)
    (hDisjoint : ∀ loc ∈ locs, loc.home ≠ h) :
    reconstructFromHomes (writeHome machine h v) locs =
      reconstructFromHomes machine locs := by
  induction locs with
  | nil => rfl
  | cons loc rest ih =>
    have hHead : loc.home ≠ h := hDisjoint loc (List.mem_cons_self ..)
    have hTail : ∀ l ∈ rest, l.home ≠ h := fun l hl => hDisjoint l (List.mem_cons_of_mem _ hl)
    simp only [reconstructFromHomes, List.map_cons, writeHome, hHead, ↓reduceIte]
    exact congrArg (List.cons (loc.valId, machine loc.home)) (ih hTail)

end AuxProofs.DeoptOsr
