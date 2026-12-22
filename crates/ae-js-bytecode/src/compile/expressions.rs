use super::*;

impl Compiler {
    /// Compile an expression in a name-inferring position: anonymous function,
    /// arrow, and class definitions acquire `hint` as their `name` property
    /// (ECMA-262 §9.2.11, applied through §13.3/§14.3/§15.x inference rules).
    pub(super) fn compile_expr_infer(
        &mut self,
        expr: &Expr,
        hint: &str,
    ) -> Result<u32, CompileError> {
        match expr {
            Expr::Function(func) => self.compile_func_expr(func, Role::Function, Some(hint)),
            Expr::Arrow(func) => self.compile_func(func, Role::Arrow, Some(hint)),
            Expr::Class(class) => self.compile_class(class, Some(hint)),
            // ECMA-262 §8.5.2 IsAnonymousFunctionDefinition: parentheses are
            // transparent — `(function(){})` still infers, `(0, function(){})`
            // does not because the comma expression is not a function.
            Expr::Paren(inner) => self.compile_expr_infer(inner, hint),
            _ => self.compile_expr(expr),
        }
    }

    pub(super) fn apply_default(
        &mut self,
        default: Option<&Expr>,
        src: u32,
        hint: Option<&str>,
    ) -> Result<u32, CompileError> {
        let Some(default) = default else {
            return Ok(src);
        };
        let jump = self.jump_if(src, WHEN_DEF);
        let value = match hint {
            Some(hint) => self.compile_expr_infer(default, hint)?,
            None => self.compile_expr(default)?,
        };
        self.emit(Op::Move {
            dst: src,
            src: value,
        });
        let pc = self.here()?;
        self.patch(jump, pc)?;
        Ok(src)
    }

    pub(super) fn compile_expr(&mut self, expr: &Expr) -> Result<u32, CompileError> {
        self.check_stack()?;
        match expr {
            Expr::Await(inner) => {
                if !self.functions[self.current].is_async {
                    return Err(err("'await' is only valid inside an async function"));
                }
                let src = self.compile_expr(inner)?;
                let dst = self.reg()?;
                self.emit(Op::Await { dst, src });
                Ok(dst)
            }
            Expr::ImportCall {
                specifier,
                options,
                source_phase,
                defer_phase,
            } => {
                let src = self.compile_expr(specifier)?;
                let options = if let Some(options) = options {
                    self.compile_expr(options)?
                } else {
                    u32::MAX
                };
                let phase = if *defer_phase {
                    2
                } else {
                    u32::from(*source_phase)
                };
                let dst = self.reg()?;
                self.emit(Op::DynamicImport {
                    dst,
                    src,
                    options,
                    source: phase,
                });
                Ok(dst)
            }
            Expr::Yield { delegate, value } => {
                if !self.functions[self.current].is_generator {
                    return Err(err("'yield' is only valid inside a generator function"));
                }
                let src = match value {
                    Some(inner) => self.compile_expr(inner)?,
                    None => {
                        let reg = self.reg()?;
                        self.emit(Op::LoadUndef { dst: reg });
                        reg
                    }
                };
                let dst = self.reg()?;
                self.emit(Op::Yield {
                    dst,
                    src,
                    delegate: u32::from(*delegate),
                });
                Ok(dst)
            }
            Expr::Paren(inner) => self.compile_expr(inner),
            Expr::Ident(name) => {
                let dst = self.reg()?;
                let name = self.name_id(name)?;
                self.emit(Op::GetName { dst, name });
                Ok(dst)
            }
            Expr::This => {
                let dst = self.reg()?;
                self.emit(Op::LoadThis { dst });
                Ok(dst)
            }
            Expr::Super => Err(err("'super' is only valid in a call or member expression")),
            Expr::NewTarget => {
                // Script early error: `new.target` is only legal where a
                // function body (or an arrow inheriting one) supplies the
                // binding (ECMA-262 §13.3).
                if !self.new_target {
                    return Err(err("new.target is not allowed outside a function body"));
                }
                let dst = self.reg()?;
                self.emit(Op::LoadNewTarget { dst });
                Ok(dst)
            }
            Expr::ImportMeta => {
                let dst = self.reg()?;
                self.emit(Op::LoadImportMeta { dst });
                Ok(dst)
            }
            Expr::Null => {
                let dst = self.reg()?;
                self.emit(Op::LoadNull { dst });
                Ok(dst)
            }
            Expr::Bool(value) => {
                let dst = self.reg()?;
                self.emit(Op::LoadBool { dst, value: *value });
                Ok(dst)
            }
            Expr::Number { value, legacy } => {
                if *legacy != NumericLegacy::None && self.functions[self.current].strict {
                    return Err(err("legacy octal is not allowed in strict mode"));
                }
                let idx = self.intern_number(*value)?;
                let dst = self.reg()?;
                self.emit(Op::LoadConst { dst, idx });
                Ok(dst)
            }
            Expr::BigInt(text) => {
                let idx = self.intern_bigint(text)?;
                let dst = self.reg()?;
                self.emit(Op::LoadConst { dst, idx });
                Ok(dst)
            }
            Expr::String {
                value,
                legacy_octal_escape,
                units,
                ..
            } => {
                if *legacy_octal_escape && self.functions[self.current].strict {
                    return Err(err("legacy octal escape is not allowed in strict mode"));
                }
                if let Some(units) = units {
                    self.load_units(units)
                } else {
                    self.load_string(value)
                }
            }
            Expr::PrivateName(name) => self.load_private(name),
            Expr::Regex {
                pattern,
                flags,
                units,
            } => {
                // ECMA-262 §22.2.1: the regular expression grammar is validated
                // when the enclosing script or module is parsed — the literal
                // is a SyntaxError at compile time, not a lazy failure at its
                // first execution.
                let (text, exact) = match units {
                    Some(units) => (regexp_pattern_text(units), Some(units)),
                    None => (pattern.clone(), None),
                };
                if let Err(regex_err) = ae_regex::RegExp::compile(&text, flags) {
                    if regex_err.is_stack_exhausted() {
                        return Err(err(regex_err.message));
                    }
                    return Err(err(format!("invalid regular expression: {regex_err}")));
                }
                let units = match exact {
                    Some(units) => Some(self.intern_units(units)?),
                    None => None,
                };
                let pattern = self.intern_string(&text)?;
                let flags = self.intern_string(flags)?;
                let dst = self.reg()?;
                self.emit(Op::RegExp {
                    dst,
                    pattern,
                    flags,
                    units,
                });
                Ok(dst)
            }
            Expr::Array { elements, .. } => self.compile_array(elements),
            Expr::Object { props, .. } => self.compile_object(props),
            Expr::Function(func) => self.compile_func_expr(func, Role::Function, None),
            Expr::Arrow(func) => self.compile_func(func, Role::Arrow, None),
            Expr::Class(class) => self.compile_class(class, None),
            Expr::Unary { op, argument } => self.compile_unary(*op, argument),
            Expr::Update {
                op,
                prefix,
                argument,
            } => self.compile_update(*op, *prefix, argument),
            Expr::Binary { op, left, right } => self.compile_binary(*op, left, right),
            Expr::Assign { op, left, right } => self.compile_assign(*op, left, right),
            Expr::Conditional {
                test,
                consequent,
                alternate,
            } => {
                let test = self.compile_expr(test)?;
                let dst = self.reg()?;
                let else_jump = self.jump_if(test, WHEN_FALSY);
                let yes = self.compile_expr(consequent)?;
                self.emit(Op::Move { dst, src: yes });
                let end_jump = self.jump(0);
                let else_pc = self.here()?;
                self.patch(else_jump, else_pc)?;
                let no = self.compile_expr(alternate)?;
                self.emit(Op::Move { dst, src: no });
                let end_pc = self.here()?;
                self.patch(end_jump, end_pc)?;
                Ok(dst)
            }
            Expr::Sequence(items) => {
                let mut last = self.reg()?;
                self.emit(Op::LoadUndef { dst: last });
                for item in items {
                    last = self.compile_expr(item)?;
                }
                Ok(last)
            }
            Expr::Template(parts) => self.compile_template(parts),
            Expr::Spread(_) => Err(err("spread is only valid in a call, array, or object")),
            Expr::Call { .. }
            | Expr::Member { .. }
            | Expr::New { .. }
            | Expr::TaggedTemplate { .. } => self.compile_chain(expr),
        }
    }

