/-!
Formal model of Aux Engine canonical IPC wire codecs (`ae-ipc-schema`).

Models:
- `crates/ae-ipc-schema/src/generated/wire.rs` (`WireWriter`, `WireReader`,
  5-byte interface header, canonical `bool`, `u16le`, `u32le`, bounded `bytes`,
  bounded `vec_len`, sequential unique non-zero `handle`, `finish`)
- `crates/ae-ipc-schema/src/legacy_bridge.rs` (`Hello` / `Reject` version-range
  validity check `min_version <= max_version`, matching `HOST-10b` `6aec9e9d3`)
- Spec: `SPEC.md` §4 and §5.
-/

namespace AuxProofs.IpcWire

abbrev Byte := Nat
abbrev RawHandle := Nat

/-- Mirrors `ae_ipc_schema::WireError`. -/
inductive WireError where
  | unexpectedEof
  | trailingBytes
  | unknownVariant (tag : Nat)
  | blobTooLong
  | unsupportedVersion (ver : Nat)
  | emptyVersionRange
  | invalidDomainValue
  deriving Repr, DecidableEq

/-- Encodes a `u16` into 2 little-endian bytes. -/
def encodeU16LE (v : Nat) : List Byte :=
  [v % 256, (v / 256) % 256]

/-- Decodes 2 little-endian bytes into a `u16` plus remaining bytes. -/
def decodeU16LE : List Byte → Except WireError (Nat × List Byte)
  | b0 :: b1 :: rest => .ok (b0 + 256 * b1, rest)
  | _ => .error .unexpectedEof

/-- Encodes a `u32` into 4 little-endian bytes. -/
def encodeU32LE (v : Nat) : List Byte :=
  [v % 256, (v / 256) % 256, (v / 65536) % 256, (v / 16777216) % 256]

/-- Decodes 4 little-endian bytes into a `u32` plus remaining bytes. -/
def decodeU32LE : List Byte → Except WireError (Nat × List Byte)
  | b0 :: b1 :: b2 :: b3 :: rest =>
    .ok (b0 + 256 * b1 + 65536 * b2 + 16777216 * b3, rest)
  | _ => .error .unexpectedEof

/-- Theorem 1: `u16le` encode/decode round-trip for every valid `u16` and any
    trailing buffer suffix. -/
theorem u16le_round_trip (v : Nat) (rest : List Byte) (hv : v < 65536) :
    decodeU16LE (encodeU16LE v ++ rest) = .ok (v, rest) := by
  simp only [encodeU16LE, List.cons_append, List.nil_append, decodeU16LE,
    Except.ok.injEq, Prod.mk.injEq, and_true]
  omega

/-- Theorem 2: `u32le` encode/decode round-trip for every valid `u32` and any
    trailing buffer suffix. -/
theorem u32le_round_trip (v : Nat) (rest : List Byte) (hv : v < 4294967296) :
    decodeU32LE (encodeU32LE v ++ rest) = .ok (v, rest) := by
  simp only [encodeU32LE, List.cons_append, List.nil_append, decodeU32LE,
    Except.ok.injEq, Prod.mk.injEq, and_true]
  omega

/-- Canonical boolean encoding (`0` or `1`, mirroring `WireWriter::write_bool`). -/
def encodeBool (b : Bool) : List Byte :=
  [if b then 1 else 0]

/-- Canonical boolean decoding (rejects `>= 2`, mirroring `WireReader::read_bool`). -/
def decodeBool : List Byte → Except WireError (Bool × List Byte)
  | 0 :: rest => .ok (false, rest)
  | 1 :: rest => .ok (true, rest)
  | tag :: _ => .error (.unknownVariant tag)
  | [] => .error .unexpectedEof

/-- Theorem 3: Canonical boolean round-trip. -/
theorem bool_round_trip (b : Bool) (rest : List Byte) :
    decodeBool (encodeBool b ++ rest) = .ok (b, rest) := by
  cases b <;> rfl

/-- Theorem 4: Any non-canonical boolean tag (`>= 2`) fails closed. -/
theorem non_canonical_bool_rejected (tag : Nat) (rest : List Byte) (hBad : 2 ≤ tag) :
    decodeBool (tag :: rest) = .error (.unknownVariant tag) := by
  cases tag with
  | zero => omega
  | succ n =>
    cases n with
    | zero => omega
    | succ m => rfl

/-- 5-byte interface header: `[interface_id: u16le][version: u16le][tag: u8]`. -/
structure Header where
  interfaceId : Nat
  version : Nat
  tag : Nat
  deriving Repr, DecidableEq

