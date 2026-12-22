use super::*;

impl Compiler {
    /// Name hint for a binding target: simple identifiers infer, patterns do not.
    pub(super) fn binding_hint(binding: &Binding) -> Option<&str> {
        match binding {
            Binding::Ident(name) => Some(name.as_str()),
            _ => None,
        }
    }

    pub(super) fn bind_expr(&mut self, expr: &Expr, src: u32) -> Result<(), CompileError> {
        self.bind_assign_target(expr, src)
    }

    /// Assignment destructuring over arbitrary target expressions
    /// (ECMA-262 §13.15.5, `DestructuringAssignmentTarget`). Unlike binding
    /// patterns, assignment targets may be member expressions (`[x.y] = z`),
    /// which the `Binding` tree cannot represent — so this walks the expression
    /// tree directly, mirroring the structure of `bind` for declarations.
    fn bind_assign_target(&mut self, expr: &Expr, src: u32) -> Result<(), CompileError> {
        self.check_stack()?;
        match peel(expr) {
            Expr::Ident(name) => {
                let name = name.clone();
                self.set_name(&name, src)
            }
            Expr::Member { .. } | Expr::Super => {
                let place = self.place(expr)?;
                self.write_place(&place, src)
            }
            Expr::Array {
                elements: items, ..
            } => {
                // Spec: ECMA-262 §13.15.5.3 (`ArrayAssignmentPattern`) — the
                // rest element must be the final element of the pattern;
                // anything after it is an early error when the array
                // expression reparses as an assignment pattern.
                for (position, item) in items.iter().enumerate() {
                    if matches!(item, Some(Expr::Spread(_))) && position + 1 != items.len() {
                        return Err(err(
                            "rest element must be the final element of a destructuring pattern",
                        ));
                    }
                }
                let iter = self.reg()?;
                let next_fn = self.reg()?;
                self.emit(Op::GetIterator {
                    dst: iter,
                    next: next_fn,
                    src,
                });
                let mut rest = None;
                let mut count = 0usize;
                for item in items {
                    match item {
                        Some(Expr::Spread(inner)) => {
                            rest = Some(&**inner);
                        }
                        _ => count += 1,
                    }
                }
                // IteratorClose semantics mirror `bind` for declarations:
                // the close fires exactly when the pattern completes without
                // observing `done: true`.  Hole paths chain directly into the
                // next hole — or past the rest loop — so an exhausted
                // iterator is never stepped again and never closed
                // (ECMA-262 §13.15.5.3).
                let n = items.len();
                let last_consume = items
                    .iter()
                    .rposition(|item| !matches!(item, Some(Expr::Spread(_))));
                let rest_arr = if rest.is_some() {
                    let arr = self.reg()?;
                    self.emit(Op::Array { dst: arr });
                    Some(arr)
                } else {
                    None
                };
                let mut pending_hole_chain: Option<usize> = None;
                let mut seen = 0usize;
                for (idx, item) in items.iter().enumerate() {
                    let last = Some(idx) == last_consume;
                    match item {
                        None => {
                            let value = self.reg()?;
                            let done = self.emit(Op::IterStep {
                                dst: value,
                                iter,
                                next: next_fn,
                                done_pc: 0,
                            });
                            if last && rest.is_none() {
                                self.emit(Op::IterClose { iter });
                            }
                            let next = self.jump(0);
                            let hole_pc = self.here()?;
                            self.patch(done, hole_pc)?;
                            if let Some(chain) = pending_hole_chain.take() {
                                self.patch(chain, hole_pc)?;
                            }
                            if !last || rest.is_some() {
                                pending_hole_chain = Some(self.jump(0));
                            }
                            let join = self.here()?;
                            self.patch(next, join)?;
                        }
                        Some(Expr::Spread(_)) => {}
                        Some(other) => {
                            seen += 1;
                            let (target, default) = split_assign_default(other);
                            // Member-reference targets evaluate ahead of the
                            // element fetch — a computed key throwing before
                            // the first step still closes the never-started
                            // iterator, since the record is not yet exhausted
                            // (ECMA-262 §13.15.5.3 with §7.4.6).
                            let pre_place =
                                if matches!(peel(target), Expr::Member { .. } | Expr::Super) {
                                    let (pre_try, pre_flag) = self.close_region_start()?;
                                    let place = self.place(target)?;
                                    self.close_region_end(pre_try, pre_flag, iter)?;
                                    Some(place)
                                } else {
                                    None
                                };
                            let value = self.reg()?;
                            let done = self.emit(Op::IterStep {
                                dst: value,
                                iter,
                                next: next_fn,
                                done_pc: 0,
                            });
                            // Live path: the iterator produced a value.
                            let (try_at, close_flag) = self.close_region_start()?;
                            let live_value =
                                self.apply_default(default, value, expr_hint(target))?;
                            if let Some(place) = pre_place.clone() {
                                self.write_place(&place, live_value)?;
                            } else {
                                self.bind_assign_target(target, live_value)?;
                            }
                            self.close_region_end(try_at, close_flag, iter)?;
                            if last && rest.is_none() {
                                self.emit(Op::IterClose { iter });
                            }
                            let next = self.jump(0);
                            // Hole path: exhausted iterator — the value is
                            // undefined, then the default applies when present
                            // (ECMA-262 §14.3.3.1).  No close region: errors
                            // after exhaustion propagate without closing.
                            let hole_pc = self.here()?;
                            self.patch(done, hole_pc)?;
                            if let Some(chain) = pending_hole_chain.take() {
                                self.patch(chain, hole_pc)?;
                            }
                            let undef = self.reg()?;
                            self.emit(Op::LoadUndef { dst: undef });
                            let hole_value =
                                self.apply_default(default, undef, expr_hint(target))?;
                            if let Some(place) = pre_place {
                                self.write_place(&place, hole_value)?;
                            } else {
                                self.bind_assign_target(target, hole_value)?;
                            }
                            if !last || rest.is_some() {
                                pending_hole_chain = Some(self.jump(0));
                            }
                            let join = self.here()?;
                            self.patch(next, join)?;
                        }
                    }
                }
                let _ = count;
                let _ = seen;
                if n == 0 && rest.is_none() {
                    self.emit(Op::IterClose { iter });
                }
                if let Some(rest) = rest {
                    let arr = rest_arr.ok_or_else(|| err("missing rest array"))?;
                    // The rest target's reference evaluates ahead of the rest
                    // loop exactly as element references do: a throwing key
                    // closes the iterator while it is still non-exhausted.
                    let pre_place = if matches!(peel(rest), Expr::Member { .. } | Expr::Super) {
                        let (pre_try, pre_flag) = self.close_region_start()?;
                        let place = self.place(rest)?;
                        self.close_region_end(pre_try, pre_flag, iter)?;
                        Some(place)
                    } else {
                        None
                    };
                    let loop_pc = self.here()?;
                    let value = self.reg()?;
                    let done = self.emit(Op::IterStep {
                        dst: value,
                        iter,
                        next: next_fn,
                        done_pc: 0,
                    });
                    self.emit(Op::ArrayElem { arr, src: value });
                    let _ = self.jump(loop_pc);
                    let end_pc = self.here()?;
                    self.patch(done, end_pc)?;
                    if let Some(chain) = pending_hole_chain.take() {
                        self.patch(chain, end_pc)?;
                    }
                    // The rest loop always ends exhausted — no close.
                    if let Some(place) = pre_place {
                        self.write_place(&place, arr)?;
                    } else {
                        self.bind_assign_target(rest, arr)?;
                    }
                }
                Ok(())
            }

            Expr::Object { props, .. } => {
                // Spec: ECMA-262 §13.15.5.1 (`ObjectAssignmentPattern`) — the
                // rest property must be the final property of the pattern.
                for (position, prop) in props.iter().enumerate() {
                    if matches!(prop, ObjProp::Spread(_)) && position + 1 != props.len() {
                        return Err(err(
                            "rest property must be the final property of a destructuring pattern",
                        ));
                    }
                }
                self.emit(Op::RequireCoercible { src });
                let mut excluded = Vec::new();
                let mut rest = None;
                for prop in props {
                    match prop {
                        ObjProp::Spread(inner) => rest = Some(inner),
                        ObjProp::Value { key, value, .. } => {
                            let (target, default) = split_assign_default(value);
                            let key = self.compile_key(key)?;
                            // The exclusion list carries the evaluated key
                            // itself, so computed properties exclude their
                            // runtime value exactly (ECMA-262 §13.15.5.1 —
                            // the rest object copies every own enumerable key
                            // not already destructured).
                            excluded.push(key);
                            // ECMA-262 §13.15.5.5 KeyedDestructuringAssignment-
                            // Evaluation: a member target's reference — object
                            // and key expressions — evaluates before the source
                            // property reads, while the key conversion still
                            // defers into the write itself.
                            let target_memo = match peel(target) {
                                Expr::Member {
                                    object,
                                    property,
                                    optional,
                                    ..
                                } if !*optional && !matches!(peel(object), Expr::Super) => {
                                    let obj = self.compile_expr(object)?;
                                    let mkey = self.compile_expr(property)?;
                                    Some((obj, mkey))
                                }
                                _ => None,
                            };
                            let rval = self.reg()?;
                            self.emit(Op::GetProp {
                                dst: rval,
                                obj: src,
                                key,
                            });
                            let rval = self.apply_default(default, rval, expr_hint(target))?;
                            if let Some((obj, mkey)) = target_memo {
                                self.emit(Op::SetProp {
                                    obj,
                                    key: mkey,
                                    src: rval,
                                });
                            } else {
                                self.bind_assign_target(target, rval)?;
                            }
                        }
                        ObjProp::Method { .. } => {
                            return Err(err("method is not an assignment pattern"));
                        }
                    }
                }
                if let Some(rest) = rest {
                    let keys = self.reg()?;
                    self.emit(Op::Array { dst: keys });
                    for key in &excluded {
                        self.emit(Op::ArrayElem {
                            arr: keys,
                            src: *key,
                        });
                    }
                    let dst = self.reg()?;
                    self.emit(Op::RestObj { dst, src, keys });
                    self.bind_assign_target(rest, dst)?;
                }
                Ok(())
            }
            _ => Err(err("invalid destructuring assignment target")),
        }
    }

