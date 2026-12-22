use super::*;

/// `ToNumeric` result (ECMA-262 §7.1.3).
pub(super) enum Numeric {
    Number(f64),
    BigInt(BigInt),
}

impl<'gc> Interp<'gc> {
    /// Spec: ECMA-262 §22.1.2.1 `Array.from ( items [ , mapfn [ , thisArg ] ] )`.
    /// Iterables are consumed through @@iterator; everything else is read as
    /// an array-like through its length. Each element is optionally mapped
    /// and installed with CreateDataPropertyOrThrow semantics.
    /// `Math.sumPrecise` (exact-sum proposal): iterate the argument with
    /// full iterator protocol, convert each element through `ToNumber`, and
    /// accumulate with exact arithmetic — the result rounds once at the end.
    /// NaN wins over everything; opposite infinities produce NaN; the zero
    /// sign is negative only when no input was anything but `-0`.
    pub(crate) fn math_sum_precise(&mut self, items: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let iter_method = self.get(items, PKey::Sym(SYM_ITERATOR), items)?;
        if self.is_nullish(iter_method) {
            return Err(self.type_error("Math.sumPrecise target is not iterable"));
        }
        if !self.is_callable(iter_method)? {
            return Err(self.type_error("Math.sumPrecise target is not iterable"));
        }
        let iter = self.call_value(iter_method, items, &[], CallMode::Call)?;
        if !self.is_object(iter)? {
            return Err(self.type_error("Math.sumPrecise iterator is not an object"));
        }
        let next = self.get_str(iter, "next")?;
        let mut values: Vec<f64> = Vec::new();
        let mut has_nan = false;
        let mut has_pos_inf = false;
        let mut has_neg_inf = false;
        let mut any_non_neg_zero = false;
        loop {
            let result = self.call_value(next, iter, &[], CallMode::Call)?;
            if !self.is_object(result)? {
                return Err(self.type_error("Math.sumPrecise iterator result is not an object"));
            }
            let done_raw = self.get_str(result, "done")?;
            if self.to_boolean(done_raw)? {
                break;
            }
            let element = self.get_str(result, "value")?;
            // Items must be numbers already — no conversion runs, so a
            // non-number value is a TypeError before any valueOf could fire
            // (Math.sumPrecise proposal, step 6.c).
            if self.as_number(element).is_none() {
                // The error path closes the iterator before propagating —
                // abrupt completion semantics apply even to validation
                // failures (Math.sumPrecise proposal, step 6.c,
                // IteratorClose).
                let failure = self.type_error("Math.sumPrecise encountered a non-number value");
                let _ = self.iter_close(iter);
                return Err(failure);
            }
            let n = self.to_number(element)?;
            if n.is_nan() {
                has_nan = true;
            } else if n == f64::INFINITY {
                has_pos_inf = true;
            } else if n == f64::NEG_INFINITY {
                has_neg_inf = true;
            } else {
                if n != 0.0 || !n.is_sign_negative() {
                    any_non_neg_zero = true;
                }
                values.push(n);
            }
        }
        if has_nan || (has_pos_inf && has_neg_inf) {
            return Ok(Val::number(f64::NAN));
        }
        if has_pos_inf {
            return Ok(Val::number(f64::INFINITY));
        }
        if has_neg_inf {
            return Ok(Val::number(f64::NEG_INFINITY));
        }
        let sum = crate::native::exact_sum_f64(&values);
        // Exact-zero sign: negative only when every input was `-0` (or the
        // iterable was empty) — any positive-zero or nonzero input makes +0.
        let sum = if sum == 0.0 && any_non_neg_zero {
            0.0
        } else {
            sum
        };
        let sum = if sum == 0.0 && !any_non_neg_zero {
            -0.0
        } else {
            sum
        };
        Ok(Val::number(sum))
    }