def encodeHeader (h : Header) : List Byte :=
  encodeU16LE h.interfaceId ++ encodeU16LE h.version ++ [h.tag]

def decodeHeader (expectedId expectedVer : Nat) (buf : List Byte) :
    Except WireError (Nat × List Byte) :=
  match decodeU16LE buf with
  | .error e => .error e
  | .ok (gotId, buf1) =>
    if gotId != expectedId then
      .error .invalidDomainValue
    else
      match decodeU16LE buf1 with
      | .error e => .error e
      | .ok (gotVer, buf2) =>
        if gotVer != expectedVer then
          .error (.unsupportedVersion gotVer)
        else
          match buf2 with
          | tag :: rest => .ok (tag, rest)
          | [] => .error .unexpectedEof

/-- Theorem 5: 5-byte interface header round-trips cleanly. -/
theorem header_round_trip (h : Header) (rest : List Byte)
    (hId : h.interfaceId < 65536) (hVer : h.version < 65536) :
    decodeHeader h.interfaceId h.version (encodeHeader h ++ rest) = .ok (h.tag, rest) := by
  simp only [encodeHeader, List.append_assoc, List.cons_append, List.nil_append, decodeHeader]
  rw [u16le_round_trip h.interfaceId _ hId]
  simp only [bne_self_eq_false, Bool.false_eq_true, ↓reduceIte]
  rw [u16le_round_trip h.version _ hVer]
  simp

/-- Theorem 6: Mismatched interface IDs fail closed with `invalidDomainValue`. -/
theorem header_rejects_wrong_interface (expectedId gotId ver tag : Nat) (rest : List Byte)
    (hGot : gotId < 65536) (hNe : gotId ≠ expectedId) :
    decodeHeader expectedId ver (encodeHeader { interfaceId := gotId, version := ver, tag := tag } ++ rest) =
      .error .invalidDomainValue := by
  simp only [encodeHeader, List.append_assoc, decodeHeader]
  rw [u16le_round_trip gotId _ hGot]
  simp [hNe]

/-- Theorem 7: Mismatched protocol versions fail closed with `unsupportedVersion`. -/
theorem header_rejects_wrong_version (id expectedVer gotVer tag : Nat) (rest : List Byte)
    (hId : id < 65536) (hGot : gotVer < 65536) (hNe : gotVer ≠ expectedVer) :
    decodeHeader id expectedVer (encodeHeader { interfaceId := id, version := gotVer, tag := tag } ++ rest) =
      .error (.unsupportedVersion gotVer) := by
  simp only [encodeHeader, List.append_assoc, decodeHeader]
  rw [u16le_round_trip id _ hId]
  simp only [bne_self_eq_false, Bool.false_eq_true, ↓reduceIte]
  rw [u16le_round_trip gotVer _ hGot]
  simp [hNe]

/-- Bounded byte-slice encoder (mirrors `WireWriter::write_bytes`). -/
def encodeBytes (maxBytes : Nat) (payload : List Byte) : Except WireError (List Byte) :=
  if payload.length > maxBytes || payload.length >= 4294967296 then
    .error .blobTooLong
  else
    .ok (encodeU32LE payload.length ++ payload)

/-- Bounded byte-slice decoder (mirrors `WireReader::read_bytes`). -/
def decodeBytes (maxBytes : Nat) (buf : List Byte) : Except WireError (List Byte × List Byte) :=
  match decodeU32LE buf with
  | .error e => .error e
  | .ok (len, body) =>
    if len > maxBytes then
      .error .blobTooLong
    else if body.length < len then
      .error .unexpectedEof
    else
      .ok (body.take len, body.drop len)

/-- Theorem 8: Bounded byte-slice encode/decode round-trip. -/
theorem bytes_round_trip (maxBytes : Nat) (payload rest : List Byte)
    (hBound : payload.length ≤ maxBytes) (hU32 : payload.length < 4294967296) :
    ∃ encoded, encodeBytes maxBytes payload = .ok encoded ∧
      decodeBytes maxBytes (encoded ++ rest) = .ok (payload, rest) := by
  refine ⟨encodeU32LE payload.length ++ payload, ?_, ?_⟩
  · simp [encodeBytes, Nat.not_lt.mpr hBound, hU32]
  · simp only [List.append_assoc, decodeBytes]
    rw [u32le_round_trip payload.length (payload ++ rest) hU32]
    have hNotGt : ¬ payload.length > maxBytes := Nat.not_lt.mpr hBound
    have hNotLt : ¬ (payload ++ rest).length < payload.length := by simp
    simp [hNotGt, hNotLt]

