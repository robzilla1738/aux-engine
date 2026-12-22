use super::super::SHORT_TEXT_UNITS;
use super::*;
use crate::exec::{PendingRegexpMatch, regexp_static_slot_from_units};

/// The four Unicode normalization forms of UAX #15.
#[derive(Clone, Copy, Debug)]
enum NormalizeForm {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

impl NormalizeForm {
    /// Normalize UTF-16 code units, keeping unpaired surrogates verbatim.
    ///
    /// ICU4X normalizers accept `&str`, so ill-formed runs are split out and
    /// copied through unchanged. A lone surrogate can neither decompose nor
    /// compose, so treating it as a boundary matches the normalization of a
    /// code-point stream that still contains it.
    fn normalize_units(self, units: &[u16]) -> Vec<u16> {
        let mut out = Vec::with_capacity(units.len());
        let mut index = 0;
        while index < units.len() {
            let start = index;
            while index < units.len() {
                let unit = units[index];
                if (0xD800..0xDC00).contains(&unit) {
                    if index + 1 < units.len() && (0xDC00..0xE000).contains(&units[index + 1]) {
                        index += 2;
                        continue;
                    }
                    break;
                }
                if (0xDC00..0xE000).contains(&unit) {
                    break;
                }
                index += 1;
            }
            if start < index {
                let run: String = char::decode_utf16(units[start..index].iter().copied())
                    .map(|decoded| decoded.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect();
                out.extend(self.normalize_str(&run).encode_utf16());
            }
            if index < units.len() {
                out.push(units[index]);
                index += 1;
            }
        }
        out
    }

    fn normalize_str(self, text: &str) -> String {
        let normalized = match self {
            Self::Nfc => ComposingNormalizer::new_nfc().normalize(text),
            Self::Nfd => DecomposingNormalizer::new_nfd().normalize(text),
            Self::Nfkc => ComposingNormalizer::new_nfkc().normalize(text),
            Self::Nfkd => DecomposingNormalizer::new_nfkd().normalize(text),
        };
        normalized.into_owned()
    }
}

impl<'gc> Interp<'gc> {
    /// String.prototype.isWellFormed / toWellFormed: Unicode well-formedness
    /// is the absence of unpaired surrogates in the UTF-16 code-unit view. The
    /// receiver is read as units, not as lossy text, so a lone surrogate stays
    /// lone and reports `false`.
    pub(crate) fn str_well_formed(
        &mut self,
        this: Val<'gc>,
        convert: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(this) {
            return Err(self.type_error("String.prototype method called on null or undefined"));
        }
        let units = self.string_units(this)?;
        let mut well = true;
        let mut index = 0usize;
        while index < units.len() {
            let unit = units[index];
            if (0xD800..0xDC00).contains(&unit) {
                if index + 1 < units.len() && (0xDC00..0xE000).contains(&units[index + 1]) {
                    index += 2;
                    continue;
                }
                well = false;
                break;
            }
            if (0xDC00..0xE000).contains(&unit) {
                well = false;
                break;
            }
            index += 1;
        }
        if !convert {
            return Ok(Val::bool(well));
        }
        if well {
            return self.new_string_units(&units);
        }
        // ECMA-262 §22.1.3.35 step 4: every unpaired surrogate is replaced by
        // U+FFFD; paired surrogates and ordinary units pass through.
        let mut out: Vec<u16> = Vec::with_capacity(units.len());
        let mut index = 0usize;
        while index < units.len() {
            let unit = units[index];
            if (0xD800..0xDC00).contains(&unit) {
                if index + 1 < units.len() && (0xDC00..0xE000).contains(&units[index + 1]) {
                    out.push(unit);
                    out.push(units[index + 1]);
                    index += 2;
                    continue;
                }
                out.push(0xFFFD);
            } else if (0xDC00..0xE000).contains(&unit) {
                out.push(0xFFFD);
            } else {
                out.push(unit);
            }
            index += 1;
        }
        self.new_string_units(&out)
    }

    /// `String.prototype.normalize` (ECMA-262 §22.1.3.13). Accepts only the
    /// four Unicode normalization forms, case-sensitively; the receiver is
    /// coerced before the form, and the form before any normalization work.
    pub(crate) fn str_normalize(
        &mut self,
        this: Val<'gc>,
        form: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(this) {
            return Err(self.type_error("String.prototype.normalize called on null or undefined"));
        }
        let units = self.string_units(this)?;
        let form = if self.is_undefined(form) {
            NormalizeForm::Nfc
        } else {
            let form_units = self.string_units(form)?;
            match form_units.as_slice() {
                [0x004E, 0x0046, 0x0043] => NormalizeForm::Nfc,
                [0x004E, 0x0046, 0x0044] => NormalizeForm::Nfd,
                [0x004E, 0x0046, 0x004B, 0x0043] => NormalizeForm::Nfkc,
                [0x004E, 0x0046, 0x004B, 0x0044] => NormalizeForm::Nfkd,
                _ => return Err(self.range_error("invalid normalization form")),
            }
        };
        let normalized = form.normalize_units(&units);
        self.new_string_units(&normalized)
    }

    /// `RegExp.escape` (`EncodeForRegExpEscape`, proposal-regexp-escaping).
    /// The receiver must be a string; a code point is emitted literally unless
    /// it is a syntax character, a punctuator, whitespace, a line terminator,
    /// or an unpaired surrogate — those become a `\xNN`/`\uNNNN` escape so the
    /// result is a valid pattern under every flag combination.
    pub(crate) fn regexp_escape(&mut self, input: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_primitive_string(input)? {
            return Err(self.type_error("RegExp.escape requires a string"));
        }
        let units = self.string_units(input)?;
        use std::fmt::Write as _;
        let mut out = String::new();
        let mut index = 0usize;
        let mut position = 0usize;
        while let Some(&unit) = units.get(index) {
            // A well-formed pair is one code point; an unpaired surrogate stays
            // a single code unit, which no `String` can hold and which every
            // Unicode-mode pattern needs escaped.
            let low = units
                .get(index + 1)
                .copied()
                .filter(|low| (0xD800..=0xDBFF).contains(&unit) && (0xDC00..=0xDFFF).contains(low));
            let (code, width) = match low {
                Some(low) => (
                    0x1_0000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00),
                    2,
                ),
                None => (u32::from(unit), 1),
            };
            if width == 1 && (0xD800..=0xDFFF).contains(&unit) {
                // An unpaired surrogate has no `char` and cannot appear
                // literally in a pattern, so it always takes the escape form.
                let _ = write!(out, "\\u{code:04x}");
                index += 1;
                position += 1;
                continue;
            }
            // `code` is a Unicode scalar value here: pairs were combined and
            // unpaired surrogates were handled above.
            let Some(ch) = char::from_u32(code) else {
                index += width;
                position += 1;
                continue;
            };
            if "^$.*+?()[]{}|/\\".contains(ch) {
                out.push('\\');
                out.push(ch);
            } else if let Some(short) = match ch {
                '\t' => Some("\\t"),
                '\n' => Some("\\n"),
                '\u{b}' => Some("\\v"),
                '\u{c}' => Some("\\f"),
                '\r' => Some("\\r"),
                _ => None,
            } {
                out.push_str(short);
            } else if is_ecma_whitespace(code) {
                if code <= 0xFF {
                    let _ = write!(out, "\\x{code:02x}");
                } else {
                    let _ = write!(out, "\\u{code:04x}");
                }
            } else if (code < 0x80 && !(ch.is_ascii_alphanumeric() || ch == '_'))
                || (position == 0 && ch.is_ascii_alphanumeric())
            {
                // Punctuators and an initial ASCII letter or digit are the two
                // remaining cases that must not appear literally.
                let _ = write!(out, "\\x{code:02x}");
            } else {
                out.push(ch);
            }
            index += width;
            position += 1;
        }
        self.new_string(&out)
    }

    /// Legacy `RegExp.prototype.compile` (ECMA-262 §B.2.4.1): reinitializes
    /// the receiver in place — pattern and flags replace the stored source
    /// exactly as construction would, and lastIndex resets to zero.
    /// `IsRegExp` (ECMA-262 §22.2.2.3): the `Symbol.match` property decides
    /// when present — reading it runs user code — and only its absence falls
    /// back to the internal brand.
    pub(crate) fn is_regexp_spec(&mut self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if !self.is_object(val)? {
            return Ok(false);
        }
        let marker = self.get(val, PKey::Sym(crate::native::SYM_MATCH), val)?;
        if !self.is_undefined(marker) {
            return self.to_boolean(marker);
        }
        self.is_regexp(val)
    }