    /// ECMA-262 §23.1.2.3 `Array.of`: a constructor receiver builds the
    /// result through `Construct(C, [len])`; indices install as data
    /// properties and the length lands as a final set.
    pub(crate) fn array_of(
        &mut self,
        c: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let len = args.len() as u32;
        let out = if self.is_constructor(c)? {
            let len_val = Val::number(f64::from(len));
            self.construct(c, vec![len_val])?
        } else {
            self.new_array()?
        };
        for (index, value) in args.iter().enumerate() {
            self.create_data_property_or_throw(out, &PKey::Index(index as u32), *value)?;
        }
        let len_val = Val::number(f64::from(len));
        self.set(out, PKey::Str("length".into()), len_val, out, true)?;
        Ok(out)
    }

    pub(crate) fn binary(
        &mut self,
        op: u8,
        left: Val<'gc>,
        right: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        match op {
            BIN_ADD => self.add(left, right),
            // Spec: ECMA-262 §13.15.3 (`ApplyStringOrNumericBinaryOperator`):
            // both sides go through `ToNumeric`, and mixing `BigInt` with
            // Number is a `TypeError`.
            BIN_SUB | BIN_MUL | BIN_DIV | BIN_REM | BIN_POW | BIN_SHL | BIN_SHR | BIN_USHR
            | BIN_BIT_AND | BIN_BIT_OR | BIN_BIT_XOR => self.numeric_binary(op, left, right),
            BIN_EQ => Ok(Val::bool(self.loose_eq(left, right)?)),
            BIN_NE => Ok(Val::bool(!self.loose_eq(left, right)?)),
            BIN_SEQ => Ok(Val::bool(self.strict_eq(left, right)?)),
            BIN_SNE => Ok(Val::bool(!self.strict_eq(left, right)?)),
            BIN_LT => Ok(Val::bool(self.compare(left, right)?.unwrap_or(false))),
            // `>` and `<=` compare the swapped pair, but ToPrimitive still
            // runs left to right (ECMA-262 §7.2.13, LeftFirst = false).
            BIN_GT => self.with_native_roots(|vm| {
                let left = vm.to_primitive(left, Hint::Number)?;
                let left = vm.root_native(left);
                let right = vm.to_primitive(right, Hint::Number)?;
                let right = vm.root_native(right);
                Ok(Val::bool(
                    vm.compare(right.get(vm), left.get(vm))?.unwrap_or(false),
                ))
            }),
            BIN_LTE => self.with_native_roots(|vm| {
                let left = vm.to_primitive(left, Hint::Number)?;
                let left = vm.root_native(left);
                let right = vm.to_primitive(right, Hint::Number)?;
                let right = vm.root_native(right);
                Ok(Val::bool(
                    !vm.compare(right.get(vm), left.get(vm))?.unwrap_or(true),
                ))
            }),
            BIN_GTE => Ok(Val::bool(!self.compare(left, right)?.unwrap_or(true))),
            BIN_IN => {
                if !self.is_object(right)? {
                    return Err(self.type_error("Right-hand side of 'in' is not an object"));
                }
                let key = self.val_key(left)?;
                Ok(Val::bool(self.has(right, &key)?))
            }
            BIN_INSTANCEOF => Ok(Val::bool(self.instance_of(left, right)?)),
            BIN_AND => Ok(if self.to_boolean(left)? { right } else { left }),
            BIN_OR => Ok(if self.to_boolean(left)? { left } else { right }),
            BIN_NULLISH => Ok(if self.is_nullish(left) { right } else { left }),
            _ => Err(host("bad binary operator")),
        }
    }