    pub(super) fn bind(
        &mut self,
        binding: &Binding,
        src: u32,
        dest: Dest,
    ) -> Result<(), CompileError> {
        self.check_stack()?;
        match binding {
            Binding::Ident(name) => match dest {
                Dest::Var => {
                    self.declare(name, DECL_VAR)?;
                    self.init_name(name, src)
                }
                Dest::Let | Dest::Const => self.init_name(name, src),
            },
            Binding::Array { elements, rest } => {
                let iter = self.reg()?;
                let next_fn = self.reg()?;
                self.emit(Op::GetIterator {
                    dst: iter,
                    next: next_fn,
                    src,
                });
                // IteratorClose fires exactly when the pattern completes
                // without observing `done: true` (ECMA-262 §14.3.3.1: close
                // unless the record is exhausted).  The control flow encodes the spec's
                // [[done]] bit precisely: once a step observes exhaustion,
                // control chains directly into the hole path of every later
                // element — no further `next` calls happen, and no close is
                // emitted on those paths.  The only non-exhausted completion
                // is the final element's live path, which closes after its
                // binding work.  Hole-path binding work is not close-guarded:
                // errors there propagate while [[done]] is already true.
                let n = elements.len();
                // The rest array is created up front: creating it runs no
                // user code, and hoisting it lets an exhausted hole path skip
                // the rest loop entirely — stepping an exhausted iterator
                // again would be observable through extra `next` calls.
                let rest_arr = if rest.is_some() {
                    let arr = self.reg()?;
                    self.emit(Op::Array { dst: arr });
                    Some(arr)
                } else {
                    None
                };
                let mut pending_hole_chain: Option<usize> = None;
                for (idx, element) in elements.iter().enumerate() {
                    let last = idx + 1 == n;
                    let value = self.reg()?;
                    let done = self.emit(Op::IterStep {
                        dst: value,
                        iter,
                        next: next_fn,
                        done_pc: 0,
                    });
                    if let Some(element) = element {
                        let (try_at, close_flag) = self.close_region_start()?;
                        let value = self.apply_default(
                            element.default.as_ref(),
                            value,
                            Self::binding_hint(&element.binding),
                        )?;
                        self.bind(&element.binding, value, dest)?;
                        self.close_region_end(try_at, close_flag, iter)?;
                    }
                    if last && rest.is_none() {
                        self.emit(Op::IterClose { iter });
                    }
                    let next = self.jump(0);
                    let hole_pc = self.here()?;
                    self.patch(done, hole_pc)?;
                    if let Some(chain) = pending_hole_chain.take() {
                        self.patch(chain, hole_pc)?;
                    }
                    if let Some(element) = element {
                        // An exhausted iterator still initializes the element
                        // binding — to the default when present, otherwise to
                        // undefined (ECMA-262 §14.3.3.1: if [[done]] is true
                        // the value is undefined, then BindingInitialization
                        // runs unconditionally).  No close region here: the
                        // iterator is already exhausted, so errors propagate
                        // without closing.
                        let undef = self.reg()?;
                        self.emit(Op::LoadUndef { dst: undef });
                        let value = self.apply_default(
                            element.default.as_ref(),
                            undef,
                            Self::binding_hint(&element.binding),
                        )?;
                        self.bind(&element.binding, value, dest)?;
                    }
                    if !last || rest.is_some() {
                        pending_hole_chain = Some(self.jump(0));
                    }
                    let join = self.here()?;
                    self.patch(next, join)?;
                }
                if n == 0 && rest.is_none() {
                    // The empty pattern performs no steps, so the iterator is
                    // never exhausted and the close is unconditional
                    // (ECMA-262 §14.3.3.1).
                    self.emit(Op::IterClose { iter });
                }
                if let Some(rest) = rest {
                    let arr = rest_arr.ok_or_else(|| err("missing rest array"))?;
                    let loop_pc = self.here()?;
                    let value = self.reg()?;
                    let done = self.emit(Op::IterStep {
                        dst: value,
                        iter,
                        next: next_fn,
                        done_pc: 0,
                    });
                    self.emit(Op::ArrayElem { arr, src: value });
                    let _ = self.jump(loop_pc);
                    let end_pc = self.here()?;
                    self.patch(done, end_pc)?;
                    if let Some(chain) = pending_hole_chain.take() {
                        // An already-exhausted iterator skips the rest loop;
                        // the pre-created array is empty, exactly as if the
                        // loop had run zero iterations.
                        self.patch(chain, end_pc)?;
                    }
                    // The rest loop always ends exhausted, so binding errors
                    // after it propagate without a close.
                    self.bind(rest, arr, dest)?;
                }
                Ok(())
            }
            Binding::Object { props, rest } => {
                // Object binding patterns coerce their source before any
                // property read — including the empty pattern, whose coercion
                // is its only observable effect (ECMA-262 §14.3.3).
                self.emit(Op::RequireCoercible { src });
                let mut excluded = Vec::new();
                for prop in props {
                    let key = self.compile_key(&prop.key)?;
                    // Exclusion tracks the evaluated key itself; computed keys
                    // exclude their runtime value exactly.
                    excluded.push(key);
                    // `SingleNameBinding` resolves the target reference before
                    // the property read, so a `with` scope observes the
                    // binding lookup ahead of the getter; the memoized base
                    // keeps that single resolution for the initialization
                    // (ECMA-262 §14.3.3.7 `KeyedBindingInitialization`).
                    // Restricted to `var`: a lexical binding is not yet
                    // initialized here, and its resolution cannot be
                    // intercepted by a `with` object anyway.
                    let memo = match (&prop.binding, dest) {
                        (Binding::Ident(name), Dest::Var) => {
                            let base = self.reg()?;
                            let name_id = self.name_id(name)?;
                            self.emit(Op::ResolveNameRef {
                                dst: base,
                                name: name_id,
                            });
                            Some((name_id, base))
                        }
                        _ => None,
                    };
                    let value = self.reg()?;
                    self.emit(Op::GetProp {
                        dst: value,
                        obj: src,
                        key,
                    });
                    let value = self.apply_default(
                        prop.default.as_ref(),
                        value,
                        Self::binding_hint(&prop.binding),
                    )?;
                    if let Some((name_id, base)) = memo {
                        self.emit(Op::SetNameRef {
                            name: name_id,
                            ref_obj: base,
                            src: value,
                        });
                    } else {
                        self.bind(&prop.binding, value, dest)?;
                    }
                }
                if let Some(rest) = rest {
                    let keys = self.reg()?;
                    self.emit(Op::Array { dst: keys });
                    for key in &excluded {
                        self.emit(Op::ArrayElem {
                            arr: keys,
                            src: *key,
                        });
                    }
                    let dst = self.reg()?;
                    self.emit(Op::RestObj { dst, src, keys });
                    self.bind(rest, dst, dest)?;
                }
                Ok(())
            }
        }
    }
}