    fn compile_chain(&mut self, expr: &Expr) -> Result<u32, CompileError> {
        self.pending_receiver = None;
        if let Expr::New { callee, arguments } = expr {
            if matches!(peel(callee), Expr::Super) {
                return Err(err("'new super' is not valid"));
            }
            let callee = self.compile_expr(callee)?;
            self.emit_args(arguments)?;
            let dst = self.reg()?;
            self.emit(Op::Call {
                dst,
                callee,
                this_reg: 0,
                mode: CALL_NEW,
            });
            return Ok(dst);
        }
        let (base, links) = explode(expr);
        if matches!(base, Expr::Super) {
            return self.compile_super(&links);
        }
        // Spec: ECMA-262 §13.3.6.1 (`FunctionCall` evaluation) and §19.2.1.
        // A call whose callee reference is the identifier `eval` is the direct-eval
        // syntactic form. Parentheses preserve the reference; a property access,
        // sequence expression, or any other callee does not. The opcode records only
        // directness candidacy: the VM must still prove the callee is `%eval%`.
        let mut eval_reference = matches!(peel(base), Expr::Ident(name) if name == "eval");
        let mut ident_name = if let Expr::Ident(name) = peel(base) {
            Some(self.name_id(name)?)
        } else {
            None
        };
        // Spec: ECMA-262 §13.3.6.1 (`EvaluateCall`) and §13.3.11 (Tagged
        // Templates): the callee identifier reference and `GetValue(ref)` must
        // be evaluated before arguments or template substitutions, so calls
        // like `e(e = 0)` invoke the pre-assignment callee and side-effectful
        // arguments cannot mutate the callee binding or run before an
        // undeclared-callee `ReferenceError`. `Op::CallName` defers lookup
        // until after `emit_args` (required for `WithBaseObject` and used by
        // JIT leaf inlining), so only defer when an enclosing `with` (or direct
        // `eval`) may exist or every argument/substitution is side-effect-free.
        let may_have_with = self.with_depth > 0 || self.in_eval;
        let has_effectful_pre_call_exprs = match links.first() {
            Some(Link::Call { args, .. }) => !args
                .iter()
                .all(|arg| matches!(arg, ae_js_syntax::Arg::Expr(e) if expr_is_call_arg_pure(e))),
            Some(Link::Template { parts }) => parts.iter().any(|p| match p {
                ae_js_syntax::TemplatePart::Expr(expr) => !expr_is_call_arg_pure(expr),
                ae_js_syntax::TemplatePart::Text { .. } => false,
            }),
            _ => false,
        };
        let defer_name = ident_name.is_some()
            && !eval_reference
            && (may_have_with || !has_effectful_pre_call_exprs)
            && matches!(
                links.first(),
                Some(
                    Link::Call {
                        optional: false,
                        ..
                    } | Link::Template { .. }
                )
            );
        if !defer_name {
            ident_name = None;
        }
        let result = self.reg()?;
        let mut current = if defer_name {
            self.emit(Op::LoadUndef { dst: result });
            result
        } else {
            let current = self.compile_expr(base)?;
            self.emit(Op::Move {
                dst: result,
                src: current,
            });
            current
        };
        let mut end_jumps = Vec::new();
        for link in links {
            match link {
                Link::Call { args, optional } => {
                    if !optional
                        && !eval_reference
                        && self.pending_receiver.is_none()
                        && let Some(name) = ident_name.take()
                    {
                        self.emit_args(args)?;
                        let dst = self.reg()?;
                        self.emit(Op::CallName { dst, name });
                        current = dst;
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                        continue;
                    }
                    ident_name = None;
                    if optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadUndef { dst: result });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    let (mode, this_reg) = if let Some(receiver) = self.pending_receiver.take() {
                        (CALL_METHOD, receiver)
                    } else if eval_reference {
                        eval_reference = false;
                        // `eval?.(...)` is never the direct-eval form — the
                        // optional chain breaks the syntactic reference, so
                        // the call evaluates in the global scope exactly like
                        // an indirect invocation (ECMA-262 §13.3.6.1 with
                        // §19.2.1.1 — only `eval(...)` carries candidacy).
                        if optional {
                            (CALL, result)
                        } else {
                            (CALL_EVAL, result)
                        }
                    } else {
                        (CALL, result)
                    };
                    self.emit_args(args)?;
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    current = dst;
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
                Link::Template { parts } => {
                    // Spec: ECMA-262 §13.3.11. The tag call evaluates with the
                    // reference's receiver exactly like a plain call; the first
                    // argument is the frozen template object, followed by the
                    // substitutions in source order.
                    eval_reference = false;
                    if self.pending_receiver.is_none()
                        && let Some(name) = ident_name.take()
                    {
                        let tmpl = self.compile_template_object(parts)?;
                        self.emit(Op::ArgMark);
                        self.emit(Op::Arg { src: tmpl });
                        for part in parts {
                            if let ae_js_syntax::TemplatePart::Expr(expr) = part {
                                let src = self.compile_expr(expr)?;
                                self.emit(Op::Arg { src });
                            }
                        }
                        let dst = self.reg()?;
                        self.emit(Op::CallName { dst, name });
                        current = dst;
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                        continue;
                    }
                    ident_name = None;
                    let (mode, this_reg) = if let Some(receiver) = self.pending_receiver.take() {
                        (CALL_METHOD, receiver)
                    } else {
                        (CALL, result)
                    };
                    let tmpl = self.compile_template_object(parts)?;
                    self.emit(Op::ArgMark);
                    self.emit(Op::Arg { src: tmpl });
                    for part in parts {
                        if let ae_js_syntax::TemplatePart::Expr(expr) = part {
                            let src = self.compile_expr(expr)?;
                            self.emit(Op::Arg { src });
                        }
                    }
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    current = dst;
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
                Link::Prop { key, optional } => {
                    eval_reference = false;
                    if optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadUndef { dst: result });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    let key = self.compile_expr(key)?;
                    let dst = self.reg()?;
                    self.emit(Op::GetProp {
                        dst,
                        obj: result,
                        key,
                    });
                    self.note_receiver(result)?;
                    current = dst;
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
            }
        }
        let end_pc = self.here()?;
        for jump in end_jumps {
            self.patch(jump, end_pc)?;
        }
        let _ = current;
        self.pending_receiver = None;
        Ok(result)
    }

    fn compile_super(&mut self, links: &[Link<'_>]) -> Result<u32, CompileError> {
        // A super call is any chain whose first link is a non-optional call —
        // `super()["x"]` is still a super call whose result is then accessed,
        // so the derived-constructor requirement applies to the whole chain
        // (ECMA-262 §12.3.5.1).
        let super_call = matches!(
            links.first(),
            Some(Link::Call {
                optional: false,
                ..
            })
        );
        if (super_call && !self.allows_super_call) || (!super_call && !self.allows_super) {
            return Err(err(if super_call {
                "'super()' is only valid inside a derived constructor"
            } else {
                "'super' is only valid inside a method or constructor"
            }));
        }
        let result = self.reg()?;
        let mut rest = links;
        // After a super call the chain continues with ordinary property
        // accesses and calls on the call result — the `saw_prop` state of the
        // loop below is exactly that mode.
        let mut saw_prop = false;
        if super_call {
            if let Some(Link::Call { args, .. }) = links.first() {
                self.emit_args(args)?;
                self.emit(Op::SuperCall { dst: result });
                rest = &links[1..];
                saw_prop = true;
            }
        } else {
            self.emit(Op::LoadUndef { dst: result });
        }
        let mut end_jumps = Vec::new();
        for link in rest {
            match link {
                Link::Prop { key, optional, .. } => {
                    if *optional && !saw_prop {
                        return Err(err("optional 'super' is not valid"));
                    }
                    if *optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadUndef { dst: result });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    // The superbase this-binding check orders before the
                    // key expression — an uninitialized `this` is a
                    // ReferenceError even when the key itself would throw
                    // (ECMA-262 §13.3.7.1 steps 1-3).
                    if !saw_prop {
                        let probe = self.reg()?;
                        self.emit(Op::LoadThis { dst: probe });
                    }
                    let key = self.compile_expr(key)?;
                    let dst = self.reg()?;
                    if saw_prop {
                        self.emit(Op::GetProp {
                            dst,
                            obj: result,
                            key,
                        });
                        self.note_receiver(result)?;
                    } else {
                        self.emit(Op::GetSuper { dst, key });
                        let this_reg = self.reg()?;
                        self.emit(Op::LoadThis { dst: this_reg });
                        self.note_receiver(this_reg)?;
                        saw_prop = true;
                    }
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
                Link::Call { args, optional } => {
                    if *optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadUndef { dst: result });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    let (mode, this_reg) = if let Some(receiver) = self.pending_receiver.take() {
                        (CALL_METHOD, receiver)
                    } else {
                        (CALL, result)
                    };
                    self.emit_args(args)?;
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
                Link::Template { parts } => {
                    let (mode, this_reg) = if let Some(receiver) = self.pending_receiver.take() {
                        (CALL_METHOD, receiver)
                    } else {
                        (CALL, result)
                    };
                    let tmpl = self.compile_template_object(parts)?;
                    self.emit(Op::ArgMark);
                    self.emit(Op::Arg { src: tmpl });
                    for part in *parts {
                        if let ae_js_syntax::TemplatePart::Expr(expr) = part {
                            let src = self.compile_expr(expr)?;
                            self.emit(Op::Arg { src });
                        }
                    }
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
            }
        }
        if !saw_prop {
            return Err(err("'super' must be a call or a member expression"));
        }
        let end_pc = self.here()?;
        for jump in end_jumps {
            self.patch(jump, end_pc)?;
        }
        self.pending_receiver = None;
        Ok(result)
    }

    fn note_receiver(&mut self, receiver: u32) -> Result<(), CompileError> {
        // The chain reuses `result`, so keep the receiver in its own register.
        let saved = self.reg()?;
        self.emit(Op::Move {
            dst: saved,
            src: receiver,
        });
        self.pending_receiver = Some(saved);
        Ok(())
    }

    fn emit_args(&mut self, args: &[ae_js_syntax::Arg]) -> Result<(), CompileError> {
        self.emit(Op::ArgMark);
        for arg in args {
            match arg {
                ae_js_syntax::Arg::Expr(expr) => {
                    let src = self.compile_expr(expr)?;
                    self.emit(Op::Arg { src });
                }
                ae_js_syntax::Arg::Spread(expr) => {
                    let src = self.compile_expr(expr)?;
                    self.emit(Op::SpreadArg { src });
                }
            }
        }
        Ok(())
    }
}

// The chain helper above referenced fields that need to live on Compiler.
// They are added in the impl continuation below via the struct update.

fn explode(expr: &Expr) -> (&Expr, Vec<Link<'_>>) {
    fn walk<'a>(expr: &'a Expr, links: &mut Vec<Link<'a>>) -> &'a Expr {
        match expr {
            Expr::Call {
                callee,
                arguments,
                optional,
            } => {
                let base = walk(callee, links);
                links.push(Link::Call {
                    args: arguments,
                    optional: *optional,
                });
                base
            }
            Expr::Member {
                object,
                property,
                computed: _,
                optional,
            } => {
                let base = walk(object, links);
                links.push(Link::Prop {
                    key: property,
                    optional: *optional,
                });
                base
            }
            Expr::TaggedTemplate { tag, parts } => {
                let base = walk(tag, links);
                links.push(Link::Template { parts });
                base
            }
            Expr::Paren(inner) => walk(inner, links),
            other => other,
        }
    }
    let mut links = Vec::new();
    let base = walk(expr, &mut links);
    (base, links)
}

/// Returns `true` when `expr` contains an optional chaining link that is NOT
/// terminated by grouping parentheses (`(a?.b)` ends its optional chain,
/// whereas `a?.b.c` keeps short-circuiting per ECMA-262 §13.3.9.1).
fn has_unparenthesized_optional(expr: &Expr) -> bool {
    match expr {
        Expr::Member {
            object, optional, ..
        } => *optional || has_unparenthesized_optional(object),
        Expr::Call {
            callee, optional, ..
        } => *optional || has_unparenthesized_optional(callee),
        Expr::TaggedTemplate { tag, .. } => has_unparenthesized_optional(tag),
        _ => false,
    }
}

/// Like [`explode`], but stops at `Expr::Paren` so parenthesized subchains
/// such as `delete (a?.b).c` do not short-circuit across the closing `)`.
fn explode_unparenthesized(expr: &Expr) -> (&Expr, Vec<Link<'_>>) {
    fn walk<'a>(expr: &'a Expr, links: &mut Vec<Link<'a>>) -> &'a Expr {
        match expr {
            Expr::Call {
                callee,
                arguments,
                optional,
            } => {
                let base = walk(callee, links);
                links.push(Link::Call {
                    args: arguments,
                    optional: *optional,
                });
                base
            }
            Expr::Member {
                object,
                property,
                computed: _,
                optional,
            } => {
                let base = walk(object, links);
                links.push(Link::Prop {
                    key: property,
                    optional: *optional,
                });
                base
            }
            Expr::TaggedTemplate { tag, parts } => {
                let base = walk(tag, links);
                links.push(Link::Template { parts });
                base
            }
            other => other,
        }
    }
    let mut links = Vec::new();
    let base = walk(expr, &mut links);
    (base, links)
}

enum Link<'a> {
    Prop {
        key: &'a Expr,
        optional: bool,
    },
    Call {
        args: &'a [ae_js_syntax::Arg],
        optional: bool,
    },
    Template {
        parts: &'a [ae_js_syntax::TemplatePart],
    },
}

/// True when evaluating `expr` as an argument to a bare-identifier call cannot
/// mutate any binding, invoke user code, or trigger observable side effects
/// before the callee binding is resolved (ECMA-262 §13.3.6.1).
fn expr_is_call_arg_pure(expr: &Expr) -> bool {
    match expr {
        Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Ident(_)
        | Expr::This => true,
        Expr::Paren(inner) => expr_is_call_arg_pure(inner),
        Expr::Unary { op, argument } => {
            !matches!(op, ae_js_syntax::UnaryOp::Delete) && expr_is_call_arg_pure(argument)
        }
        Expr::Binary { left, right, .. } => {
            expr_is_call_arg_pure(left) && expr_is_call_arg_pure(right)
        }
        _ => false,
    }
}

pub(super) fn peel(expr: &Expr) -> &Expr {
    let mut current = expr;
    while let Expr::Paren(inner) = current {
        current = inner;
    }
    current
}

/// Implements IsAnonymousFunctionDefinition (ECMA-262 §8.5.2): true when the
/// expression syntactically IS a function, arrow, or class definition —
/// parentheses are transparent, but any other operator (including the comma
/// sequence) breaks the definition form even when it evaluates to a function.
fn is_anon_fn_def(expr: &Expr) -> bool {
    match expr {
        Expr::Function(_) | Expr::Arrow(_) | Expr::Class(_) => true,
        Expr::Paren(inner) => is_anon_fn_def(inner),
        _ => false,
    }
}

impl Compiler {
    pub(super) fn snapshot(&self) -> Snap {
        Snap {
            current: self.current,
            env_depth: self.env_depth,
            loops: self.loops.clone(),
            completing: self.completing,
            allows_super: self.allows_super,
            allows_super_call: self.allows_super_call,
            no_arguments: self.no_arguments,
            new_target: self.new_target,
            skip_len: self.skip_fn.len(),
            pending_receiver: self.pending_receiver,
        }
    }

    pub(super) fn restore(&mut self, snap: Snap) {
        self.current = snap.current;
        self.env_depth = snap.env_depth;
        self.loops = snap.loops;
        self.completing = snap.completing;
        self.allows_super = snap.allows_super;
        self.allows_super_call = snap.allows_super_call;
        self.no_arguments = snap.no_arguments;
        self.new_target = snap.new_target;
        self.skip_fn.truncate(snap.skip_len);
        self.pending_receiver = snap.pending_receiver;
    }

    fn compile_array(&mut self, items: &[Option<Expr>]) -> Result<u32, CompileError> {
        let dst = self.reg()?;
        self.emit(Op::Array { dst });
        for item in items {
            match item {
                None => {
                    self.emit(Op::ArrayHole { arr: dst });
                }
                Some(Expr::Spread(inner)) => {
                    let src = self.compile_expr(inner)?;
                    self.emit(Op::SpreadArr { arr: dst, src });
                }
                Some(expr) => {
                    let src = self.compile_expr(expr)?;
                    self.emit(Op::ArrayElem { arr: dst, src });
                }
            }
        }
        Ok(dst)
    }

    fn compile_object(&mut self, props: &[ObjProp]) -> Result<u32, CompileError> {
        // ECMA-262 §13.15.5.1: the cover-grammar shorthand-with-default form
        // `{a = init}` is only valid when reinterpreted as a destructuring
        // pattern — in a genuine object literal it is an early error.
        for prop in props {
            if let ObjProp::Value {
                value,
                shorthand: true,
                ..
            } = prop
            {
                if matches!(
                    peel(value),
                    Expr::Assign {
                        op: ae_js_syntax::AssignOp::Assign,
                        ..
                    }
                ) {
                    return Err(err("invalid shorthand property initializer"));
                }
            }
        }
        let dst = self.reg()?;
        self.emit(Op::Object { dst });
        let mut proto_seen = false;
        for prop in props {
            match prop {
                ObjProp::Spread(expr) => {
                    let src = self.compile_expr(expr)?;
                    self.emit(Op::SpreadObj { obj: dst, src });
                }
                ObjProp::Value {
                    key,
                    value,
                    shorthand,
                } if is_proto_init(key, *shorthand) => {
                    if proto_seen {
                        return Err(err("duplicate __proto__ property in object literal"));
                    }
                    proto_seen = true;
                    let proto = self.compile_expr(value)?;
                    self.emit(Op::SetProto { obj: dst, proto });
                }
                ObjProp::Value {
                    key,
                    value,
                    shorthand,
                } => {
                    // ECMA-262 §13.2.5.5 PropertyDefinitionEvaluation: the
                    // computed key converts through ToPropertyKey before the
                    // value expression evaluates.
                    let key = self.compile_key(key)?;
                    let src = self.compile_expr(value)?;
                    // Object-literal data properties use define semantics, and
                    // anonymous function values infer the property key as their
                    // name — but only in `key: value` form, never shorthand
                    // (ECMA-262 §13.3.5.5). The inference decision is syntactic
                    // (IsAnonymousFunctionDefinition): bit 8 of attrs enables
                    // the runtime key application only when the value
                    // expression IS an anonymous definition — `(0, function(){})`
                    // must not infer even though it evaluates to a function.
                    let attrs = if !*shorthand && is_anon_fn_def(value) {
                        15
                    } else {
                        7
                    };
                    self.emit(Op::DefMethod {
                        obj: dst,
                        key,
                        src,
                        attrs,
                    });
                }
                ObjProp::Method { key, func, kind } => {
                    let method = self.compile_method(func, *kind)?;
                    self.emit(Op::SetHome {
                        func: method,
                        home: dst,
                    });
                    let key = self.compile_key(key)?;
                    match kind {
                        MethodKind::Getter => {
                            self.emit(Op::DefGetter {
                                obj: dst,
                                key,
                                src: method,
                                enumerable: 1,
                            });
                        }
                        MethodKind::Setter => {
                            self.emit(Op::DefSetter {
                                obj: dst,
                                key,
                                src: method,
                                enumerable: 1,
                            });
                        }
                        MethodKind::Method => {
                            self.emit(Op::DefMethod {
                                obj: dst,
                                key,
                                src: method,
                                attrs: 15,
                            });
                        }
                    }
                }
            }
        }
        Ok(dst)
    }

    pub(super) fn compile_key(&mut self, key: &PropKey) -> Result<u32, CompileError> {
        self.compile_key_hoisted(key, None)
    }

    /// Compiles a property key; `hoisted` names a hidden lexical temp already
    /// holding the key value for computed class-element keys, which evaluate
    /// once at class-definition time (ECMA-262 §15.7.10 step 10).
    pub(super) fn compile_key_hoisted(
        &mut self,
        key: &PropKey,
        hoisted: Option<&str>,
    ) -> Result<u32, CompileError> {
        match key {
            PropKey::Ident(name) | PropKey::String(name) => self.load_string(name),
            PropKey::Number(value) => {
                let idx = self.intern_number(*value)?;
                let dst = self.reg()?;
                self.emit(Op::LoadConst { dst, idx });
                Ok(dst)
            }
            PropKey::Computed(expr) => {
                if let Some(temp) = hoisted {
                    let name_id = self.intern_string(temp)?;
                    let dst = self.reg()?;
                    self.emit(Op::GetName { dst, name: name_id });
                    Ok(dst)
                } else {
                    // ECMA-262 §13.2.5.5: ClassElementName and object-literal
                    // keys convert through ToPropertyKey as part of their own
                    // evaluation — user-observable conversion order precedes
                    // the value expressions that follow.
                    let value = self.compile_expr(expr)?;
                    let dst = self.reg()?;
                    self.emit(Op::ToPropKey { dst, src: value });
                    Ok(dst)
                }
            }
            PropKey::Private(name) => self.load_private(name),
        }
    }

    fn compile_template(
        &mut self,
        parts: &[ae_js_syntax::TemplatePart],
    ) -> Result<u32, CompileError> {
        let mut acc = self.load_string("")?;
        for part in parts {
            let piece = match part {
                ae_js_syntax::TemplatePart::Text {
                    cooked: Some(cooked),
                    ..
                } => self.load_string(cooked)?,
                ae_js_syntax::TemplatePart::Text { cooked: None, .. } => {
                    return Err(err("invalid escape in template literal"));
                }
                ae_js_syntax::TemplatePart::Expr(expr) => {
                    // Substitution values convert through string-hint
                    // `ToString` before joining — plain `+` concat would use
                    // default hint and misorder primitive-returning valueOf.
                    let raw = self.compile_expr(expr)?;
                    let dst = self.reg()?;
                    self.emit(Op::Un {
                        dst,
                        op: UN_STR,
                        src: raw,
                    });
                    dst
                }
            };
            let dst = self.reg()?;
            self.emit(Op::Bin {
                dst,
                op: BIN_ADD,
                left: acc,
                right: piece,
            });
            acc = dst;
        }
        Ok(acc)
    }

    /// Spec: ECMA-262 §13.3.8 (`GetTemplateObject`). Pool layout for the
    /// emitted op: `count` cooked strings contiguous from `base`, then the
    /// `count` matching raw strings. Entries append positionally rather than
    /// interning because the op references them as a range.
    fn compile_template_object(
        &mut self,
        parts: &[ae_js_syntax::TemplatePart],
    ) -> Result<u32, CompileError> {
        let texts: Vec<(Option<&str>, &str)> = parts
            .iter()
            .filter_map(|part| match part {
                ae_js_syntax::TemplatePart::Text { cooked, raw } => {
                    Some((cooked.as_deref(), raw.as_str()))
                }
                _ => None,
            })
            .collect();
        let count = u32::try_from(texts.len()).map_err(|_| err("template too large"))?;
        let base =
            u32::try_from(self.constants.len()).map_err(|_| err("constant pool overflow"))?;
        for (cooked, _) in &texts {
            // A non-string pool entry is the cooked `undefined` of an invalid
            // escape in a tagged template (ECMA-262 §12.9.6).
            let constant = match cooked {
                Some(text) => Constant::String((*text).to_owned()),
                None => Constant::Number(f64::NAN),
            };
            self.constants.push(constant);
        }
        for (_, raw) in &texts {
            self.constants.push(Constant::String((*raw).to_owned()));
        }
        let dst = self.reg()?;
        self.emit(Op::TemplateObject { dst, base, count });
        Ok(dst)
    }

    fn compile_unary(&mut self, op: UnaryOp, argument: &Expr) -> Result<u32, CompileError> {
        let argument = peel(argument);
        match op {
            UnaryOp::Typeof => {
                if let Expr::Ident(name) = argument {
                    let dst = self.reg()?;
                    let name = self.name_id(name)?;
                    self.emit(Op::TypeofName { dst, name });
                    return Ok(dst);
                }
            }
            UnaryOp::Delete => {
                return self.compile_delete(argument);
            }
            UnaryOp::Void | UnaryOp::Plus | UnaryOp::Minus | UnaryOp::Not | UnaryOp::BitNot => {}
        }
        let src = self.compile_expr(argument)?;
        let dst = self.reg()?;
        let code = match op {
            UnaryOp::Plus => UN_PLUS,
            UnaryOp::Minus => UN_MINUS,
            UnaryOp::Not => UN_NOT,
            UnaryOp::BitNot => UN_BITNOT,
            UnaryOp::Typeof => UN_TYPEOF,
            UnaryOp::Void => UN_VOID,
            UnaryOp::Delete => return Ok(dst),
        };
        self.emit(Op::Un { dst, op: code, src });
        Ok(dst)
    }

    fn compile_delete(&mut self, argument: &Expr) -> Result<u32, CompileError> {
        match peel(argument) {
            Expr::Ident(name) => {
                if self.functions[self.current].strict {
                    return Err(err(
                        "cannot delete an unqualified identifier in strict mode",
                    ));
                }
                let dst = self.reg()?;
                let name = self.name_id(name)?;
                self.emit(Op::DeleteName { dst, name });
                Ok(dst)
            }
            Expr::Member {
                object,
                property,
                optional,
                ..
            } => {
                if matches!(peel(object), Expr::Super) {
                    // The key expression still evaluates — its side effects
                    // are part of reference formation — but conversion never
                    // happens: the super-reference check throws ReferenceError
                    // first, with the this-binding check ordering ahead of
                    // even the key (ECMA-262 §13.5.1.2 step 4.b).
                    let probe = self.reg()?;
                    self.emit(Op::LoadThis { dst: probe });
                    let _key = self.compile_expr(property)?;
                    self.emit(Op::RaiseSuperDelete);
                    let dst = self.reg()?;
                    self.emit(Op::LoadBool { dst, value: false });
                    return Ok(dst);
                }
                if *optional || has_unparenthesized_optional(object) {
                    return self.compile_optional_delete(peel(argument));
                }
                let obj = self.compile_expr(object)?;
                let key = self.compile_expr(property)?;
                let dst = self.reg()?;
                self.emit(Op::DelProp { dst, obj, key });
                Ok(dst)
            }
            other => {
                let _ = self.compile_expr(other)?;
                let dst = self.reg()?;
                self.emit(Op::LoadBool { dst, value: true });
                Ok(dst)
            }
        }
    }

    /// Lowers `delete` applied to an optional chain ending in a property
    /// reference (`delete a?.b`, `delete a?.b.c`, `delete a?.f().x`).
    ///
    /// Spec: ECMA-262 §13.5.1.2 (`delete` UnaryExpression) & §13.3.9.1
    /// (`OptionalExpression` evaluation) — any short-circuited optional step
    /// yields `undefined` (not a Reference Record), so `delete` evaluates to
    /// `true` without evaluating subsequent links or throwing `TypeError`.
    fn compile_optional_delete(&mut self, expr: &Expr) -> Result<u32, CompileError> {
        let (base, links) = explode_unparenthesized(expr);
        let base_reg = self.compile_expr(base)?;
        let result = self.reg()?;
        self.emit(Op::Move {
            dst: result,
            src: base_reg,
        });
        let mut end_jumps = Vec::new();
        let mut pending_receiver: Option<u32> = None;
        let last_idx = links.len().saturating_sub(1);
        for (idx, link) in links.into_iter().enumerate() {
            let is_last = idx == last_idx;
            match link {
                Link::Prop { key, optional } => {
                    if optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadBool {
                            dst: result,
                            value: true,
                        });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    let key_reg = self.compile_expr(key)?;
                    let dst = self.reg()?;
                    if is_last {
                        self.emit(Op::DelProp {
                            dst,
                            obj: result,
                            key: key_reg,
                        });
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                    } else {
                        let recv = self.reg()?;
                        self.emit(Op::Move {
                            dst: recv,
                            src: result,
                        });
                        pending_receiver = Some(recv);
                        self.emit(Op::GetProp {
                            dst,
                            obj: result,
                            key: key_reg,
                        });
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                    }
                }
                Link::Call { args, optional } => {
                    if optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadBool {
                            dst: result,
                            value: true,
                        });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    let (mode, this_reg) = if let Some(recv) = pending_receiver.take() {
                        (CALL_METHOD, recv)
                    } else {
                        (CALL, result)
                    };
                    self.emit_args(args)?;
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    if is_last {
                        self.emit(Op::LoadBool {
                            dst: result,
                            value: true,
                        });
                    } else {
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                    }
                }
                Link::Template { parts } => {
                    let (mode, this_reg) = if let Some(recv) = pending_receiver.take() {
                        (CALL_METHOD, recv)
                    } else {
                        (CALL, result)
                    };
                    let tmpl = self.compile_template_object(parts)?;
                    self.emit(Op::ArgMark);
                    self.emit(Op::Arg { src: tmpl });
                    for part in parts {
                        if let ae_js_syntax::TemplatePart::Expr(e) = part {
                            let src = self.compile_expr(e)?;
                            self.emit(Op::Arg { src });
                        }
                    }
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    if is_last {
                        self.emit(Op::LoadBool {
                            dst: result,
                            value: true,
                        });
                    } else {
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                    }
                }
            }
        }
        let end_pc = self.here()?;
        for jump in end_jumps {
            self.patch(jump, end_pc)?;
        }
        Ok(result)
    }