    /// `ToNumeric` (ECMA-262 §7.1.3): `ToPrimitive` with the number hint,
    /// then a `BigInt` stays a `BigInt` and everything else goes to Number.
    #[allow(clippy::wrong_self_convention)]
    fn to_numeric(&mut self, value: Val<'gc>) -> Result<Numeric, Fail<'gc>> {
        let prim = self.to_primitive(value, Hint::Number)?;
        if let Some(bigint) = self.as_bigint(prim) {
            return Ok(Numeric::BigInt(bigint));
        }
        Ok(Numeric::Number(self.to_number(prim)?))
    }

    fn numeric_binary(
        &mut self,
        op: u8,
        left: Val<'gc>,
        right: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let left = self.to_numeric(left)?;
        let right = self.to_numeric(right)?;
        match (left, right) {
            (Numeric::Number(a), Numeric::Number(b)) => {
                let amount = value::to_uint32(b) & 31;
                let result = match op {
                    BIN_SUB => a - b,
                    BIN_MUL => a * b,
                    BIN_DIV => a / b,
                    BIN_REM => a % b,
                    // Spec: ECMA-262 Number::exponentiate — JavaScript
                    // deviates from IEEE `pow` whenever the exponent is
                    // infinite: `abs(base) == 1` is NaN rather than 1, and
                    // the magnitude cases pick the inverse pole.
                    BIN_POW => number_exponentiate(a, b),
                    BIN_SHL => f64::from(value::to_int32(a).wrapping_shl(amount)),
                    BIN_SHR => f64::from(value::to_int32(a).wrapping_shr(amount)),
                    BIN_USHR => f64::from(value::to_uint32(a).wrapping_shr(amount)),
                    BIN_BIT_AND => f64::from(value::to_int32(a) & value::to_int32(b)),
                    BIN_BIT_OR => f64::from(value::to_int32(a) | value::to_int32(b)),
                    BIN_BIT_XOR => f64::from(value::to_int32(a) ^ value::to_int32(b)),
                    _ => return Err(host("bad numeric operator")),
                };
                Ok(Val::number(result))
            }
            (Numeric::BigInt(a), Numeric::BigInt(b)) => self.bigint_binary(op, &a, &b),
            _ => {
                Err(self.type_error("Cannot mix BigInt and other types, use explicit conversions"))
            }
        }
    }

    /// `BigInt` arithmetic dispatch (ECMA-262 §6.1.6.2, §13.15.3).
    fn bigint_binary(&mut self, op: u8, a: &BigInt, b: &BigInt) -> Result<Val<'gc>, Fail<'gc>> {
        let result = match op {
            BIN_ADD => a.add(b),
            BIN_SUB => a.sub(b),
            BIN_MUL => a.mul(b),
            BIN_DIV => a
                .divmod(b)
                .map(|(quotient, _)| quotient)
                .ok_or_else(|| self.range_error("Division by zero"))?,
            BIN_REM => a
                .divmod(b)
                .map(|(_, remainder)| remainder)
                .ok_or_else(|| self.range_error("Division by zero"))?,
            BIN_POW => match a.pow(b) {
                Ok(value) => value,
                Err(BigIntError::NegativeExponent) => {
                    return Err(self.range_error("Exponent must be positive"));
                }
                Err(BigIntError::TooLarge) => {
                    return Err(self.range_error("Maximum BigInt size exceeded"));
                }
            },
            BIN_SHL => match a.shl(b) {
                Ok(value) => value,
                Err(_) => return Err(self.range_error("Maximum BigInt size exceeded")),
            },
            BIN_SHR => match a.shr(b) {
                Ok(value) => value,
                Err(_) => return Err(self.range_error("Maximum BigInt size exceeded")),
            },
            // Spec: ECMA-262 §6.1.6.2.9 `unsignedRightShift` always throws.
            BIN_USHR => {
                return Err(self.type_error("BigInts have no unsigned right shift, use >> instead"));
            }
            BIN_BIT_AND => a.bit_and(b),
            BIN_BIT_OR => a.bit_or(b),
            BIN_BIT_XOR => a.bit_xor(b),
            _ => return Err(host("bad BigInt operator")),
        };
        Ok(self.new_bigint(result))
    }

    pub(crate) fn unary(&mut self, op: u8, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        match op {
            // Spec: ECMA-262 §13.5.4 unary `+` is `ToNumber`, which throws on
            // a `BigInt`; unary `-` and `~` go through `ToNumeric` (§13.5.5–6).
            // Template interpolation converts through string-hint `ToString`
            // (ECMA-262 §13.3.8.1) — not the default-hint concatenation path.
            UN_STR => {
                let text = self.to_string(value)?;
                self.new_string(&text)
            }
            UN_PLUS => Ok(Val::number(self.to_number(value)?)),
            UN_MINUS => match self.to_numeric(value)? {
                Numeric::BigInt(bigint) => Ok(self.new_bigint(bigint.neg())),
                Numeric::Number(number) => Ok(Val::number(-number)),
            },
            UN_NOT => Ok(Val::bool(!self.to_boolean(value)?)),
            UN_BITNOT => match self.to_numeric(value)? {
                Numeric::BigInt(bigint) => Ok(self.new_bigint(bigint.bit_not())),
                Numeric::Number(number) => Ok(Val::number(f64::from(!value::to_int32(number)))),
            },
            // Spec: ECMA-262 §13.4 (`++`/`--` step in the numeric type).
            UN_NUMERIC => match self.to_numeric(value)? {
                Numeric::BigInt(bigint) => Ok(self.new_bigint(bigint)),
                Numeric::Number(number) => Ok(Val::number(number)),
            },
            UN_INC => match self.to_numeric(value)? {
                Numeric::BigInt(bigint) => Ok(self.new_bigint(bigint.add(&BigInt::one()))),
                Numeric::Number(number) => Ok(Val::number(number + 1.0)),
            },
            UN_DEC => match self.to_numeric(value)? {
                Numeric::BigInt(bigint) => Ok(self.new_bigint(bigint.sub(&BigInt::one()))),
                Numeric::Number(number) => Ok(Val::number(number - 1.0)),
            },
            UN_TYPEOF => {
                let text = self.type_name(value)?;
                Ok(self.new_string(&text)?)
            }
            UN_VOID => Ok(Val::undef()),
            _ => Err(host("bad unary operator")),
        }
    }

    pub(super) fn add(&mut self, left: Val<'gc>, right: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if let (Some(left), Some(right)) = (self.as_number(left), self.as_number(right)) {
            return Ok(Val::number(left + right));
        }
        if let Some(joined) = self.concat_text(left, right)? {
            return Ok(joined);
        }
        // Spec: ECMA-262 §13.15.3. A String on either side concatenates
        // (a `BigInt` stringifies); otherwise both sides are `ToNumeric` and
        // a `BigInt`/Number mix is a `TypeError`.
        //
        // `ToPrimitive` runs page script, so the first converted operand is a
        // native root across the second conversion and both are reread
        // through the pin afterwards (SPEC.md §9). Without it a `valueOf`
        // that scavenges the nursery leaves the concatenation holding a
        // moved string cell.
        self.with_native_roots(|vm| {
            let left = vm.root_native(left);
            let right = vm.root_native(right);
            let left = vm.to_primitive(left.get(vm), Hint::Default)?;
            let left = vm.root_native(left);
            let right = vm.to_primitive(right.get(vm), Hint::Default)?;
            let right = vm.root_native(right);
            if vm.is_primitive_string(left.get(vm))? || vm.is_primitive_string(right.get(vm))? {
                // String concatenation is defined over UTF-16 code units; going
                // through the lossy display text would replace lone surrogates.
                let mut units = vm.string_units(left.get(vm))?;
                units.extend(vm.string_units(right.get(vm))?);
                return vm.new_string_units(&units);
            }
            let left_value = left.get(vm);
            let right_value = right.get(vm);
            if let (Some(a), Some(b)) = (vm.as_bigint(left_value), vm.as_bigint(right_value)) {
                return Ok(vm.new_bigint(a.add(&b)));
            }
            if vm.bigint_id(left_value).is_some() || vm.bigint_id(right_value).is_some() {
                return Err(
                    vm.type_error("Cannot mix BigInt and other types, use explicit conversions")
                );
            }
            Ok(Val::number(
                vm.to_number(left_value)? + vm.to_number(right_value)?,
            ))
        })
    }