pub(super) fn dest_kind(kind: VarKind) -> Dest {
    match kind {
        VarKind::Var => Dest::Var,
        VarKind::Let => Dest::Let,
        // using bindings are immutable exactly as const bindings are
        // (ECMA-262 §14.3.3 — the disposal protocol never reassigns them).
        VarKind::Const | VarKind::Using | VarKind::AwaitUsing => Dest::Const,
    }
}

pub(super) fn is_arguments(binding: &Binding) -> bool {
    matches!(binding, Binding::Ident(name) if name == "arguments")
}

/// Splits an assignment-pattern element of the form `target = default` into
/// its parts. Any other expression is a bare target with no default.
fn split_assign_default(expr: &Expr) -> (&Expr, Option<&Expr>) {
    if let Expr::Assign { left, op, right } = peel(expr) {
        if *op == ae_js_syntax::AssignOp::Assign {
            return (left, Some(right));
        }
    }
    (expr, None)
}

pub(super) fn bound_names(binding: &Binding, out: &mut Vec<String>) {
    match binding {
        Binding::Ident(name) => out.push(name.clone()),
        Binding::Array { elements, rest } => {
            for element in elements.iter().flatten() {
                bound_names(&element.binding, out);
            }
            if let Some(rest) = rest {
                bound_names(rest, out);
            }
        }
        Binding::Object { props, rest } => {
            for prop in props {
                bound_names(&prop.binding, out);
            }
            if let Some(rest) = rest {
                bound_names(rest, out);
            }
        }
    }
}