    fn compile_update(
        &mut self,
        op: UpdateOp,
        prefix: bool,
        argument: &Expr,
    ) -> Result<u32, CompileError> {
        // Sloppy update of a non-reference target — `f()++` — evaluates the
        // operand's side effects, then throws before any conversion or step:
        // the valueOf of the result never runs (ECMA-262 §13.4 with the
        // IsValidSimpleAssignmentTarget validation ordering).
        // Only call-family results defer validation to runtime — every
        // other non-reference shape (`this`, literals, binary expressions)
        // is the static-semantics early error in every mode.
        let non_reference = matches!(peel(argument), Expr::Call { .. });
        if non_reference && !self.functions[self.current].strict {
            let value = self.compile_expr(argument)?;
            let sink = self.reg()?;
            self.emit(Op::Move {
                dst: sink,
                src: value,
            });
            self.emit(Op::RaiseAssignTarget);
            return Ok(sink);
        }
        let place = self.place(peel(argument))?;
        let raw = self.read_place(&place)?;
        // Spec: ECMA-262 §13.4 step 3 — the expression value is the operand
        // after `ToNumeric`, not the raw reference value; postfix forms
        // answer the converted value, and the step computes from it in the
        // operand's numeric type (`BigInt` steps by `1n`).
        let current = self.reg()?;
        self.emit(Op::Un {
            dst: current,
            op: UN_NUMERIC,
            src: raw,
        });
        let updated = self.reg()?;
        self.emit(Op::Un {
            dst: updated,
            op: if op == UpdateOp::Inc { UN_INC } else { UN_DEC },
            src: current,
        });
        self.write_place(&place, updated)?;
        if prefix { Ok(updated) } else { Ok(current) }
    }