    fn compare(&mut self, left: Val<'gc>, right: Val<'gc>) -> Result<Option<bool>, Fail<'gc>> {
        if let (Some(left), Some(right)) = (self.as_number(left), self.as_number(right)) {
            return Ok(left.partial_cmp(&right).map(core::cmp::Ordering::is_lt));
        }
        // The bytes of ASCII text sort as its code units do.
        if let (Some(left), Some(right)) = (self.exact_text(left)?, self.exact_text(right)?)
            && left.is_ascii()
            && right.is_ascii()
        {
            return Ok(Some(left < right));
        }
        // Spec: ECMA-262 §7.2.13 (`Abstract Relational Comparison`). `None`
        // is the spec's *undefined* (NaN, or an unparseable String against a
        // `BigInt`).
        // `ToPrimitive` runs page script; the first converted operand is a
        // native root across the second conversion (SPEC.md §9).
        self.with_native_roots(|vm| {
            let left = vm.root_native(left);
            let right = vm.root_native(right);
            let left = vm.to_primitive(left.get(vm), Hint::Number)?;
            let left = vm.root_native(left);
            let right = vm.to_primitive(right.get(vm), Hint::Number)?;
            let right = vm.root_native(right);
            // Abstract Relational Comparison compares Strings by UTF-16 code
            // units, not by Unicode scalar values, so an astral character sorts
            // below every BMP code point at or above U+D800 (ECMA-262 §7.2.13).
            let left_is_string = vm.is_primitive_string(left.get(vm))?;
            let right_is_string = vm.is_primitive_string(right.get(vm))?;
            if left_is_string && right_is_string {
                let l = vm.string_units(left.get(vm))?;
                let r = vm.string_units(right.get(vm))?;
                return Ok(Some(l < r));
            }
            if let Some(bigint) = vm.as_bigint(left.get(vm)) {
                if let Some(text) = vm.primitive_string(right.get(vm))? {
                    return Ok(BigInt::parse_string(&text)
                        .map(|parsed| bigint.cmp(&parsed) == core::cmp::Ordering::Less));
                }
                if let Some(other) = vm.as_bigint(right.get(vm)) {
                    return Ok(Some(bigint.cmp(&other) == core::cmp::Ordering::Less));
                }
                let number = vm.to_number(right.get(vm))?;
                return Ok(bigint
                    .cmp_f64(number)
                    .map(|order| order == core::cmp::Ordering::Less));
            }
            if let Some(bigint) = vm.as_bigint(right.get(vm)) {
                if let Some(text) = vm.primitive_string(left.get(vm))? {
                    return Ok(BigInt::parse_string(&text)
                        .map(|parsed| parsed.cmp(&bigint) == core::cmp::Ordering::Less));
                }
                let number = vm.to_number(left.get(vm))?;
                return Ok(bigint
                    .cmp_f64(number)
                    .map(|order| order == core::cmp::Ordering::Greater));
            }
            let left = vm.to_number(left.get(vm))?;
            let right = vm.to_number(right.get(vm))?;
            if left.is_nan() || right.is_nan() {
                return Ok(None);
            }
            Ok(Some(left < right))
        })
    }
}

/// Spec: ECMA-262 Number::exponentiate. IEEE `pow` answers 1 for
/// `pow(±1, ±∞)`; JavaScript answers NaN, and the infinite-exponent
/// magnitude cases are spelled out rather than inherited.
fn number_exponentiate(base: f64, exponent: f64) -> f64 {
    if exponent.is_infinite() {
        let magnitude = base.abs();
        if magnitude == 1.0 {
            return f64::NAN;
        }
        if exponent.is_sign_positive() {
            if magnitude < 1.0 {
                return 0.0;
            }
        } else if magnitude > 1.0 {
            return 0.0;
        }
    }
    base.powf(exponent)
}