    /// Sets the `JSON.rawJSON` brand on the object cell.
    pub(crate) fn mutate_raw_json_brand(
        &mut self,
        val: Val<'gc>,
        on: bool,
    ) -> Result<(), Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(());
        };
        self.scope
            .mutate_cell_payload(cell, |object| object.set_raw_json(on))
            .map_err(fail_gc)
    }

    /// `JSON.isRawJSON`'s brand test.
    pub(crate) fn has_raw_json_brand(&mut self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(false);
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(object.raw_json())
    }

    pub(crate) fn regexp_compile_method(
        &mut self,
        this: Val<'gc>,
        pattern: Val<'gc>,
        flags: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_regexp(this)? {
            return Err(self.type_error("RegExp.prototype.compile requires a RegExp receiver"));
        }
        // ECMA-262 §B.2.5.1: the receiver must be an instance created by this
        // realm's %RegExp% constructor. Subclasses and cross-realm instances
        // throw, using the compile function's own realm for the TypeError.
        if let Some(cell) = this.cell {
            let subclass = self.scope.get(cell).map_err(fail_gc)?.derived();
            let created = self
                .scope
                .read_field(cell, |object| object.realm())
                .map_err(fail_gc)?
                .unwrap_or(self.global);
            let here = self.active_realm_global()?;
            if subclass || created != here {
                return Err(
                    self.type_error("RegExp.prototype.compile requires a RegExp from this realm")
                );
            }
        }
        let (source, flag_text, units) = if self.is_regexp(pattern)? {
            if !self.is_undefined(flags) {
                return Err(
                    self.type_error("Cannot supply flags when compiling a RegExp from another")
                );
            }
            let (source, flag_text) = self.regexp_source(pattern)?;
            let units = self.regexp_original_units(pattern)?;
            (source, flag_text, units)
        } else {
            let source = if self.is_undefined(pattern) {
                String::new()
            } else {
                self.to_string(pattern)?
            };
            let flag_text = if self.is_undefined(flags) {
                String::new()
            } else {
                self.to_string(flags)?
            };
            (source, flag_text, None)
        };
        self.regex_cache
            .get(&source, &flag_text)
            .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
        let Some(cell) = this.cell else {
            return Err(host("regexp missing"));
        };
        let units = units.unwrap_or_default();
        self.scope
            .mutate_cell(cell, |object, _| {
                object.assign_text(&source);
                let extra = object.extra_mut();
                extra.assign_flags(&flag_text);
                extra.code_units_mut().clone_from(&units);
            })
            .map_err(fail_gc)?;
        // The lastIndex reset is a strict `[[Set]]` (ECMA-262 §B.2.4.1) — a
        // non-writable own property throws *after* the source and flags have
        // already been replaced.
        self.set(
            this,
            PKey::Str("lastIndex".into()),
            Val::number(0.0),
            this,
            true,
        )?;
        Ok(this)
    }

    /// `RegExpBuiltinExec` (ECMA-262 §22.2.7.2), the builtin matcher behind
    /// `exec`, `test`, and `RegExpExec`.
    ///
    /// `lastIndex` is observable here: step 4 reads it through `Get` +
    /// `ToLength` even for a regexp that is neither global nor sticky, and
    /// every write is a strict `Set`, so a frozen `lastIndex` aborts the
    /// operation with a `TypeError` instead of being silently ignored.
    ///
    /// The subject arrives as exact UTF-16 code units: a String value may hold
    /// an unpaired surrogate, which no `&str` can represent (ECMA-262 §6.1.4).
    /// Ensures a primitive string's UTF-16 code units are cached when longer
    /// than `SHORT_TEXT_UNITS` or non-ASCII, so repeated regex calls borrow the
    /// cached buffer instead of re-encoding or copying the whole input.
    pub(crate) fn ensure_regexp_string_units(
        &mut self,
        val: Val<'gc>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(None);
        };
        if self.kind(cell)? != KIND_STRING {
            return Ok(None);
        }
        let needs_cache = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            object.code_units_slice().is_empty()
                && !object.text().is_empty()
                && (!object.text().is_ascii() || object.text().len() > SHORT_TEXT_UNITS)
        };
        if needs_cache {
            let encoded: Vec<u16> = self
                .scope
                .get(cell)
                .map_err(fail_gc)?
                .text()
                .encode_utf16()
                .collect();
            self.scope
                .mutate_cell_payload(cell, |object| object.extra_mut().set_code_units(encoded))
                .map_err(fail_gc)?;
        }
        Ok(Some(cell))
    }

    /// Coerces `val` to a primitive string `Val<'gc>` without allocating when
    /// it is already a `KIND_STRING`.
    pub(crate) fn coerce_primitive_string(&mut self, val: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_primitive_string(val)? {
            return Ok(val);
        }
        let owned = self.to_string(val)?;
        self.new_string_owned(owned)
    }

    /// Zero-copy `RegExpBuiltinExec` matching against a primitive string cell.
    /// Records lazy match metadata (zero input copy) for Annex B statics.
    pub(crate) fn regexp_test_val(
        &mut self,
        re: Val<'gc>,
        text_val: Val<'gc>,
    ) -> Result<Option<ReMatch>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let re_root = vm.root_native(re);
            let text_root = vm.root_native(text_val);
            let compiled = vm.compiled_regexp(re_root.get(vm))?;
            let flag = compiled.flags();
            let last_index_val = vm.get_str(re_root.get(vm), "lastIndex")?;
            let mut last_index = vm.to_length(last_index_val)?;
            let advancing = flag.global || flag.sticky;
            if !advancing {
                last_index = 0.0;
            }
            let Some(text_cell) = vm.ensure_regexp_string_units(text_root.get(vm))? else {
                let units = vm.string_units(text_root.get(vm))?;
                return vm.regexp_test(re_root.get(vm), &units);
            };
            let found = {
                let object = vm.scope.get(text_cell).map_err(fail_gc)?;
                let mut widened = [0_u16; SHORT_TEXT_UNITS];
                let units: &[u16] =
                    if !object.code_units_slice().is_empty() || object.text().is_empty() {
                        object.code_units_slice()
                    } else {
                        let slice = &mut widened[..object.text().len()];
                        for (unit, byte) in slice.iter_mut().zip(object.text().bytes()) {
                            *unit = u16::from(byte);
                        }
                        slice
                    };
                if last_index > units.len() as f64 {
                    None
                } else {
                    let from = last_index as usize;
                    Some(
                        compiled
                            .exec_units(units, from, false)
                            .map_err(|err| vm.match_error(&err))?,
                    )
                }
            };
            let Some(found) = found else {
                if advancing {
                    vm.set_str(re_root.get(vm), "lastIndex", Val::number(0.0), true)?;
                }
                return Ok(None);
            };
            match found {
                Some(item) => {
                    let matched = to_rematch(&item, &compiled);
                    if advancing {
                        let end = u32::try_from(item.end).unwrap_or(u32::MAX);
                        vm.set_str(
                            re_root.get(vm),
                            "lastIndex",
                            Val::number(f64::from(end)),
                            true,
                        )?;
                    }
                    if let Some(cell) = text_root.get(vm).cell() {
                        vm.note_match_lazy(cell, item.start, item.end, &item.group_spans)?;
                    }
                    Ok(Some(matched))
                }
                None => {
                    if advancing {
                        vm.set_str(re_root.get(vm), "lastIndex", Val::number(0.0), true)?;
                    }
                    Ok(None)
                }
            }
        })
    }

    pub(crate) fn regexp_test(
        &mut self,
        re: Val<'gc>,
        units: &[u16],
    ) -> Result<Option<ReMatch>, Fail<'gc>> {
        let compiled = self.compiled_regexp(re)?;
        let flag = compiled.flags();
        let length = units.len();
        let last_index_val = self.get_str(re, "lastIndex")?;
        let mut last_index = self.to_length(last_index_val)?;
        let advancing = flag.global || flag.sticky;
        if !advancing {
            last_index = 0.0;
        }
        // Step 12.a: a cursor beyond the input fails without attempting a match.
        if last_index > length as f64 {
            if advancing {
                self.set_str(re, "lastIndex", Val::number(0.0), true)?;
            }
            return Ok(None);
        }
        let from = last_index as usize;
        match compiled
            .exec_units(units, from, false)
            .map_err(|err| self.match_error(&err))?
        {
            Some(item) => {
                let matched = to_rematch(&item, &compiled);
                if advancing {
                    let end = u32::try_from(item.end).unwrap_or(u32::MAX);
                    self.set_str(re, "lastIndex", Val::number(f64::from(end)), true)?;
                }
                self.note_match(&matched.groups, units, item.start, item.end)?;
                Ok(Some(matched))
            }
            None => {
                // Step 12.a.i resets the cursor once the scan runs past the end;
                // a sticky failure (step 12.c.i) resets it immediately. Both
                // end at zero, and a non-advancing regexp is never written.
                if advancing {
                    self.set_str(re, "lastIndex", Val::number(0.0), true)?;
                }
                Ok(None)
            }
        }
    }

    pub(crate) fn regexp_exec_at(
        &mut self,
        re: Val<'gc>,
        units: &[u16],
        from: usize,
        _force_sticky: bool,
    ) -> Result<Option<ReMatch>, Fail<'gc>> {
        let compiled = self.compiled_regexp(re)?;
        let found = compiled
            .exec_units(units, from, false)
            .map_err(|err| self.match_error(&err))?;
        Ok(found.as_ref().map(|item| to_rematch(item, &compiled)))
    }

    /// The compiled program for a RegExp receiver.
    ///
    /// `[[OriginalSource]]` and `[[OriginalFlags]]` only change through
    /// construction and `RegExp.prototype.compile`, which both compile
    /// eagerly; execution therefore reuses the cached automaton for the
    /// receiver's current text instead of rebuilding it per call.
    fn compiled_regexp(&mut self, re: Val<'gc>) -> Result<std::rc::Rc<RegExp>, Fail<'gc>> {
        if !self.is_regexp(re)? {
            return Err(self.type_error("Not a RegExp"));
        }
        let Some(cell) = re.cell else {
            return Err(host("regexp missing"));
        };
        let lookup = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            self.regex_cache.get(object.text(), object.flags_str())
        };
        lookup.map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))
    }

    pub(crate) fn regexp_source(&mut self, re: Val<'gc>) -> Result<(String, String), Fail<'gc>> {
        let (source, flags) = self.regexp_parts(re)?;
        Ok((source, flags))
    }

    pub(crate) fn regexp_flags(&mut self, re: Val<'gc>) -> Result<String, Fail<'gc>> {
        Ok(self.regexp_parts(re)?.1)
    }

    /// `RegExpCreate` as the string consumers use it (ECMA-262 §22.2.5.1
    /// steps 2-5 shape): a regexp argument is recompiled from its own source
    /// and flags; anything else stringifies into a fresh unflagged pattern.
    pub(crate) fn regexp_create_from(&mut self, pattern: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_regexp(pattern)? {
            let (source, flags) = self.regexp_source(pattern)?;
            return match self.regexp_original_units(pattern)? {
                Some(units) => self.new_regexp_units(&source, &units, &flags),
                None => self.new_regexp(&source, &flags),
            };
        }
        let source = if self.is_undefined(pattern) {
            String::new()
        } else {
            self.to_string(pattern)?
        };
        self.new_regexp(&source, "")
    }

    /// `regexp_create_from` with an explicit flag override for the
    /// matchAll fallback path, which always constructs global patterns.
    pub(crate) fn regexp_create_from_with_flags(
        &mut self,
        pattern: Val<'gc>,
        flags: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_regexp(pattern)? {
            let (source, _) = self.regexp_source(pattern)?;
            return match self.regexp_original_units(pattern)? {
                Some(units) => self.new_regexp_units(&source, &units, flags),
                None => self.new_regexp(&source, flags),
            };
        }
        let source = if self.is_undefined(pattern) {
            String::new()
        } else {
            self.to_string(pattern)?
        };
        self.new_regexp(&source, flags)
    }

    /// The `JSON.stringify` gap conversion (ECMA-262 §25.5.2 steps 4-7):
    /// boxed numbers and strings unbox first, the numeric count clamps to
    /// the integer range 1-10 with everything below one empty, and a string
    /// gap truncates to ten code units.
    pub(crate) fn json_gap(&mut self, space: Val<'gc>) -> Result<String, Fail<'gc>> {
        let mut space = space;
        if let Some(cell) = space.cell {
            let kind = self.kind(cell)?;
            // The brand check reads the internal slot, but the conversion is
            // the ordinary ToNumber/ToString — an overridden valueOf decides.
            if self.flags(cell)?.0 {
                if kind == crate::cell::KIND_NUMBER {
                    let number = self.to_number(space)?;
                    space = Val::number(number);
                } else if kind == KIND_STRING {
                    let text = self.to_string(space)?;
                    space = self.new_string(&text)?;
                }
            }
        }
        if let Some(n) = self.as_number(space) {
            if !n.is_finite() || n < 1.0 {
                return Ok(String::new());
            }
            let count = n.floor().min(10.0) as usize;
            return Ok(" ".repeat(count));
        }
        if let Some(text) = self.primitive_string(space)? {
            return Ok(text.chars().take(10).collect());
        }
        Ok(String::new())
    }

    /// `InternalizeJSONProperty` (ECMA-262 §25.5.1.1): post-order reviver
    /// walk — children internalize before their holder's own reviver call,
    /// an undefined result deletes the property, anything else replaces it
    /// through an ordinary data definition.
    pub(crate) fn json_internalize(
        &mut self,
        holder: Val<'gc>,
        key: &str,
        reviver: Val<'gc>,
        spans: &std::collections::HashMap<(u32, String), (String, u64)>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.check_stack()?;
        let value = self.get_str(holder, key)?;
        if self.is_object(value)? {
            if self.is_array(value)? {
                let len = value::to_uint32(self.length_of(value)?);
                for index in 0..len {
                    let name = index.to_string();
                    let item = self.json_internalize(value, &name, reviver, spans)?;
                    // Elements write through their canonical index key — the
                    // string form would miss the array element storage.
                    if self.is_undefined(item) {
                        self.delete(value, PKey::Index(index), false)?;
                    } else {
                        self.create_data_property(value, &PKey::Index(index), item)?;
                    }
                }
            } else {
                let keys = self.own_keys(value, true)?;
                for name in keys {
                    let item = self.json_internalize(value, &name, reviver, spans)?;
                    if self.is_undefined(item) {
                        self.delete(value, PKey::Str(name.as_str().into()), false)?;
                    } else {
                        self.create_data_property(value, &PKey::Str(name.into()), item)?;
                    }
                }
            }
        }
        let key_val = self.new_string(key)?;
        // proposal-json-parse-with-source: the reviver's third argument is a
        // plain object carrying the verbatim `source` slice for primitive
        // values and no own properties at all for objects and arrays.
        let context = self.new_object()?;
        if !self.is_object(value)? {
            if let Some(cell) = holder.cell {
                // The source slice belongs to the value exactly as parsed —
                // a reviver that already replaced the slot with a different
                // primitive breaks the association, so the bit identity of the
                // current value must match the parse-time original.
                if let Some((source, original_bits)) =
                    spans.get(&(cell.compressed().raw(), key.to_owned()))
                {
                    if *original_bits == value.raw_bits() {
                        let source_val = self.new_string(source)?;
                        self.create_data_property_or_throw(
                            context,
                            &PKey::Str("source".into()),
                            source_val,
                        )?;
                    }
                }
            }
        }
        self.call_value(reviver, holder, &[key_val, value, context], CallMode::Call)
    }

    /// `RegExpExec` (ECMA-262 §22.2.7.1): the overridable dispatch point for
    /// every regexp consumer — a callable own or inherited `exec` decides,
    /// otherwise the builtin runs after the brand check.
    ///
    /// `text` is the subject in exact UTF-16 code units; the custom-`exec`
    /// argument is rebuilt from them so an unpaired surrogate survives the
    /// call (ECMA-262 §6.1.4).
    /// Zero-copy `RegExpExec` abstract operation taking an already-coerced
    /// primitive string `Val<'gc>`.
    pub(crate) fn regexp_exec_abstract_val(
        &mut self,
        rx: Val<'gc>,
        text_val: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let rx_root = vm.root_native(rx);
            let text_root = vm.root_native(text_val);
            let exec = vm.get_str(rx_root.get(vm), "exec")?;
            if vm.is_callable(exec)? {
                let result =
                    vm.call_value(exec, rx_root.get(vm), &[text_root.get(vm)], CallMode::Call)?;
                if !vm.is_object(result)? && !vm.is_null(result) {
                    return Err(vm.type_error("RegExp exec must return an object or null"));
                }
                return Ok(result);
            }
            let Some(cell) = rx_root.get(vm).cell else {
                return Err(vm.type_error("RegExpExec requires a RegExp receiver"));
            };
            if vm.kind(cell)? != KIND_REGEXP {
                return Err(vm.type_error("RegExpExec requires a RegExp receiver"));
            }
            let has_indices = vm.regexp_parts(rx_root.get(vm))?.1.contains('d');
            match vm.regexp_test_val(rx_root.get(vm), text_root.get(vm))? {
                None => Ok(Val::null()),
                Some(found) => vm.regexp_result_flagged_val(text_root.get(vm), &found, has_indices),
            }
        })
    }

    pub(crate) fn regexp_exec_abstract(
        &mut self,
        rx: Val<'gc>,
        text: &[u16],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let exec = self.get_str(rx, "exec")?;
        if self.is_callable(exec)? {
            let text_val = self.new_string_units(text)?;
            let result = self.call_value(exec, rx, &[text_val], CallMode::Call)?;
            // Step 5.c: anything but an Object or Null is a TypeError. A
            // primitive string is a cell but still not an Object.
            if !self.is_object(result)? && !self.is_null(result) {
                return Err(self.type_error("RegExp exec must return an object or null"));
            }
            return Ok(result);
        }
        let Some(cell) = rx.cell else {
            return Err(self.type_error("RegExpExec requires a RegExp receiver"));
        };
        if self.kind(cell)? != KIND_REGEXP {
            return Err(self.type_error("RegExpExec requires a RegExp receiver"));
        }
        let has_indices = self.regexp_parts(rx)?.1.contains('d');
        match self.regexp_test(rx, text)? {
            None => Ok(Val::null()),
            Some(found) => self.regexp_result_flagged(text, &found, has_indices),
        }
    }

    /// `RegExp.prototype [Symbol.match]` (ECMA-262 §22.2.6.8): non-global
    /// regexps answer a single exec result; global regexps iterate lastIndex,
    /// advancing past empty matches, and collect the matched substrings.
    ///
    /// The empty-match step advances through `AdvanceStringIndex` with
    /// `fullUnicode`, so a `u` (or `v`) pattern never restarts inside a
    /// surrogate pair.
    pub(crate) fn regexp_sym_match(
        &mut self,
        this: Val<'gc>,
        string: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Symbol.match requires an object receiver"));
        }
        let units = self.string_units(string)?;
        let flags_val = self.get_str(this, "flags")?;
        let flags = self.to_string(flags_val)?;
        if !flags.contains('g') {
            return self.regexp_exec_abstract(this, &units);
        }
        // `v` implies the same code-point stepping as `u` even though the
        // `unicode` accessor reports false for it (§22.2.7.3 AdvanceStringIndex
        // is called with HasEitherUnicodeFlag).
        let unicode_val = self.get_str(this, "unicode")?;
        let unicode = self.to_boolean(unicode_val)? || flags.contains('v');
        let zero = Val::number(0.0);
        self.set_str(this, "lastIndex", zero, true)?;
        let result_array = self.new_array()?;
        let mut count = 0u32;
        let mut iterations = 0u64;
        loop {
            iterations += 1;
            if iterations > 1_000_000 {
                return Err(self.type_error("match iteration limit"));
            }
            let item = self.regexp_exec_abstract(this, &units)?;
            if item.cell.is_none() {
                return if count == 0 {
                    Ok(Val::null())
                } else {
                    Ok(result_array)
                };
            }
            let matched = self.get_str(item, "0")?;
            self.create_data_index(result_array, count, matched)?;
            if self.string_units(matched)?.is_empty() {
                let last = self.get_str(this, "lastIndex")?;
                let this_index = self.to_length(last)? as usize;
                let next = advance_string_index(&units, this_index, unicode);
                self.set_str(this, "lastIndex", Val::number(next as f64), true)?;
            }
            count += 1;
        }
    }

    /// `GetSubstitution` (ECMA-262 §22.1.3.13.1) for the string-replacement
    /// path: expands every `$` pattern — `$$`, `$&`, prefix/suffix, and
    /// numeric captures with the two-digit lookahead rule. Named-capture
    /// expansion is absent because the regex engine has no named groups yet.
    ///
    /// Subject, match, captures, and the replacement template all travel as
    /// exact UTF-16 code units and the result is assembled in the same units,
    /// so an unpaired surrogate is copied through instead of lossily replaced
    /// (ECMA-262 §6.1.4).
    pub(crate) fn get_substitution(
        &mut self,
        matched: &[u16],
        whole: &[u16],
        position: usize,
        groups: &[Option<Vec<u16>>],
        replace_string: &[u16],
        named: Option<Val<'gc>>,
    ) -> Result<Vec<u16>, Fail<'gc>> {
        let mut out: Vec<u16> = Vec::new();
        let mut index = 0;
        while index < replace_string.len() {
            let unit = replace_string[index];
            if unit != u16::from(b'$') {
                out.push(unit);
                index += 1;
                continue;
            }
            let next = replace_string.get(index + 1).copied();
            match next {
                Some(next) if next == u16::from(b'$') => {
                    out.push(u16::from(b'$'));
                    index += 2;
                }
                Some(next) if next == u16::from(b'&') => {
                    out.extend_from_slice(matched);
                    index += 2;
                }
                Some(next) if next == u16::from(b'`') => {
                    let head = position.min(whole.len());
                    out.extend_from_slice(&whole[..head]);
                    index += 2;
                }
                Some(next) if next == u16::from(b'\'') => {
                    let tail = position.saturating_add(matched.len()).min(whole.len());
                    out.extend_from_slice(&whole[tail..]);
                    index += 2;
                }
                Some(next) if next == u16::from(b'<') && named.is_some() => {
                    // `$<name>` — scan to the closing `>`; a missing close or
                    // an unknown capture name leaves the text literal per
                    // ECMA-262 §22.1.3.17 GetSubstitution step 11.
                    let mut close = index + 2;
                    while close < replace_string.len() && replace_string[close] != u16::from(b'>') {
                        close += 1;
                    }
                    if close < replace_string.len() {
                        let name = String::from_utf16_lossy(&replace_string[index + 2..close]);
                        let value = self.get_str(named.unwrap_or(Val::undef()), &name)?;
                        if !self.is_undefined(value) {
                            let text = self.string_units(value)?;
                            out.extend_from_slice(&text);
                        }
                        index = close + 1;
                    } else {
                        out.push(u16::from(b'$'));
                        index += 1;
                    }
                }
                Some(next) if (u16::from(b'0')..=u16::from(b'9')).contains(&next) => {
                    // ECMA-262 §22.1.3.17.1 GetSubstitution: the scan takes a
                    // second digit when present and the two-digit number —
                    // leading zero included — wins when it names a real
                    // capture (`$01` is capture 1). Otherwise the one-digit
                    // form applies, and when neither names a capture the
                    // scanned characters are literal output. Capture 0 never
                    // exists, which makes `$0` and `$00` literal.
                    let first = u32::from(next) - u32::from(b'0');
                    let second = replace_string
                        .get(index + 2)
                        .copied()
                        .filter(|digit| (u16::from(b'0')..=u16::from(b'9')).contains(digit));
                    let two = second.map(|digit| first * 10 + (u32::from(digit) - u32::from(b'0')));
                    let count = u32::try_from(groups.len()).unwrap_or(u32::MAX);
                    if let Some(nn) = two.filter(|nn| *nn >= 1 && *nn <= count) {
                        if let Some(Some(text)) =
                            usize::try_from(nn - 1).ok().and_then(|i| groups.get(i))
                        {
                            out.extend_from_slice(text);
                        }
                        index += 3;
                    } else if first >= 1 && first <= count {
                        if let Some(Some(text)) =
                            usize::try_from(first - 1).ok().and_then(|i| groups.get(i))
                        {
                            out.extend_from_slice(text);
                        }
                        index += 2;
                    } else {
                        out.push(u16::from(b'$'));
                        out.push(u16::from(b'0') + u16::try_from(first).unwrap_or(0));
                        if let Some(digit) = second {
                            out.push(digit);
                        }
                        index += if second.is_some() { 3 } else { 2 };
                    }
                }
                _ => {
                    out.push(u16::from(b'$'));
                    index += 1;
                }
            }
        }
        Ok(out)
    }

    /// `RegExp.prototype [Symbol.replace]` (ECMA-262 §22.2.6.10): collects
    /// every match through the overridable RegExpExec first — observing
    /// lastIndex advancement for empty global matches — then composes the
    /// output with function or substitution-string replacements, reading
    /// captures back off the result objects.
    pub(crate) fn regexp_sym_replace(
        &mut self,
        this: Val<'gc>,
        string: Val<'gc>,
        replace: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Symbol.replace requires an object receiver"));
        }
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let string = vm.root_native(string);
            let replace = vm.root_native(replace);
            let units = vm.string_units(string.get(vm))?;
            let length_s = units.len();
            let functional = vm.is_callable(replace.get(vm))?;
            let replace_string = if functional {
                Vec::new()
            } else {
                vm.string_units(replace.get(vm))?
            };
            let flags_val = vm.get_str(this.get(vm), "flags")?;
            let flags = vm.to_string(flags_val)?;
            let global = flags.contains('g');
            let unicode_val = vm.get_str(this.get(vm), "unicode")?;
            let unicode = global && (vm.to_boolean(unicode_val)? || flags.contains('v'));
            if global {
                vm.set_str(this.get(vm), "lastIndex", Val::number(0.0), true)?;
            }
            // Match result objects and capture values live in native vectors
            // across allocation and user callbacks; publish each as a native
            // root rather than a bare Val that a moving collection can stale.
            let mut results: Vec<crate::exec::NativeRoot<'gc>> = Vec::new();
            let mut iterations = 0u64;
            loop {
                iterations += 1;
                if iterations > 1_000_000 {
                    return Err(vm.type_error("replace iteration limit"));
                }
                let item = vm.regexp_exec_abstract(this.get(vm), &units)?;
                if item.cell.is_none() {
                    break;
                }
                let item = vm.root_native(item);
                results.push(item);
                if !global {
                    break;
                }
                let matched = vm.get_str(item.get(vm), "0")?;
                if vm.string_units(matched)?.is_empty() {
                    let last = vm.get_str(this.get(vm), "lastIndex")?;
                    let this_index = vm.to_length(last)? as usize;
                    let next = advance_string_index(&units, this_index, unicode);
                    vm.set_str(this.get(vm), "lastIndex", Val::number(next as f64), true)?;
                }
            }
            let mut accumulated: Vec<u16> = Vec::new();
            let mut next_position = 0usize;
            for item in results {
                let item = item.get(vm);
                let len_val = vm.get_str(item, "length")?;
                let result_len = vm.to_number(len_val)?.max(1.0);
                let captures = result_len as usize - 1;
                let matched_val = vm.get_str(item, "0")?;
                let matched = vm.string_units(matched_val)?;
                let position_val = vm.get_str(item, "index")?;
                let position_raw = vm.to_number(position_val)?;
                let position = position_raw.max(0.0).min(length_s as f64) as usize;
                let mut capture_vals: Vec<crate::exec::NativeRoot<'gc>> = Vec::new();
                let mut capture_texts: Vec<Option<Vec<u16>>> = Vec::new();
                for index in 1..=captures {
                    let cap = vm.get_str(item, &index.to_string())?;
                    let cap = vm.root_native(cap);
                    let cap_value = cap.get(vm);
                    if vm.is_undefined(cap_value) {
                        capture_vals.push(cap);
                        capture_texts.push(None);
                    } else {
                        let text = vm.string_units(cap_value)?;
                        capture_texts.push(Some(text));
                        capture_vals.push(cap);
                    }
                }
                let groups = vm.get_str(item, "groups")?;
                let named_val = vm.root_native(groups);
                let named_value = named_val.get(vm);
                let has_named = !vm.is_undefined(named_value);
                let replacement = if functional {
                    let matched_arg_value = vm.new_string_units(&matched)?;
                    let matched_arg = vm.root_native(matched_arg_value);
                    let units_arg_value = vm.new_string_units(&units)?;
                    let units_arg = vm.root_native(units_arg_value);
                    let mut args = vec![matched_arg.get(vm)];
                    args.extend(capture_vals.iter().map(|root| root.get(vm)));
                    args.push(Val::number(position as f64));
                    args.push(units_arg.get(vm));
                    // ECMA-262 §22.2.6.10 step 16: when the match carries named
                    // captures the groups object is the replacer's final argument.
                    if has_named {
                        args.push(named_val.get(vm));
                    }
                    let called =
                        vm.call_value(replace.get(vm), Val::undef(), &args, CallMode::Call)?;
                    vm.string_units(called)?
                } else {
                    // Step 14.l.i: a substitution string coerces the named captures
                    // through `ToObject` before any `$<name>` expansion, so a
                    // `groups` value that cannot be boxed throws here.
                    let named = if has_named {
                        let object = vm.to_object(named_value)?;
                        Some(vm.root_native(object))
                    } else {
                        None
                    };
                    vm.get_substitution(
                        &matched,
                        &units,
                        position,
                        &capture_texts,
                        &replace_string,
                        named.map(|root| root.get(vm)),
                    )?
                };
                if position >= next_position {
                    let head = next_position.min(length_s);
                    accumulated.extend_from_slice(&units[head..position]);
                    accumulated.extend_from_slice(&replacement);
                    next_position = position.saturating_add(matched.len());
                }
            }
            if next_position < length_s {
                accumulated.extend_from_slice(&units[next_position..]);
            }
            vm.new_string_units(&accumulated)
        })
    }

    /// `RegExp.prototype [Symbol.split]` (ECMA-262 §22.2.6.11): splits through
    /// a species-constructed sticky clone so subclassing and lastIndex never
    /// leak, inserting captures after every emitted segment.
    pub(crate) fn regexp_sym_split(
        &mut self,
        this: Val<'gc>,
        string: Val<'gc>,
        limit: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Symbol.split requires an object receiver"));
        }
        let units = self.string_units(string)?;
        let size = units.len();
        // `SpeciesConstructor` (ECMA-262 §22.2.4.2): constructor lookup,
        // @@species override, falling back to the intrinsic RegExp.
        let ctor_val = self.get_str(this, "constructor")?;
        let species = if self.is_undefined(ctor_val) {
            self.get_str(self.global_val(), "RegExp")?
        } else {
            if !self.is_object(ctor_val)? {
                return Err(self.type_error("RegExp constructor is not an object"));
            }
            let sym_key = PKey::Sym(crate::native::SYM_SPECIES);
            let sp = self.get(ctor_val, sym_key, ctor_val)?;
            if self.is_undefined(sp) || self.is_null(sp) {
                self.get_str(self.global_val(), "RegExp")?
            } else {
                sp
            }
        };
        let flags_val = self.get_str(this, "flags")?;
        let flags = self.to_string(flags_val)?;
        let new_flags = if flags.contains('y') {
            flags.clone()
        } else {
            format!("{flags}y")
        };
        let flags_arg = self.new_string(&new_flags)?;
        let splitter = self.construct(species, vec![this, flags_arg])?;
        let out = self.new_array()?;
        let cap = if self.is_undefined(limit) {
            u32::MAX
        } else {
            let num = self.to_number(limit)?;
            value::to_uint32(num)
        };
        if cap == 0 {
            return Ok(out);
        }
        let mut length_a = 0u32;
        if size == 0 {
            let z = self.regexp_exec_abstract(splitter, &units)?;
            if z.cell.is_none() {
                let whole = self.new_string_units(&units)?;
                self.create_data_index(out, 0, whole)?;
            }
            return Ok(out);
        }
        // Step 9: `u` (or the equivalent `v`) makes the scan advance by code
        // point, exactly as the empty-match loops do elsewhere.
        let unicode_matching = flags.contains('u') || flags.contains('v');
        let mut p = 0usize;
        let mut q = 0usize;
        let mut iterations = 0u64;
        while q < size {
            iterations += 1;
            if iterations > 4_000_000 {
                return Err(self.type_error("split iteration limit"));
            }
            self.set_str(splitter, "lastIndex", Val::number(q as f64), true)?;
            let z = self.regexp_exec_abstract(splitter, &units)?;
            if z.cell.is_none() {
                q = advance_string_index(&units, q, unicode_matching);
                continue;
            }
            let last = self.get_str(splitter, "lastIndex")?;
            let end = self.to_length(last)?.min(size as f64) as usize;
            if end == p {
                q = advance_string_index(&units, q, unicode_matching);
                continue;
            }
            let from = p.min(size);
            let to = q.clamp(from, size);
            let seg_val = self.new_string_units(&units[from..to])?;
            self.create_data_index(out, length_a, seg_val)?;
            length_a += 1;
            if length_a == cap {
                return Ok(out);
            }
            p = end;
            let len_val = self.get_str(z, "length")?;
            let capture_count = (self.to_number(len_val)?.max(1.0) as usize).saturating_sub(1);
            for index in 1..=capture_count {
                let cap_val = self.get_str(z, &index.to_string())?;
                self.create_data_index(out, length_a, cap_val)?;
                length_a += 1;
                if length_a == cap {
                    return Ok(out);
                }
            }
            q = p;
        }
        let tail_val = self.new_string_units(&units[p.min(size)..])?;
        self.create_data_index(out, length_a, tail_val)?;
        Ok(out)
    }

    /// `RegExp.prototype [Symbol.matchAll]` (ECMA-262 §22.2.6.12): clones the
    /// regexp through the species constructor preserving flags and lastIndex,
    /// then answers a live string iterator over the clone.
    pub(crate) fn regexp_sym_match_all(
        &mut self,
        this: Val<'gc>,
        string: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Symbol.matchAll requires an object receiver"));
        }
        let text_units = self.string_units(string)?;
        let ctor_val = self.get_str(this, "constructor")?;
        let species = if self.is_undefined(ctor_val) {
            self.get_str(self.global_val(), "RegExp")?
        } else {
            if !self.is_object(ctor_val)? {
                return Err(self.type_error("RegExp constructor is not an object"));
            }
            let sym_key = PKey::Sym(crate::native::SYM_SPECIES);
            let sp = self.get(ctor_val, sym_key, ctor_val)?;
            if self.is_undefined(sp) || self.is_null(sp) {
                self.get_str(self.global_val(), "RegExp")?
            } else {
                sp
            }
        };
        let flags_val = self.get_str(this, "flags")?;
        let flags = self.to_string(flags_val)?;
        let flags_arg = self.new_string(&flags)?;
        let matcher = self.construct(species, vec![this, flags_arg])?;
        // Steps 4-5: the caller's cursor is copied through `ToLength`, and the
        // write to the clone is a strict set.
        let last = self.get_str(this, "lastIndex")?;
        let last_num = self.to_length(last)?;
        self.set_str(matcher, "lastIndex", Val::number(last_num), true)?;
        let global = flags.contains('g');
        let unicode_val = self.get_str(this, "unicode")?;
        let full_unicode = self.to_boolean(unicode_val)? || flags.contains('v');
        let proto = self
            .kinded_iter_proto(
                "\u{200c}regexp-string-iterator-proto",
                "RegExp String Iterator",
            )?
            .cell()
            .unwrap_or(self.iter_proto);
        let clone_cell = matcher
            .cell
            .ok_or_else(|| host("matchAll clone without a cell"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ITER);
            cell.set_proto(token.field(proto));
            cell.set_target(token.field(clone_cell));
            cell.set_primitive_id(ITER_RE_MATCHALL);
            cell.set_number(if global { 1.0 } else { 0.0 });
            // The cursor lives in the clone's `lastIndex`; `iter_index` carries
            // the `fullUnicode` flag the matched-empty step advances by.
            cell.set_iter_index(u32::from(full_unicode));
            // The subject rides in the cell's exact code units; `text` keeps
            // its lossy display copy (ECMA-262 §6.1.4).
            cell.set_text(String::from_utf16_lossy(&text_units));
            cell.extra_mut().set_code_units(text_units);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// The `CreateRegExpStringIterator` step (ECMA-262 §22.2.9.2.1): each
    /// advance runs RegExpExec on the clone — global matches advance past
    /// empty hits through the clone's own lastIndex, and non-global regexps
    /// yield exactly one result before finishing.
    pub(crate) fn regexp_iterator_step(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (text, global, unicode) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let units = if object.code_units_slice().is_empty() {
                utf16_units(object.text())
            } else {
                object.code_units_slice().to_vec()
            };
            (units, object.number() == 1.0, object.iter_index() != 0)
        };
        let target = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?;
        let Some(target) = target else {
            self.finish_iter(cell)?;
            return self.iter_result(Val::undef(), true);
        };
        let rx = Val::from_cell(target);
        let result = self.regexp_exec_abstract(rx, &text)?;
        if result.cell.is_none() {
            self.finish_iter(cell)?;
            return self.iter_result(Val::undef(), true);
        }
        if !global {
            self.finish_iter(cell)?;
            return self.iter_result(result, false);
        }
        let matched = self.get_str(result, "0")?;
        if self.string_units(matched)?.is_empty() {
            let last = self.get_str(rx, "lastIndex")?;
            let this_index = self.to_length(last)? as usize;
            let next = advance_string_index(&text, this_index, unicode);
            self.set_str(rx, "lastIndex", Val::number(next as f64), true)?;
        }
        self.iter_result(result, false)
    }

    /// `RegExp.prototype [Symbol.search]` (ECMA-262 §22.2.6.9): runs one exec
    /// from the start while restoring the caller-visible lastIndex. The
    /// property is read before and after exec, and only a value that actually
    /// changed is written back.
    pub(crate) fn regexp_sym_search(
        &mut self,
        this: Val<'gc>,
        string: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Symbol.search requires an object receiver"));
        }
        let units = self.string_units(string)?;
        let previous = self.get_str(this, "lastIndex")?;
        let zero = Val::number(0.0);
        if !self.same_value(previous, zero)? {
            self.set_str(this, "lastIndex", zero, true)?;
        }
        let result = self.regexp_exec_abstract(this, &units)?;
        let current = self.get_str(this, "lastIndex")?;
        if !self.same_value(current, previous)? {
            self.set_str(this, "lastIndex", previous, true)?;
        }
        if result.cell.is_none() {
            return Ok(Val::number(-1.0));
        }
        self.get_str(result, "index")
    }

    /// `String.prototype.matchAll` (ECMA-262 §22.1.3.15): regexps must be
    /// global — the check observes the flags getter — then delegation runs
    /// through the well-known method like the other string consumers.
    pub(crate) fn string_proto_match_all(
        &mut self,
        this: Val<'gc>,
        regexp: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(this) {
            return Err(self.type_error("String.prototype.matchAll requires a coercible receiver"));
        }
        if self.is_object(regexp)? {
            if self.is_regexp(regexp)? {
                let flags_val = self.get_str(regexp, "flags")?;
                let flags = self.to_string(flags_val)?;
                if !flags.contains('g') {
                    return Err(self.type_error("matchAll requires a global RegExp"));
                }
            }
            let sym_key = PKey::Sym(crate::native::SYM_MATCH_ALL);
            let method = self.get(regexp, sym_key, regexp)?;
            if !self.is_undefined(method) && !self.is_null(method) {
                if !self.is_callable(method)? {
                    return Err(self.type_error("Symbol.matchAll is not a function"));
                }
                return self.call_value(method, regexp, &[this], CallMode::Call);
            }
        }
        let text = self.to_string(this)?;
        let pattern = self.regexp_create_from_with_flags(regexp, "g")?;
        let sym_key = PKey::Sym(crate::native::SYM_MATCH_ALL);
        let method = self.get(pattern, sym_key, pattern)?;
        let text_val = self.new_string(&text)?;
        self.call_value(method, pattern, &[text_val], CallMode::Call)
    }

    /// `String.prototype.match` (ECMA-262 §22.1.3.12): delegates to the
    /// regexp's `Symbol.match` method, constructing a RegExp from the pattern
    /// when the argument is a plain string.
    pub(crate) fn string_proto_match(
        &mut self,
        this: Val<'gc>,
        regexp: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(this) {
            return Err(self.type_error("String.prototype.match requires a coercible receiver"));
        }
        if self.is_object(regexp)? {
            let sym_key = PKey::Sym(crate::native::SYM_MATCH);
            let method = self.get(regexp, sym_key, regexp)?;
            if !self.is_undefined(method) && !self.is_null(method) {
                if !self.is_callable(method)? {
                    return Err(self.type_error("Symbol.match is not a function"));
                }
                return self.call_value(method, regexp, &[this], CallMode::Call);
            }
        }
        let text = self.to_string(this)?;
        let pattern = self.regexp_create_from(regexp)?;
        let sym_key = PKey::Sym(crate::native::SYM_MATCH);
        let method = self.get(pattern, sym_key, pattern)?;
        let text_val = self.new_string(&text)?;
        self.call_value(method, pattern, &[text_val], CallMode::Call)
    }

    /// `String.prototype.search` (ECMA-262 §22.1.3.17): same delegation shape
    /// through the regexp's `Symbol.search` method.
    pub(crate) fn string_proto_search(
        &mut self,
        this: Val<'gc>,
        regexp: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(this) {
            return Err(self.type_error("String.prototype.search requires a coercible receiver"));
        }
        if self.is_object(regexp)? {
            let sym_key = PKey::Sym(crate::native::SYM_SEARCH);
            let method = self.get(regexp, sym_key, regexp)?;
            if !self.is_undefined(method) && !self.is_null(method) {
                if !self.is_callable(method)? {
                    return Err(self.type_error("Symbol.search is not a function"));
                }
                return self.call_value(method, regexp, &[this], CallMode::Call);
            }
        }
        let text = self.to_string(this)?;
        let pattern = self.regexp_create_from(regexp)?;
        let sym_key = PKey::Sym(crate::native::SYM_SEARCH);
        let method = self.get(pattern, sym_key, pattern)?;
        let text_val = self.new_string(&text)?;
        self.call_value(method, pattern, &[text_val], CallMode::Call)
    }

    /// `RegExp.prototype.flags` (ECMA-262 §22.2.6.4): deliberately generic —
    /// reads the flag properties off the receiver in spec order so subclasses
    /// and proxies observe overrides. `unicodeSets` only joins the string when
    /// `unicode` is absent, matching the mutually-exclusive flag grammar.
    pub(crate) fn regexp_flags_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("RegExp.prototype.flags requires an object receiver"));
        }
        let mut sorted = String::new();
        // Reads happen in exactly the result-string order (ECMA-262 §22.2.6.4
        // steps 3-11) so getters and proxies observe the spec sequence.
        let mut unicode = false;
        for (name, letter) in [
            ("hasIndices", 'd'),
            ("global", 'g'),
            ("ignoreCase", 'i'),
            ("multiline", 'm'),
            ("dotAll", 's'),
        ] {
            let flag_val = self.get_str(this, name)?;
            if self.to_boolean(flag_val)? {
                sorted.push(letter);
            }
        }
        let unicode_val = self.get_str(this, "unicode")?;
        if self.to_boolean(unicode_val)? {
            unicode = true;
            sorted.push('u');
        }
        let usets_val = self.get_str(this, "unicodeSets")?;
        if !unicode && self.to_boolean(usets_val)? {
            sorted.push('v');
        }
        let sticky_val = self.get_str(this, "sticky")?;
        if self.to_boolean(sticky_val)? {
            sorted.push('y');
        }
        self.new_string(&sorted)
    }

    /// `RegExp.prototype.source` (ECMA-262 §22.2.6.13): brand-checks the
    /// regexp internal slots, with the legacy `RegExp.prototype` itself
    /// reporting `(?:)`.
    pub(crate) fn regexp_source_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("RegExp.prototype.source requires a RegExp receiver"));
        };
        if let Some(prototype) = self.regexp_prototype_brand(cell)? {
            // ECMA-262 §22.2.6.13 step 3: only the %RegExp.prototype% of the
            // accessor's own realm answers `(?:)`; every other realm's
            // prototype is a brand failure.
            return if prototype {
                Ok(self.new_string("(?:)")?)
            } else {
                Err(self.type_error("RegExp.prototype.source requires a RegExp receiver"))
            };
        }
        if self.kind(cell)? != KIND_REGEXP {
            return Err(self.type_error("RegExp.prototype.source requires a RegExp receiver"));
        }
        let (text, units) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.text().to_owned(), object.code_units_slice().to_vec())
        };
        if !units.is_empty() {
            return self.new_string_units(&escape_regexp_pattern_units(&units));
        }
        let shown = if text.is_empty() {
            "(?:)".to_owned()
        } else {
            escape_regexp_pattern(&text)
        };
        self.new_string(&shown)
    }

    /// Cross-realm identity of `%RegExp.prototype%` (ECMA-262 §22.2.6.x): a
    /// realm's prototype carries its realm-global on the otherwise unused
    /// `target` edge (stamped at bootstrap). Returns `Some(true)` for the
    /// running accessor's own realm prototype, `Some(false)` for another
    /// realm's, and `None` when the receiver is not an intrinsic prototype.
    fn regexp_prototype_brand(&mut self, cell: Gc<'gc, JsCell>) -> Result<Option<bool>, Fail<'gc>> {
        let marker = self
            .scope
            .read_field(cell, |c| c.target())
            .map_err(fail_gc)?;
        let Some(owner) = marker else {
            return Ok(None);
        };
        let realm = self.active_realm_global()?;
        Ok(Some(owner == realm))
    }

    /// Shared boolean flag accessors (ECMA-262 §22.2.6.5-12): each brand-checks
    /// the regexp internal slots and reports the letter's presence in the
    /// stored flags.
    pub(crate) fn regexp_flag_getter(
        &mut self,
        this: Val<'gc>,
        letter: char,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("RegExp flag accessor requires a RegExp receiver"));
        };
        // ECMA-262 §22.2.6.5 step 3: a receiver that *is* the calling
        // getter's %RegExp.prototype% reads as undefined rather than throwing
        // — every other brand failure, including the same prototype object of
        // a foreign realm, is a TypeError. The check precedes the
        // internal-slot test because the prototype object carries no matcher
        // slots in the spec object model.
        if let Some(prototype) = self.regexp_prototype_brand(cell)? {
            return if prototype {
                Ok(Val::undef())
            } else {
                Err(self.type_error("RegExp flag accessor requires a RegExp receiver"))
            };
        }
        if self.kind(cell)? != KIND_REGEXP {
            return Err(self.type_error("RegExp flag accessor requires a RegExp receiver"));
        }
        let flags = self.regexp_parts(this)?.1;
        Ok(Val::bool(flags.contains(letter)))
    }

    /// `regexp_result` with the `/d` indices shape: the result carries an
    /// `indices` array whose slots mirror the capture positions as
    /// two-element arrays — undefined for non-participating captures — plus a
    /// null-prototype `groups` lookup when the pattern declares names
    /// (ECMA-262 §22.2.7.1 step 36, §22.1.3.2).
    pub(crate) fn regexp_result_flagged(
        &mut self,
        units: &[u16],
        found: &ReMatch,
        has_indices: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let input = self.new_string_units(units)?;
        let from = found.start.min(units.len());
        let to = found.end.clamp(from, units.len());
        let full_slice = units[from..to].to_vec();
        self.build_regexp_result(input, &full_slice, found, has_indices)
    }

    /// Zero-copy match result builder that attaches `input_val` directly as
    /// `result.input` and slices only the matched substring.
    pub(crate) fn regexp_result_flagged_val(
        &mut self,
        input_val: Val<'gc>,
        found: &ReMatch,
        has_indices: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let full_slice = self.with_string_units(input_val, |units| {
            let from = found.start.min(units.len());
            let to = found.end.clamp(from, units.len());
            units[from..to].to_vec()
        })?;
        self.build_regexp_result(input_val, &full_slice, found, has_indices)
    }

    fn build_regexp_result(
        &mut self,
        input_val: Val<'gc>,
        full_slice: &[u16],
        found: &ReMatch,
        has_indices: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let input_root = vm.root_native(input_val);
            let array = vm.new_array()?;
            let array_root = vm.root_native(array);
            let full = vm.new_string_units(full_slice)?;
            vm.create_data_index(array_root.get(vm), 0, full)?;
            for (offset, group) in found.groups.iter().enumerate() {
                let value = match group {
                    Some(text) => vm.new_string_units(text)?,
                    None => Val::undef(),
                };
                let index = u32::try_from(offset.saturating_add(1)).unwrap_or(u32::MAX);
                vm.create_data_index(array_root.get(vm), index, value)?;
            }
            let start = u32::try_from(found.start).unwrap_or(u32::MAX);
            vm.create_data_str(array_root.get(vm), "index", Val::number(f64::from(start)))?;
            vm.create_data_str(array_root.get(vm), "input", input_root.get(vm))?;
            // ECMA-262 §22.2.7.1 step 33-35: the `groups` property is always a
            // data property of the result — undefined for nameless patterns, else
            // a null-prototype object mapping each capture name to its matched
            // text or undefined.
            let groups_val = if found.names.is_empty() {
                Val::undef()
            } else {
                let groups_obj = vm.new_object()?;
                let groups_root = vm.root_native(groups_obj);
                vm.set_prototype(groups_root.get(vm), Val::null(), true)?;
                for name in named_group_order(&found.names) {
                    let value = match resolved_named_capture(&found.names, name, |index| {
                        capture_text(&found.groups, index).is_some()
                    })
                    .and_then(|index| capture_text(&found.groups, index))
                    {
                        Some(units) => vm.new_string_units(units)?,
                        None => Val::undef(),
                    };
                    vm.create_data_str(groups_root.get(vm), name, value)?;
                }
                groups_root.get(vm)
            };
            vm.create_data_str(array_root.get(vm), "groups", groups_val)?;
            if has_indices {
                let indices = vm.new_array()?;
                let indices_root = vm.root_native(indices);
                for (offset, span) in found.spans.iter().enumerate() {
                    let slot = match span {
                        Some((start, end)) => {
                            let pair = vm.new_array()?;
                            let pair_root = vm.root_native(pair);
                            let s32 = u32::try_from(*start).unwrap_or(u32::MAX);
                            let e32 = u32::try_from(*end).unwrap_or(u32::MAX);
                            vm.create_data_index(
                                pair_root.get(vm),
                                0,
                                Val::number(f64::from(s32)),
                            )?;
                            vm.create_data_index(
                                pair_root.get(vm),
                                1,
                                Val::number(f64::from(e32)),
                            )?;
                            pair_root.get(vm)
                        }
                        None => Val::undef(),
                    };
                    let index = u32::try_from(offset).unwrap_or(u32::MAX);
                    vm.create_data_index(indices_root.get(vm), index, slot)?;
                }
                let index_groups = if found.names.is_empty() {
                    Val::undef()
                } else {
                    let groups_obj = vm.new_object()?;
                    let groups_root = vm.root_native(groups_obj);
                    vm.set_prototype(groups_root.get(vm), Val::null(), true)?;
                    for name in named_group_order(&found.names) {
                        let value = match resolved_named_capture(&found.names, name, |index| {
                            capture_span(&found.spans, index).is_some()
                        })
                        .and_then(|index| capture_span(&found.spans, index))
                        {
                            Some((start, end)) => {
                                let pair = vm.new_array()?;
                                let pair_root = vm.root_native(pair);
                                let s32 = u32::try_from(start).unwrap_or(u32::MAX);
                                let e32 = u32::try_from(end).unwrap_or(u32::MAX);
                                vm.create_data_index(
                                    pair_root.get(vm),
                                    0,
                                    Val::number(f64::from(s32)),
                                )?;
                                vm.create_data_index(
                                    pair_root.get(vm),
                                    1,
                                    Val::number(f64::from(e32)),
                                )?;
                                pair_root.get(vm)
                            }
                            None => Val::undef(),
                        };
                        vm.create_data_str(groups_root.get(vm), name, value)?;
                    }
                    groups_root.get(vm)
                };
                vm.create_data_str(indices_root.get(vm), "groups", index_groups)?;
                vm.create_data_str(array_root.get(vm), "indices", indices_root.get(vm))?;
            }
            Ok(array_root.get(vm))
        })
    }

    /// `JSON.stringify` with the replacer argument resolved
    /// (ECMA-262 §25.5.2): a callable replacer transforms each property value
    /// through the holder; an array replacer restricts object serialization
    /// to the listed keys after string conversion and deduplication. The
    /// top-level value serializes through a fresh wrapper object under the
    /// empty key so the replacer observes it exactly like nested properties.
    pub(crate) fn json_stringify_full(
        &mut self,
        value: Val<'gc>,
        gap: &str,
        replacer: Val<'gc>,
    ) -> Result<Option<String>, Fail<'gc>> {
        let func = if self.is_callable(replacer)? {
            Some(replacer)
        } else {
            None
        };
        let mut list: Option<Vec<String>> = None;
        if func.is_none() && self.is_array(replacer)? {
            let len = value::to_uint32(self.length_of(replacer)?);
            let mut keys: Vec<String> = Vec::new();
            for index in 0..len {
                let item = self.get_index(replacer, index)?;
                // String and number entries — primitive or boxed — contribute
                // their string conversion; everything else is skipped
                // (ECMA-262 §25.5.2 step 4.c).
                let convertible = self.is_primitive_string(item)?
                    || self.as_number(item).is_some()
                    || (self.is_object(item)?
                        && matches!(
                            self.kind(item.cell.ok_or_else(|| host("replacer entry missing"))?)?,
                            k if k == crate::cell::KIND_STRING || k == crate::cell::KIND_NUMBER
                        ));
                if !convertible {
                    continue;
                }
                let key = self.to_string(item)?;
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            list = Some(keys);
        }
        let holder = self.new_object()?;
        self.create_data_property(holder, &PKey::Str(String::new().into()), value)?;
        let mut seen = Vec::new();
        // Both the value and the wrapper holder stay pinned, and are re-read
        // through their pins, for the whole walk.
        self.with_native_roots(|vm| {
            let holder = vm.root_native(holder);
            let value = vm.root_native(value);
            let mut walk = |vm: &mut Self, value, holder| {
                vm.json_str_inner(value, "", holder, func, list.as_deref(), gap, 0, &mut seen)
            };
            walk(vm, value.get(vm), holder)
        })
    }

    fn regexp_parts(&mut self, re: Val<'gc>) -> Result<(String, String), Fail<'gc>> {
        if !self.is_regexp(re)? {
            return Err(self.type_error("Not a RegExp"));
        }
        let Some(cell) = re.cell else {
            return Err(host("regexp missing"));
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok((object.text().to_owned(), object.flags_str().to_owned()))
    }

    /// Exact `[[OriginalSource]]` code units of a RegExp receiver whose literal
    /// contained an unpaired surrogate; `None` when `text` is already exact.
    fn regexp_original_units(&self, re: Val<'gc>) -> Result<Option<Vec<u16>>, Fail<'gc>> {
        let Some(cell) = re.cell else {
            return Ok(None);
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        if object.kind() == KIND_REGEXP && !object.code_units_slice().is_empty() {
            return Ok(Some(object.code_units_slice().to_vec()));
        }
        Ok(None)
    }

    /// `regexp_statics` slots 0-8 are the `$1`-`$9` capture texts; slots
    /// 9-13 carry the legacy statics derived from the last match — input,
    /// lastMatch, lastParen, leftContext, rightContext (ECMA-262 §B.2.4).
    /// Positions arrive in the input's own code units.
    /// The statics store display text, so an unpaired surrogate inside a
    /// capture is spelled lossily here — the observable match results built by
    /// `regexp_result_flagged` keep the exact units.
    fn note_match_lazy(
        &mut self,
        input_cell: Gc<'gc, JsCell>,
        start: usize,
        end: usize,
        group_spans: &[Option<(usize, usize)>],
    ) -> Result<(), Fail<'gc>> {
        let same_root = self.regexp_statics.pending.as_ref().is_some_and(|pending| {
            self.scope
                .handle_from_root(&pending.input)
                .is_ok_and(|handle| handle == input_cell)
        });
        if same_root {
            if let Some(pending) = &mut self.regexp_statics.pending {
                pending.start = start;
                pending.end = end;
                pending.groups.clear();
                pending.groups.extend_from_slice(group_spans);
            }
        } else {
            let root = self.scope.root(input_cell).map_err(fail_gc)?;
            let mut groups = self
                .regexp_statics
                .pending
                .take()
                .map_or_else(Vec::new, |old| old.groups);
            groups.clear();
            groups.extend_from_slice(group_spans);
            self.regexp_statics.pending = Some(PendingRegexpMatch {
                input: root,
                start,
                end,
                groups,
            });
        }
        self.regexp_statics.overridden = 0;
        Ok(())
    }

    fn note_match(
        &mut self,
        groups: &[Option<Vec<u16>>],
        units: &[u16],
        start: usize,
        end: usize,
    ) -> Result<(), Fail<'gc>> {
        self.regexp_statics.pending = None;
        self.regexp_statics.overridden = 0;
        for index in 0..9 {
            let text = groups
                .get(index)
                .and_then(|group| group.as_deref())
                .map(String::from_utf16_lossy)
                .unwrap_or_default();
            self.regexp_statics.slots[index].clone_from(&text);
        }
        let slice = |from: usize, to: usize| slice_units(units, from, to);
        String::from_utf16_lossy(units).clone_into(&mut self.regexp_statics.slots[9]);
        self.regexp_statics.slots[10] = slice(start, end);
        let last_paren = groups
            .iter()
            .rev()
            .find_map(|group| {
                group
                    .as_deref()
                    .filter(|text| !text.is_empty())
                    .map(String::from_utf16_lossy)
            })
            .unwrap_or_default();
        self.regexp_statics.slots[11] = last_paren;
        self.regexp_statics.slots[12] = slice(0, start);
        self.regexp_statics.slots[13] = slice(end, units.len());
        Ok(())
    }

    /// §B.2.4 legacy statics accessor pair: both directions brand-check the
    /// receiver against the realm's own `%RegExp%` constructor; the getter
    /// answers the stored static text while the setter discards its value.
    pub(crate) fn regexp_static_getter(
        &mut self,
        this: Val<'gc>,
        slot: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.global_val();
        let ctor = self.get_str(global, "RegExp")?;
        if !self.same_value_zero(this, ctor)? {
            return Err(
                self.type_error("Receiver of RegExp static getter must be the RegExp constructor")
            );
        }
        if slot < 14
            && self.regexp_statics.overridden & (1u16 << slot) == 0
            && let Some(pending) = &self.regexp_statics.pending
        {
            let input_val = Val::from_cell(
                self.scope
                    .handle_from_root(&pending.input)
                    .map_err(fail_gc)?,
            );
            let start = pending.start;
            let end = pending.end;
            let groups = pending.groups.clone();
            let text = self.with_string_units(input_val, |units| {
                regexp_static_slot_from_units(units, start, end, &groups, slot)
            })?;
            self.regexp_statics.slots[slot].clone_from(&text);
            self.regexp_statics.overridden |= 1u16 << slot;
            return self.new_string(&text);
        }
        let text = self
            .regexp_statics
            .slots
            .get(slot)
            .cloned()
            .unwrap_or_default();
        self.new_string(&text)
    }

    pub(crate) fn regexp_static_setter(
        &mut self,
        this: Val<'gc>,
        slot: usize,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.global_val();
        let ctor = self.get_str(global, "RegExp")?;
        if !self.same_value_zero(this, ctor)? {
            return Err(
                self.type_error("Receiver of RegExp static setter must be the RegExp constructor")
            );
        }
        let text = self.to_string(value)?;
        if let Some(entry) = self.regexp_statics.slots.get_mut(slot) {
            *entry = text;
            self.regexp_statics.overridden |= 1u16 << slot;
        }
        Ok(Val::undef())
    }

    #[allow(clippy::too_many_arguments)]
    fn json_str_inner(
        &mut self,
        value: Val<'gc>,
        key: &str,
        holder: crate::exec::NativeRoot<'gc>,
        replacer: Option<Val<'gc>>,
        filter: Option<&[String]>,
        gap: &str,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<Option<String>, Fail<'gc>> {
        self.check_stack()?;
        // The value is a raw pointer into a moving heap and every branch below
        // allocates, so the walk reads it back through a pin instead of reusing
        // the address (ECMA-262 §25.5.2 walks live values).
        self.with_native_roots(|vm| {
            let pinned = vm.root_native(value);
            vm.json_str_body(pinned, key, holder, replacer, filter, gap, depth, seen)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn json_str_body(
        &mut self,
        mut value: crate::exec::NativeRoot<'gc>,
        key: &str,
        holder: crate::exec::NativeRoot<'gc>,
        replacer: Option<Val<'gc>>,
        filter: Option<&[String]>,
        gap: &str,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<Option<String>, Fail<'gc>> {
        // Spec: ECMA-262 §25.5.2.2 (SerializeJSONProperty).
        if self.is_object(value.get(self))? || self.bigint_id(value.get(self)).is_some() {
            let to_json = self.get_str(value.get(self), "toJSON")?;
            if self.is_callable(to_json)? {
                let key = self.new_string(key)?;
                let called = self.call_value(to_json, value.get(self), &[key], CallMode::Call)?;
                value = self.root_native(called);
            }
        }
        if let Some(func) = replacer {
            let key_val = self.new_string(key)?;
            let called = self.call_value(
                func,
                holder.get(self),
                &[key_val, value.get(self)],
                CallMode::Call,
            )?;
            value = self.root_native(called);
        }
        // Raw-JSON objects serialize as their verbatim text, before any of the
        // ordinary object handling below (proposal-json-parse-with-source).
        if self.has_raw_json_brand(value.get(self))? {
            let raw = self.get_str(value.get(self), "rawJSON")?;
            if let Some(cell) = raw.cell {
                if self.kind(cell)? == KIND_STRING {
                    return Ok(Some(self.string_text(raw)?));
                }
            }
        }
        if let Some(cell) = value.get(self).cell {
            let kind = self.kind(cell)?;
            let derived = self.flags(cell)?.0;
            if kind == KIND_STRING && derived {
                // SerializeJSONProperty step 4: the boxed primitive converts
                // through the observable ToString — an overridden valueOf or
                // toString decides the result, not the internal slot.
                let text = self.to_string(value.get(self))?;
                let converted = self.new_string(&text)?;
                return self
                    .json_str_inner(converted, key, holder, replacer, filter, gap, depth, seen);
            }
            if kind == crate::cell::KIND_NUMBER && derived {
                let converted = Val::number(self.to_number(value.get(self))?);
                return self
                    .json_str_inner(converted, key, holder, replacer, filter, gap, depth, seen);
            }
            if kind == crate::cell::KIND_BIGINT {
                return Err(self.type_error("Do not know how to serialize a BigInt"));
            }
            if kind == crate::cell::KIND_BOOL && derived {
                let bit = self.bool_of(value.get(self))?;
                return self.json_str_inner(
                    Val::bool(bit),
                    key,
                    holder,
                    replacer,
                    filter,
                    gap,
                    depth,
                    seen,
                );
            }
        }
        if self.is_callable(value.get(self))?
            || self.is_undefined(value.get(self))
            || self.symbol_id(value.get(self)).is_some()
        {
            return Ok(None);
        }
        // Spec: ECMA-262 §25.5.2 (`SerializeJSONProperty` throws on `BigInt`).
        if self.bigint_id(value.get(self)).is_some() {
            return Err(self.type_error("Do not know how to serialize a BigInt"));
        }
        if self.is_null(value.get(self)) {
            return Ok(Some("null".to_owned()));
        }
        if let Some(number) = self.as_number(value.get(self)) {
            if !number.is_finite() {
                return Ok(Some("null".to_owned()));
            }
            return Ok(Some(self.to_string(value.get(self))?));
        }
        if self.is_primitive_string(value.get(self))? {
            let units = self.string_units(value.get(self))?;
            return Ok(Some(json_escape_units(&units)));
        }
        if let Some(bit) = self.as_bool(value.get(self)) {
            return Ok(Some(if bit {
                "true".to_owned()
            } else {
                "false".to_owned()
            }));
        }
        if !self.is_object(value.get(self))? {
            return Ok(Some("null".to_owned()));
        }
        let Some(cell) = value.get(self).cell else {
            return Ok(Some("null".to_owned()));
        };
        let raw = cell.compressed().raw();
        if seen.contains(&raw) {
            return Err(self.type_error("Converting circular structure to JSON"));
        }
        seen.push(raw);
        // `value` is a raw cell pointer, and the walk below allocates key lists,
        // escaped text and child strings, so a scavenge can run while the
        // container is otherwise unreachable from the interpreter's slots. A pin
        // keeps it alive, but a moving collection also relocates it, so every
        // read goes back through the pin instead of reusing the old address
        // (ECMA-262 §25.5.2 walks a live object graph, not a snapshot).
        // `value` is already pinned by `json_str_inner`.
        let result = if self.is_array(value.get(self))? {
            self.json_array(value, replacer, filter, gap, depth, seen)
        } else {
            self.json_object(value, replacer, filter, gap, depth, seen)
        };
        seen.pop();
        result.map(Some)
    }

    fn json_array(
        &mut self,
        value: crate::exec::NativeRoot<'gc>,
        replacer: Option<Val<'gc>>,
        filter: Option<&[String]>,
        gap: &str,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        let len = value::to_uint32(self.length_of(value.get(self))?);
        if len == 0 {
            return Ok("[]".to_owned());
        }
        let mut parts = Vec::new();
        for index in 0..len {
            let item = self.get_index(value.get(self), index)?;
            let text = self
                .json_str_inner(
                    item,
                    &index.to_string(),
                    value,
                    replacer,
                    filter,
                    gap,
                    depth + 1,
                    seen,
                )?
                .unwrap_or_else(|| "null".to_owned());
            parts.push(text);
        }
        Ok(join_json('[', ']', gap, depth, &parts, false))
    }

    fn json_object(
        &mut self,
        value: crate::exec::NativeRoot<'gc>,
        replacer: Option<Val<'gc>>,
        filter: Option<&[String]>,
        gap: &str,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        // An array replacer restricts serialization to its own key list in
        // list order (ECMA-262 §25.5.2 step 4.b.ii); otherwise every
        // enumerable own string key serializes in the object's own order.
        let keys = match filter {
            Some(list) => list.to_vec(),
            None => self.own_keys(value.get(self), true)?,
        };
        let mut parts = Vec::new();
        for key in keys {
            let item = self.get_str(value.get(self), &key)?;
            let Some(text) =
                self.json_str_inner(item, &key, value, replacer, filter, gap, depth + 1, seen)?
            else {
                continue;
            };
            parts.push(format!(
                "{}:{}{text}",
                json_escape(&key),
                if gap.is_empty() { "" } else { " " }
            ));
        }
        if parts.is_empty() {
            return Ok("{}".to_owned());
        }
        Ok(join_json('{', '}', gap, depth, &parts, true))
    }
}

/// `EscapeRegExpPattern` (ECMA-262 §22.2.6.13.1): the pattern text rendered so
/// that `"/" + source + "/" + flags` parses back to an equivalent literal.
/// Only `/` and the line terminators need escaping, and a `/` that the pattern
/// already escaped keeps its single backslash.
fn escape_regexp_pattern(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut escaped = false;
    for ch in source.chars() {
        match ch {
            '/' if !escaped => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
        escaped = ch == '\\' && !escaped;
    }
    out
}

/// `EscapeRegExpPattern` (ECMA-262 §22.2.6.13.1) over exact UTF-16 pattern
/// units: the same escaping as [`escape_regexp_pattern`], but an unpaired
/// surrogate stays a code unit instead of becoming U+FFFD.
fn escape_regexp_pattern_units(source: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(source.len());
    let mut escaped = false;
    for &unit in source {
        match unit {
            0x2F if !escaped => out.extend([u16::from(b'\\'), u16::from(b'/')]),
            0x0A => out.extend([u16::from(b'\\'), u16::from(b'n')]),
            0x0D => out.extend([u16::from(b'\\'), u16::from(b'r')]),
            0x2028 => out.extend("\\u2028".encode_utf16()),
            0x2029 => out.extend("\\u2029".encode_utf16()),
            _ => out.push(unit),
        }
        escaped = unit == u16::from(b'\\') && !escaped;
    }
    out
}

/// ECMA-262 §12.2 `WhiteSpace` plus `LineTerminator`: the code points
/// `EncodeForRegExpEscape` must render as an escape rather than literally.
fn is_ecma_whitespace(cp: u32) -> bool {
    matches!(
        cp,
        0x09 | 0x0A
            | 0x0B
            | 0x0C
            | 0x0D
            | 0x20
            | 0xA0
            | 0x1680
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    ) || (0x2000..=0x200A).contains(&cp)
}

/// Distinct capture names in first-occurrence (RegExp source) order. This is
/// the property order of the result's `groups` object even when a name is
/// shared by duplicate groups (ECMA-262 §22.2.7.1 step 33-35).
fn named_group_order(names: &[(u16, String)]) -> Vec<&str> {
    let mut order: Vec<&str> = Vec::new();
    for (_, name) in names {
        if !order.contains(&name.as_str()) {
            order.push(name);
        }
    }
    order
}

/// Resolves a capture name to the capture that participates in the match.
///
/// Duplicate names are legal in disjoint alternatives (ECMA-262 §22.2.1.1
/// Note 2), so a name maps to the last participating capture in capture order;
/// `None` when no capture with that name matched.
fn resolved_named_capture(
    names: &[(u16, String)],
    name: &str,
    participated: impl Fn(u16) -> bool,
) -> Option<u16> {
    names
        .iter()
        .rev()
        .find(|(index, candidate)| candidate == name && participated(*index))
        .map(|(index, _)| *index)
}

/// Capture text units for a 1-based group index.
fn capture_text(groups: &[Option<Vec<u16>>], index: u16) -> Option<&Vec<u16>> {
    let slot = usize::from(index).checked_sub(1)?;
    groups.get(slot).and_then(Option::as_ref)
}

/// Capture span for a group index, where slot 0 is the full match.
fn capture_span(spans: &[Option<(usize, usize)>], index: u16) -> Option<(usize, usize)> {
    spans.get(usize::from(index)).copied().flatten()
}

fn to_rematch(item: &ae_regex::Match, compiled: &RegExp) -> ReMatch {
    let groups = item.groups.iter().skip(1).cloned().collect();
    let names = compiled
        .named_groups()
        .iter()
        .map(|capture| (capture.index, capture.name.clone()))
        .collect();
    ReMatch {
        start: item.start,
        end: item.end,
        groups,
        names,
        spans: item.group_spans.clone(),
    }
}

fn join_json(
    open: char,
    close: char,
    gap: &str,
    depth: usize,
    parts: &[String],
    _object: bool,
) -> String {
    if gap.is_empty() {
        let mut out = String::new();
        out.push(open);
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(part);
        }
        out.push(close);
        return out;
    }
    let indent = gap.repeat(depth + 1);
    let end = gap.repeat(depth);
    let mut out = String::new();
    out.push(open);
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('\n');
        out.push_str(&indent);
        out.push_str(part);
    }
    out.push('\n');
    out.push_str(&end);
    out.push(close);
    out
}