    /// Compiles `a + b + c + …` in a loop. The tree leans left, one level per
    /// operator, and generated code joins thousands of operands this way.
    fn compile_binary(
        &mut self,
        op: BinOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<u32, CompileError> {
        let mut pending = vec![(op, right)];
        let mut first = left;
        while let Expr::Binary { op, left, right } = first {
            pending.push((*op, right));
            first = left;
        }
        let mut value = self.compile_expr(first)?;
        while let Some((op, right)) = pending.pop() {
            value = self.compile_operator(op, value, right)?;
        }
        Ok(value)
    }

    fn compile_operator(
        &mut self,
        op: BinOp,
        left: u32,
        right: &Expr,
    ) -> Result<u32, CompileError> {
        if matches!(op, BinOp::And | BinOp::Or | BinOp::Nullish) {
            let dst = left;
            let when = match op {
                BinOp::And => WHEN_FALSY,
                BinOp::Or => WHEN_TRUTHY,
                BinOp::Nullish => WHEN_NOT_NULLISH,
                _ => WHEN_FALSY,
            };
            let skip = self.jump_if(dst, when);
            let rhs = self.compile_expr(right)?;
            self.emit(Op::Move { dst, src: rhs });
            let pc = self.here()?;
            self.patch(skip, pc)?;
            return Ok(dst);
        }
        let right = self.compile_expr(right)?;
        let dst = self.reg()?;
        self.emit(Op::Bin {
            dst,
            op: bin_code(op),
            left,
            right,
        });
        Ok(dst)
    }

    fn compile_assign(
        &mut self,
        op: AssignOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<u32, CompileError> {
        if op == AssignOp::Assign {
            // Sloppy-mode targets that are not references at all — call
            // results, literals, binary expressions — still evaluate: the
            // target's side effects run, then the reference validation
            // throws before the right-hand side is ever evaluated
            // (ECMA-262 §13.15.2 — strict mode keeps the early error).
            let non_reference = matches!(peel(left), Expr::Call { .. });
            if non_reference && !self.functions[self.current].strict {
                let value = self.compile_expr(left)?;
                let sink = self.reg()?;
                self.emit(Op::Move {
                    dst: sink,
                    src: value,
                });
                self.emit(Op::RaiseAssignTarget);
                // The right-hand side never runs, but it compiles so every
                // closure and name it carries stays registered.
                let rhs = self.compile_expr(right)?;
                self.emit(Op::Move {
                    dst: sink,
                    src: rhs,
                });
                return Ok(sink);
            }
            // Assignment to a bare identifier reference infers the name of an
            // anonymous function definition (ECMA-262 §13.15.2). The
            // reference itself is created before the right-hand side is
            // evaluated (§13.15.2 step 1) — memoize it so a deleting getter
            // or unscopables mutation on the right cannot re-target the write.
            let memo = match peel(left) {
                Expr::Ident(name) => {
                    let base = self.reg()?;
                    let name_id = self.name_id(name)?;
                    self.emit(Op::ResolveNameRef {
                        dst: base,
                        name: name_id,
                    });
                    Some(base)
                }
                _ => None,
            };
            // ECMA-262 §13.15.2 step 1–2: the member reference — object,
            // key expression, and the ToPropertyKey conversion — completes
            // before the right-hand side evaluates, so a throwing key or a
            // mutating getter cannot observe the value mid-computation.
            let member_memo = match peel(left) {
                Expr::Member {
                    object,
                    property,
                    optional,
                    ..
                } if !*optional && !matches!(peel(object), Expr::Super) => {
                    // The key expression evaluates with the reference but
                    // its ToPropertyKey conversion defers into the write —
                    // after the right-hand side (ECMA-262 §13.3.4/§13.15.2).
                    let obj = self.compile_expr(object)?;
                    let key = self.compile_expr(property)?;
                    Some((obj, key))
                }
                _ => None,
            };
            // `super[k] = v` follows the same left-to-right order: the this
            // binding resolves (TDZ probe), the key expression runs, the
            // right-hand side runs, and only the write converts the key and
            // resolves the super base (ECMA-262 §13.3.3/§13.15.2).
            let super_memo = match peel(left) {
                Expr::Member {
                    object,
                    property,
                    optional,
                    ..
                } if !*optional && matches!(peel(object), Expr::Super) => {
                    if !self.allows_super {
                        return Err(err(
                            "'super' is only valid inside a method or derived constructor",
                        ));
                    }
                    let probe = self.reg()?;
                    self.emit(Op::LoadThis { dst: probe });
                    Some(self.compile_expr(property)?)
                }
                _ => None,
            };
            // NamedEvaluation needs IsIdentifierRef of the LHS itself:
            // `(fn) = function(){}` keeps the anonymous name "" because a
            // parenthesized identifier is not an IdentifierRef
            // (ECMA-262 §13.15.2).
            let value = match left {
                Expr::Ident(name) => self.compile_expr_infer(right, name)?,
                _ => self.compile_expr(right)?,
            };
            if let (Expr::Ident(name), Some(base)) = (peel(left), memo) {
                let name_id = self.name_id(name)?;
                self.emit(Op::SetNameRef {
                    name: name_id,
                    ref_obj: base,
                    src: value,
                });
            } else if let Some((obj, key)) = member_memo {
                self.emit(Op::SetProp {
                    obj,
                    key,
                    src: value,
                });
            } else if let Some(key) = super_memo {
                self.emit(Op::SetSuper { key, src: value });
            } else {
                // Pass the unpeeled target: parenthesized object and array
                // literals are not valid destructuring targets, and the
                // distinction is only visible before peeling.
                self.assign_to(left, value)?;
            }
            return Ok(value);
        }
        // Logical assignment (ECMA-262 §13.15.2): the target reference is
        // evaluated exactly once, and the right-hand side runs only when the
        // current value fails the operator's short-circuit condition.
        // Sloppy compound assignment to a non-reference — `f() += x` — runs
        // the target's side effects then throws before the read and before
        // the right-hand side, exactly like the plain-assignment validation
        // (ECMA-262 §13.15.2).
        let non_reference = matches!(peel(left), Expr::Call { .. });
        if non_reference && !self.functions[self.current].strict {
            let value = self.compile_expr(left)?;
            let sink = self.reg()?;
            self.emit(Op::Move {
                dst: sink,
                src: value,
            });
            self.emit(Op::RaiseAssignTarget);
            let rhs = self.compile_expr(right)?;
            self.emit(Op::Move {
                dst: sink,
                src: rhs,
            });
            return Ok(sink);
        }
        let when = match op {
            AssignOp::LogicalOr => Some(WHEN_TRUTHY),
            AssignOp::LogicalAnd => Some(WHEN_FALSY),
            AssignOp::LogicalNullish => Some(WHEN_NOT_NULLISH),
            _ => None,
        };
        let place = self.place(peel(left))?;
        let current = self.read_place(&place)?;
        if let Some(when) = when {
            let skip = self.jump_if(current, when);
            // Named evaluation applies to logical assignment exactly as it
            // does to plain assignment: an anonymous function or class on the
            // right infers its name from a bare-identifier target.
            let rhs = match left {
                Expr::Ident(name) => self.compile_expr_infer(right, name)?,
                _ => self.compile_expr(right)?,
            };
            self.write_place(&place, rhs)?;
            self.emit(Op::Move {
                dst: current,
                src: rhs,
            });
            let pc = self.here()?;
            self.patch(skip, pc)?;
            return Ok(current);
        }
        let rhs = self.compile_expr(right)?;
        let dst = self.reg()?;
        self.emit(Op::Bin {
            dst,
            op: assign_bin(op)?,
            left: current,
            right: rhs,
        });
        self.write_place(&place, dst)?;
        Ok(dst)
    }

    pub(super) fn assign_to(&mut self, left: &Expr, src: u32) -> Result<(), CompileError> {
        match peel(left) {
            Expr::Ident(name) => self.set_name(name, src),
            Expr::Member {
                object,
                property,
                optional,
                ..
            } => {
                if *optional {
                    return Err(err("cannot assign to an optional chain"));
                }
                if matches!(peel(object), Expr::Super) {
                    if !self.allows_super {
                        return Err(err(
                            "'super' is only valid inside a method or derived constructor",
                        ));
                    }
                    let probe = self.reg()?;
                    self.emit(Op::LoadThis { dst: probe });
                    let key = self.compile_expr(property)?;
                    self.emit(Op::SetSuper { key, src });
                    return Ok(());
                }
                let obj = self.compile_expr(object)?;
                let key = self.compile_expr(property)?;
                self.emit(Op::SetProp { obj, key, src });
                Ok(())
            }
            Expr::Array { .. } | Expr::Object { .. }
                if matches!(left, Expr::Array { .. } | Expr::Object { .. }) =>
            {
                // Destructuring targets must be bare literals: a parenthesized
                // object or array literal is not a valid assignment target,
                // even though parenthesized identifiers and members are.
                self.bind_expr(left, src)
            }
            Expr::Super => Err(err("cannot assign to 'super'")),
            Expr::Call { .. } if !self.functions[self.current].strict => {
                // Sloppy iteration heads validate the target at write time:
                // the enumeration value already sits in `src`, the target's
                // own side effects run now, and the validation throws before
                // the write — the body's first pass never starts
                // (ECMA-262 §14.7.5 with §13.15.2).
                let value = self.compile_expr(left)?;
                let sink = self.reg()?;
                self.emit(Op::Move {
                    dst: sink,
                    src: value,
                });
                self.emit(Op::RaiseAssignTarget);
                Ok(())
            }
            _ => Err(err("invalid assignment target")),
        }
    }

    pub(super) fn place(&mut self, expr: &Expr) -> Result<Place, CompileError> {
        match peel(expr) {
            Expr::Ident(name) => {
                let base = self.reg()?;
                let name_id = self.name_id(name)?;
                self.emit(Op::ResolveNameRef {
                    dst: base,
                    name: name_id,
                });
                Ok(Place::Name(name.clone(), base))
            }
            Expr::Member {
                object,
                property,
                optional,
                ..
            } => {
                if *optional {
                    return Err(err("cannot update an optional chain"));
                }
                if matches!(peel(object), Expr::Super) {
                    if !self.allows_super {
                        return Err(err(
                            "'super' is only valid inside a method or derived constructor",
                        ));
                    }
                    let probe = self.reg()?;
                    self.emit(Op::LoadThis { dst: probe });
                    let key = self.compile_expr(property)?;
                    let ck = self.reg()?;
                    // Write-only paths (destructuring targets) never run
                    // `read_place`'s conversion — seed the memo register with
                    // the raw key so the write's own conversion fires exactly
                    // once in every shape (ECMA-262 §6.2.5.5 PutValue step
                    // 4.c converts an unconverted `[[ReferencedName]]`).
                    self.emit(Op::Move { dst: ck, src: key });
                    return Ok(Place::Super { key, ck });
                }
                let object = self.compile_expr(object)?;
                let key = self.compile_expr(property)?;
                let ck = self.reg()?;
                self.emit(Op::Move { dst: ck, src: key });
                Ok(Place::Prop { object, key, ck })
            }
            _ => Err(err("invalid update target")),
        }
    }

    fn read_place(&mut self, place: &Place) -> Result<u32, CompileError> {
        match place {
            Place::Name(name, base) => {
                let dst = self.reg()?;
                let name = self.name_id(name)?;
                self.emit(Op::GetNameRef {
                    dst,
                    name,
                    ref_obj: *base,
                });
                Ok(dst)
            }
            Place::Prop { object, key, ck } => {
                let dst = self.reg()?;
                self.emit(Op::GetPropMemo {
                    dst,
                    obj: *object,
                    key: *key,
                    ck: *ck,
                });
                Ok(dst)
            }
            Place::Super { key, ck } => {
                let dst = self.reg()?;
                self.emit(Op::GetSuperMemo {
                    dst,
                    key: *key,
                    ck: *ck,
                });
                Ok(dst)
            }
        }
    }

    pub(super) fn write_place(&mut self, place: &Place, src: u32) -> Result<(), CompileError> {
        match place {
            Place::Name(name, base) => {
                let name_id = self.name_id(name)?;
                self.emit(Op::SetNameRef {
                    name: name_id,
                    ref_obj: *base,
                    src,
                });
                Ok(())
            }
            Place::Prop { object, ck, .. } => {
                self.emit(Op::SetProp {
                    obj: *object,
                    key: *ck,
                    src,
                });
                Ok(())
            }
            Place::Super { ck, key, .. } => {
                // Conversion is idempotent over already-converted keys, so
                // the memo write shares the read's conversion when one ran
                // and performs its own otherwise — never twice.
                let _ = key;
                self.emit(Op::SetSuperMemo {
                    key: *ck,
                    ck: *ck,
                    src,
                });
                Ok(())
            }
        }
    }
}

#[derive(Clone)]
pub(super) enum Place {
    /// `(name, memoized object base)` — the base register is produced by
    /// `ResolveNameRef` when the place is created, so a compound or logical
    /// assignment reads and writes through one resolution even when a getter
    /// or the right-hand side deletes the property (ECMA-262 §13.15.2).
    Name(String, u32),
    Prop {
        object: u32,
        key: u32,
        /// Converted-key register: `read_place` fills it with the memoized
        /// property key so the write shares one conversion (ECMA-262
        /// §6.2.5.4 — `[[ReferencedName]]` is converted once per reference).
        ck: u32,
    },
    Super {
        key: u32,
        ck: u32,
    },
}

fn bin_code(op: BinOp) -> u8 {
    match op {
        BinOp::Add => BIN_ADD,
        BinOp::Sub => BIN_SUB,
        BinOp::Mul => BIN_MUL,
        BinOp::Div => BIN_DIV,
        BinOp::Rem => BIN_REM,
        BinOp::Pow => BIN_POW,
        BinOp::Shl => BIN_SHL,
        BinOp::Shr => BIN_SHR,
        BinOp::UShr => BIN_USHR,
        BinOp::BitAnd => BIN_BIT_AND,
        BinOp::BitOr => BIN_BIT_OR,
        BinOp::BitXor => BIN_BIT_XOR,
        BinOp::Eq => BIN_EQ,
        BinOp::Ne => BIN_NE,
        BinOp::Seq => BIN_SEQ,
        BinOp::Sne => BIN_SNE,
        BinOp::Lt => BIN_LT,
        BinOp::Lte => BIN_LTE,
        BinOp::Gt => BIN_GT,
        BinOp::Gte => BIN_GTE,
        BinOp::In => BIN_IN,
        BinOp::Instanceof => BIN_INSTANCEOF,
        BinOp::And => BIN_AND,
        BinOp::Or => BIN_OR,
        BinOp::Nullish => BIN_NULLISH,
    }
}

fn assign_bin(op: AssignOp) -> Result<u8, CompileError> {
    Ok(match op {
        AssignOp::Assign => return Err(err("plain assignment is not a binary operator")),
        AssignOp::LogicalAnd | AssignOp::LogicalOr | AssignOp::LogicalNullish => {
            return Err(err("logical assignment is not a binary operator"));
        }
        AssignOp::Add => BIN_ADD,
        AssignOp::Sub => BIN_SUB,
        AssignOp::Mul => BIN_MUL,
        AssignOp::Div => BIN_DIV,
        AssignOp::Rem => BIN_REM,
        AssignOp::Pow => BIN_POW,
        AssignOp::Shl => BIN_SHL,
        AssignOp::Shr => BIN_SHR,
        AssignOp::UShr => BIN_USHR,
        AssignOp::BitAnd => BIN_BIT_AND,
        AssignOp::BitOr => BIN_BIT_OR,
        AssignOp::BitXor => BIN_BIT_XOR,
    })
}

fn is_proto_init(key: &PropKey, shorthand: bool) -> bool {
    if shorthand {
        return false;
    }
    matches!(key, PropKey::Ident(name) | PropKey::String(name) if name == "__proto__")
}

/// Name-inference hint for expression targets: only plain identifiers carry
/// one (ECMA-262 §13.15.5.5 IsIdentifierRef).
pub(super) fn expr_hint(expr: &Expr) -> Option<&str> {
    match peel(expr) {
        Expr::Ident(name) => Some(name.as_str()),
        _ => None,
    }
}