/-- Theorem 9: Any wire length prefix exceeding `maxBytes` fails closed with
    `blobTooLong` without allocating or reading payload bytes. -/
theorem bytes_oversized_rejected (maxBytes len : Nat) (body : List Byte)
    (hU32 : len < 4294967296) (hOver : maxBytes < len) :
    decodeBytes maxBytes (encodeU32LE len ++ body) = .error .blobTooLong := by
  simp only [decodeBytes]
  rw [u32le_round_trip len body hU32]
  simp [hOver]

/-- Mirrors `WireReader::read_vec_len` bounded pre-allocation guard. -/
def readVecLen (maxLen : Nat) (buf : List Byte) : Except WireError (Nat × List Byte) :=
  match decodeU32LE buf with
  | .error e => .error e
  | .ok (len, rest) =>
    if len > maxLen then
      .error .invalidDomainValue
    else if len > rest.length then
      .error .unexpectedEof
    else
      .ok (len, rest)

/-- Theorem 10: `readVecLen` never authorizes allocation beyond `maxLen` or
    beyond the remaining wire bytes. -/
theorem readVecLen_bounded (maxLen : Nat) (buf : List Byte) (len : Nat) (rest : List Byte)
    (hOk : readVecLen maxLen buf = .ok (len, rest)) :
    len ≤ maxLen ∧ len ≤ rest.length := by
  unfold readVecLen at hOk
  cases hU : decodeU32LE buf with
  | error e => simp [hU] at hOk
  | ok p =>
    rcases p with ⟨l, r⟩
    simp only [hU] at hOk
    by_cases hMax : l > maxLen
    · simp [hMax] at hOk
    · by_cases hRem : l > r.length
      · simp [hMax, hRem] at hOk
      · simp [hMax, hRem] at hOk
        rcases hOk with ⟨rfl, rfl⟩
        exact ⟨Nat.not_lt.mp hMax, Nat.not_lt.mp hRem⟩

/-- Mirrors `WireReader::finish` totality check (no trailing bytes or unused handles). -/
def finish (remaining : List Byte) (handles : List RawHandle) (cursor : Nat) :
    Except WireError Unit :=
  if remaining.length != 0 then .error .trailingBytes
  else if cursor != handles.length then .error .invalidDomainValue
  else .ok ()

/-- Theorem 11: Trailing bytes always cause `finish` to fail closed. -/
theorem trailing_bytes_rejected (b : Byte) (rest : List Byte)
    (handles : List RawHandle) (cursor : Nat) :
    finish (b :: rest) handles cursor = .error .trailingBytes := by
  simp [finish]

/-- Mirrors `WireReader::read_handle`: sequential index, non-zero, no duplicates. -/
def readHandle (handles : List RawHandle) (cursor : Nat) (buf : List Byte) :
    Except WireError (RawHandle × Nat × List Byte) :=
  match decodeU32LE buf with
  | .error e => .error e
  | .ok (idx, rest) =>
    if idx != cursor then
      .error .invalidDomainValue
    else
      match handles[idx]? with
      | none => .error .invalidDomainValue
      | some raw =>
        if raw == 0 || (handles.take idx).contains raw then
          .error .invalidDomainValue
        else
          .ok (raw, idx + 1, rest)

/-- Theorem 12: Zero handle tokens are always rejected. -/
theorem zero_handle_rejected (handles : List RawHandle) (cursor : Nat) (rest : List Byte)
    (hCur : cursor < 4294967296)
    (hZero : handles[cursor]? = some 0) :
    readHandle handles cursor (encodeU32LE cursor ++ rest) = .error .invalidDomainValue := by
  simp only [readHandle]
  rw [u32le_round_trip cursor rest hCur]
  simp [hZero]

/-- Theorem 13: Out-of-order handle indices are always rejected. -/
theorem handle_index_mismatch_rejected (handles : List RawHandle) (cursor idx : Nat)
    (rest : List Byte) (hIdx : idx < 4294967296) (hNe : idx ≠ cursor) :
    readHandle handles cursor (encodeU32LE idx ++ rest) = .error .invalidDomainValue := by
  simp only [readHandle]
  rw [u32le_round_trip idx rest hIdx]
  simp [hNe]

/-- Legacy v5 handshake `Hello` / `Reject` message (mirrors `HOST-10b`). -/
structure VersionRange where
  minVersion : Nat
  maxVersion : Nat
  deriving Repr, DecidableEq

def encodeVersionRange (r : VersionRange) : Except WireError (List Byte) :=
  if r.minVersion > r.maxVersion then
    .error .emptyVersionRange
  else if r.minVersion >= 65536 || r.maxVersion >= 65536 then
    .error .invalidDomainValue
  else
    .ok (encodeU16LE r.minVersion ++ encodeU16LE r.maxVersion)

def decodeVersionRange (buf : List Byte) : Except WireError VersionRange :=
  match decodeU16LE buf with
  | .error e => .error e
  | .ok (minV, rest1) =>
    match decodeU16LE rest1 with
    | .error e => .error e
    | .ok (maxV, rest2) =>
      if rest2.length != 0 then
        .error .trailingBytes
      else if minV > maxV then
        .error .emptyVersionRange
      else
        .ok { minVersion := minV, maxVersion := maxV }

/-- Theorem 14: Inverted version ranges (`min > max`) are rejected on decode. -/
theorem version_range_rejects_inverted (minV maxV : Nat)
    (hMin : minV < 65536) (hMax : maxV < 65536) (hInv : maxV < minV) :
    decodeVersionRange (encodeU16LE minV ++ encodeU16LE maxV) = .error .emptyVersionRange := by
  unfold decodeVersionRange
  rw [u16le_round_trip minV (encodeU16LE maxV) hMin]
  dsimp only
  have hMax' : decodeU16LE (encodeU16LE maxV) = .ok (maxV, []) := by
    simpa using u16le_round_trip maxV [] hMax
  rw [hMax']
  simp [hInv]

/-- Every byte in a real wire buffer lies in `0 .. 255`. -/
def ValidBytes (buf : List Byte) : Prop :=
  ∀ b ∈ buf, b < 256

/-- Theorem 15 (canonical non-malleability for `VersionRange`):
    Decoding any valid byte frame `buf` succeeds only if re-encoding the decoded
    range reproduces `buf` byte-for-byte. -/
theorem version_range_decode_canonical (buf : List Byte) (r : VersionRange)
    (hValid : ValidBytes buf)
    (hDec : decodeVersionRange buf = .ok r) :
    encodeVersionRange r = .ok buf := by
  unfold decodeVersionRange at hDec
  cases buf with
  | nil => simp [decodeU16LE] at hDec
  | cons b0 rest0 =>
    cases rest0 with
    | nil => simp [decodeU16LE] at hDec
    | cons b1 rest1 =>
      cases rest1 with
      | nil => simp [decodeU16LE] at hDec
      | cons b2 rest2 =>
        cases rest2 with
        | nil => simp [decodeU16LE] at hDec
        | cons b3 rest3 =>
          simp only [decodeU16LE] at hDec
          cases rest3 with
          | cons _ _ => simp at hDec
          | nil =>
            have hb0 : b0 < 256 := hValid b0 (by simp)
            have hb1 : b1 < 256 := hValid b1 (by simp)
            have hb2 : b2 < 256 := hValid b2 (by simp)
            have hb3 : b3 < 256 := hValid b3 (by simp)
            dsimp only [Byte] at b0 b1 b2 b3 hb0 hb1 hb2 hb3
            simp only [List.length_nil, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte] at hDec
            by_cases hInv : (b0 + 256 * b1) > (b2 + 256 * b3)
            · simp [hInv] at hDec
            · simp [hInv] at hDec
              subst hDec
              unfold encodeVersionRange
              have hNotInv : ¬ (b0 + 256 * b1 > b2 + 256 * b3) := hInv
              have hNotMin : ¬ (b0 + 256 * b1 >= 65536) := by omega
              have hNotMax : ¬ (b2 + 256 * b3 >= 65536) := by omega
              simp only [hNotInv, hNotMin, hNotMax, decide_false, Bool.false_eq_true,
                Bool.or_self, ↓reduceIte, encodeU16LE, List.cons_append, List.nil_append,
                Except.ok.injEq, List.cons.injEq, and_true]
              exact ⟨by rw [Nat.add_mul_mod_self_left, Nat.mod_eq_of_lt hb0],
                by rw [Nat.add_mul_div_left _ _ (by decide : 0 < 256), Nat.div_eq_of_lt hb0, Nat.zero_add, Nat.mod_eq_of_lt hb1],
                by rw [Nat.add_mul_mod_self_left, Nat.mod_eq_of_lt hb2],
                by rw [Nat.add_mul_div_left _ _ (by decide : 0 < 256), Nat.div_eq_of_lt hb2, Nat.zero_add, Nat.mod_eq_of_lt hb3]⟩

end AuxProofs.IpcWire
