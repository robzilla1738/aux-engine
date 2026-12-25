use std::fmt::Write as _;

use crate::cell::{JsCell, Key, Slot};
use crate::value;
use ae_gc::{Gc, GcBarrierToken, GcError, GcField, GcScope};
use ae_js_bytecode::{Constant, Op, Program};

use super::{
    ABSENT, EvalOutcome, Fail, Frame, Interp, NO_DST, PKey, Pending, Phase, RegexpStatics, Val,
    VariableEnv, VmError, compiled_private_key, host, host_gc, jit,
};

pub(crate) fn fail_gc<'gc>(err: GcError) -> Fail<'gc> {
    // Temporary diagnosis aid.
    host(format!(
        "{err}\n{}",
        std::backtrace::Backtrace::force_capture()
    ))
}

pub(crate) fn write_slot<'a>(token: &GcBarrierToken<'a>, slot: &mut Slot, val: Val<'a>) {
    if let Some(cell) = val.cell {
        slot.edge = token.field(cell);
        slot.imm = value::heap_bits(cell.compressed().raw());
    } else {
        slot.edge = token.field_option(None);
        slot.imm = val.bits;
    }
}

/// The GC edge of one environment binding slot, or a null edge when the index
/// is absent. [`ae_gc::GcScope::mutate_cell_field`] barriers only that edge, so
/// an assignment to one binding never traces the whole environment.
pub(crate) fn binding_edge(object: &JsCell, index: usize) -> &GcField<JsCell> {
    static ABSENT_BINDING: GcField<JsCell> = GcField::null();
    object
        .bindings_slice()
        .get(index)
        .map_or(&ABSENT_BINDING, |binding| &binding.slot.edge)
}

/// The GC edge of one stored array element, or a null edge when the index is
/// absent. [`ae_gc::GcScope::mutate_cell_field`] reads it before and after a
/// single-element store so the barrier costs O(1) rather than tracing the
/// whole element table.
pub(crate) fn element_edge(object: &JsCell, index: u32) -> &GcField<JsCell> {
    static ABSENT_ELEMENT: GcField<JsCell> = GcField::null();
    object
        .elements_map()
        .and_then(|map| map.get(index))
        .map_or(&ABSENT_ELEMENT, |element| &element.slot.edge)
}

/// The GC value edge of one own data property slot, or a null edge when absent.
/// [`ae_gc::GcScope::mutate_cell_field`] reads it before and after a single
/// property push/update so the barrier costs O(1) rather than tracing every
/// property of wide objects (DOM cache, globals, module namespaces, FiberNodes).
pub(crate) fn prop_value_edge(object: &JsCell, index: usize) -> &GcField<JsCell> {
    static ABSENT_PROP: GcField<JsCell> = GcField::null();
    object
        .props()
        .get(index)
        .map_or(&ABSENT_PROP, |prop| &prop.value.edge)
}

/// The canonical array index spelled by `text`, or `None` when the property
/// name is not one. Both `[[Get]]`/`[[Set]]` key conversion and the JIT's store
/// cache need the same predicate, so it lives here.
pub(crate) fn canonical_index(text: &str) -> Option<u32> {
    if text.is_empty() || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number: u64 = text.parse().ok()?;
    if number >= 0xFFFF_FFFF {
        return None;
    }
    u32::try_from(number).ok()
}

pub(crate) fn parse_key(text: &str) -> PKey {
    if let Some(index) = canonical_index(text) {
        return PKey::Index(index);
    }
    PKey::Str(text.into())
}

pub(crate) fn prop_matches(key: &Key, want: &PKey) -> bool {
    match (key, want) {
        (Key::Str(text), PKey::Str(want)) => text == want,
        (Key::Str(text), PKey::Index(index)) => index_spelled(text, *index),
        (Key::Sym(id), PKey::Sym(want)) => id == want,
        _ => false,
    }
}

/// `O(1)` own property lookup on indexed cells, linear scan on small cells.
#[inline]
pub(crate) fn prop_pos_pkey(object: &JsCell, want: &PKey) -> Option<usize> {
    match want {
        PKey::Str(name) => object.prop_pos_name(name),
        PKey::Sym(sym) => object.prop_pos_sym(*sym),
        PKey::Index(index) => {
            if object.has_prop_index() {
                let mut buf = [0u8; 10];
                let mut n = *index;
                let mut pos = buf.len();
                loop {
                    pos -= 1;
                    buf[pos] = b'0' + (n % 10) as u8;
                    n /= 10;
                    if n == 0 {
                        break;
                    }
                }
                std::str::from_utf8(&buf[pos..])
                    .ok()
                    .and_then(|text| object.prop_pos_str(text))
            } else {
                object
                    .props()
                    .iter()
                    .position(|prop| prop_matches(&prop.key, want))
            }
        }
    }
}

/// True when `text` is exactly the canonical decimal spelling of `index` — the
/// form [`stored_key`] gives an indexed property.
///
/// Allocation-free on purpose: property lookup compares a key against every
/// name on the receiver and its prototype chain, so formatting the index into
/// a fresh `String` here would allocate several times per property access.
fn index_spelled(text: &str, index: u32) -> bool {
    let bytes = text.as_bytes();
    // ECMA-262 §7.1.21 `ToString` of a non-negative integer: digits only, no
    // sign, and no leading zero except for the value zero itself.
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0] == b'0') {
        return false;
    }
    let mut value: u32 = 0;
    for &digit in bytes {
        if !digit.is_ascii_digit() {
            return false;
        }
        let Some(next) = value
            .checked_mul(10)
            .and_then(|partial| partial.checked_add(u32::from(digit - b'0')))
        else {
            return false;
        };
        value = next;
    }
    value == index
}

/// Cycle guard for the environment and prototype chain walks.
///
/// A chain is a handful of links deep, so the visited set keeps its first
/// links inline: identifier and property access runs one of these walks per
/// operation, and a per-call heap allocation would dominate an otherwise
/// cheap read. Only a pathologically long chain reaches the overflow buffer.
pub(crate) struct ChainSeen {
    inline: [u32; 8],
    len: usize,
    overflow: Vec<u32>,
}

impl ChainSeen {
    pub(crate) fn new() -> Self {
        Self {
            inline: [0; 8],
            len: 0,
            overflow: Vec::new(),
        }
    }

    /// Records `raw` and reports whether the walk already visited it.
    pub(crate) fn visit(&mut self, raw: u32) -> bool {
        if self.inline[..self.len].contains(&raw) || self.overflow.contains(&raw) {
            return true;
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = raw;
            self.len += 1;
        } else {
            self.overflow.push(raw);
        }
        false
    }
}

/// The array-index property key a Number value denotes, when it has one.
///
/// A canonical numeric index is the decimal spelling of an integer in
/// `0..=2^32 - 2` (ECMA-262 §7.1.21, §10.4.2.2); deliberate non-indices such
/// as `"-0"` or `"1e21"` are not produced by `ToString` of a Number in that
/// range, so a Number here converts without formatting a string at all.
pub(crate) fn numeric_index(val: Val<'_>) -> Option<u32> {
    let number = value::as_f64(val.bits)?;
    if !(0.0..0xFFFF_FFFFu64 as f64).contains(&number) || number.fract() != 0.0 {
        return None;
    }
    // `-0.0` converts to the string `"0"`, which is the index zero.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let index = number as u32;
    Some(index)
}

pub(crate) fn stored_key(key: &PKey) -> Key {
    match key {
        PKey::Sym(id) => Key::Sym(*id),
        PKey::Str(text) => Key::Str(text.clone()),
        PKey::Index(index) => Key::Str(index.to_string().into()),
    }
}

pub(crate) fn utf16_units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

pub(crate) fn slice_units(units: &[u16], start: usize, end: usize) -> String {
    let start = start.min(units.len());
    let end = end.min(units.len()).max(start);
    match units.get(start..end) {
        Some(slice) => String::from_utf16_lossy(slice),
        None => String::new(),
    }
}

/// `AdvanceStringIndex` (ECMA-262 §22.2.7.3): the index after `index`.
///
/// With `unicode` set a surrogate pair advances as one code point, so the
/// empty-match loops in `@@match`, `@@replace`, `@@matchAll`, and `@@split`
/// never restart inside an astral character.
pub(crate) fn advance_string_index(units: &[u16], index: usize, unicode: bool) -> usize {
    let next = index.saturating_add(1);
    if !unicode {
        return next;
    }
    match (units.get(index), units.get(next)) {
        (Some(&high), Some(&low))
            if (0xD800..=0xDBFF).contains(&high) && (0xDC00..=0xDFFF).contains(&low) =>
        {
            next + 1
        }
        _ => next,
    }
}

/// `CanonicalNumericIndexString` (ECMA-262 §7.1.23), using this VM's number spelling.
/// `"-0"` is the one string whose display is `"0"`.
pub(crate) fn canonical_numeric_index(text: &str) -> Option<f64> {
    if text == "-0" {
        return Some(-0.0);
    }
    let number = numeric_text(text);
    if value::display_number(number) == text {
        Some(number)
    } else {
        None
    }
}

pub(crate) fn numeric_text(text: &str) -> f64 {
    // ECMA-262 §7.1.4.1.1 trims StrWhiteSpace, which is the Unicode
    // White_Space union PLUS U+FEFF (the zero-width no-break space) — the
    // Rust `char::is_whitespace` property omits it, so the trim set is
    // spelled out here rather than widened through the std property.
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if text.is_empty() {
        return 0.0;
    }
    if text == "Infinity" || text == "+Infinity" {
        return f64::INFINITY;
    }
    if text == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    let (sign, rest) = if let Some(rest) = text.strip_prefix('+') {
        (1.0, rest)
    } else if let Some(rest) = text.strip_prefix('-') {
        (-1.0, rest)
    } else {
        (1.0, text)
    };
    // ECMA-262 §7.1.4.1.1 StrNumericLiteral: the radix-prefixed forms carry
    // no sign in the grammar — a leading +/- makes the whole text non-numeric
    // rather than a negative hex/binary/octal number.
    let signed = text.len() != rest.len();
    if rest.len() >= 2 {
        let bytes = rest.as_bytes();
        let prefix = (bytes[0], bytes[1]);
        let is_radix = matches!(prefix, (b'0', b'x' | b'X' | b'b' | b'B' | b'o' | b'O'));
        if is_radix {
            if signed {
                return f64::NAN;
            }
            let radix = match prefix.1 {
                b'x' | b'X' => 16,
                b'b' | b'B' => 2,
                _ => 8,
            };
            return parse_radix(&rest[2..], radix);
        }
    }
    if !rest.chars().any(|ch| ch.is_ascii_digit()) {
        return f64::NAN;
    }
    match rest.parse::<f64>() {
        Ok(number)
            if rest.bytes().all(|byte| {
                byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-')
            }) =>
        {
            sign * number
        }
        _ => f64::NAN,
    }
}

fn parse_radix(text: &str, radix: u32) -> f64 {
    if text.is_empty() {
        return f64::NAN;
    }
    let mut value = 0.0_f64;
    for ch in text.chars() {
        let Some(digit) = ch.to_digit(radix) else {
            return f64::NAN;
        };
        value = value.mul_add(f64::from(radix), f64::from(digit));
    }
    value
}

pub(crate) fn json_escape(text: &str) -> String {
    let mut out = String::from('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if u32::from(ch) < 0x20 => {
                let _ = write!(out, "\\u{code:04x}", code = u32::from(ch));
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// QuoteJSONString over exact UTF-16 units: a lone surrogate must be
/// written as `\uXXXX`, while a well-formed pair stays one character.
pub(crate) fn json_escape_units(units: &[u16]) -> String {
    let mut out = String::from('"');
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        if (0xD800..0xDC00).contains(&unit)
            && units
                .get(index + 1)
                .is_some_and(|next| (0xDC00..0xE000).contains(next))
        {
            let low = units[index + 1];
            let code = 0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
            if let Some(ch) = char::from_u32(code) {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    ch if u32::from(ch) < 0x20 => {
                        let _ = write!(out, "\\u{code:04x}", code = u32::from(ch));
                    }
                    ch => out.push(ch),
                }
            }
            index += 2;
            continue;
        }
        if (0xD800..0xE000).contains(&unit) {
            let _ = write!(out, "\\u{unit:04x}");
            index += 1;
            continue;
        }
        let ch = char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}');
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if u32::from(ch) < 0x20 => {
                let _ = write!(out, "\\u{code:04x}", code = u32::from(ch));
            }
            ch => out.push(ch),
        }
        index += 1;
    }
    out.push('"');
    out
}

impl<'gc> Interp<'gc> {
    pub(crate) fn boot(
        scope: GcScope<'gc>,
        program: Program,
        symbols: Vec<Option<String>>,
        symbol_registry: Vec<(String, u32)>,
        bigints: Vec<crate::bigint::BigInt>,
        regexp_statics: RegexpStatics,
        prng: u64,
        buffer_registry: ae_gc::FinalizationRegistryId,
    ) -> Result<Self, VmError> {
        let global = scope
            .handle_from_named_root::<JsCell>("global")
            .map_err(host_gc)?;
        let lexical = scope
            .handle_from_named_root::<JsCell>("lexical")
            .map_err(host_gc)?;
        let object_proto = scope
            .handle_from_named_root::<JsCell>("object.proto")
            .map_err(host_gc)?;
        let function_proto = scope
            .handle_from_named_root::<JsCell>("function.proto")
            .map_err(host_gc)?;
        let async_function_proto = scope
            .handle_from_named_root::<JsCell>("async.function.proto")
            .map_err(host_gc)?;
        let generator_proto = scope
            .handle_from_named_root::<JsCell>("generator.proto")
            .map_err(host_gc)?;
        let generator_function_proto = scope
            .handle_from_named_root::<JsCell>("generator.function.proto")
            .map_err(host_gc)?;
        let async_generator_proto = scope
            .handle_from_named_root::<JsCell>("async.generator.proto")
            .map_err(host_gc)?;
        let iterator_helper_proto = scope
            .handle_from_named_root::<JsCell>("iterator.helper.proto")
            .map_err(host_gc)?;
        let async_generator_function_proto = scope
            .handle_from_named_root::<JsCell>("async.generator.function.proto")
            .map_err(host_gc)?;
        let array_proto = scope
            .handle_from_named_root::<JsCell>("array.proto")
            .map_err(host_gc)?;
        let string_proto = scope
            .handle_from_named_root::<JsCell>("string.proto")
            .map_err(host_gc)?;
        let number_proto = scope
            .handle_from_named_root::<JsCell>("number.proto")
            .map_err(host_gc)?;
        let boolean_proto = scope
            .handle_from_named_root::<JsCell>("boolean.proto")
            .map_err(host_gc)?;
        let symbol_proto = scope
            .handle_from_named_root::<JsCell>(super::native::SYMBOL_PROTO_ROOT)
            .map_err(host_gc)?;
        let bigint_proto = scope
            .handle_from_named_root::<JsCell>(super::native::BIGINT_PROTO_ROOT)
            .map_err(host_gc)?;
        let error_proto = scope
            .handle_from_named_root::<JsCell>("error.proto")
            .map_err(host_gc)?;
        let type_error_proto = scope
            .handle_from_named_root::<JsCell>("type_error.proto")
            .map_err(host_gc)?;
        let reference_error_proto = scope
            .handle_from_named_root::<JsCell>("reference_error.proto")
            .map_err(host_gc)?;
        let syntax_error_proto = scope
            .handle_from_named_root::<JsCell>("syntax_error.proto")
            .map_err(host_gc)?;
        let range_error_proto = scope
            .handle_from_named_root::<JsCell>("range_error.proto")
            .map_err(host_gc)?;
        let eval_error_proto = scope
            .handle_from_named_root::<JsCell>("eval_error.proto")
            .map_err(host_gc)?;
        let uri_error_proto = scope
            .handle_from_named_root::<JsCell>("uri_error.proto")
            .map_err(host_gc)?;
        let suppressed_error_proto = scope
            .handle_from_named_root::<JsCell>("suppressed_error.proto")
            .map_err(host_gc)?;
        let regexp_proto = scope
            .handle_from_named_root::<JsCell>("regexp.proto")
            .map_err(host_gc)?;
        let iter_proto = scope
            .handle_from_named_root::<JsCell>("iter.proto")
            .map_err(host_gc)?;
        let map_proto = scope
            .handle_from_named_root::<JsCell>("map.proto")
            .map_err(host_gc)?;
        let set_proto = scope
            .handle_from_named_root::<JsCell>("set.proto")
            .map_err(host_gc)?;
        let weak_map_proto = scope
            .handle_from_named_root::<JsCell>("weak.map.proto")
            .map_err(host_gc)?;
        let weak_set_proto = scope
            .handle_from_named_root::<JsCell>("weak.set.proto")
            .map_err(host_gc)?;
        let weak_ref_proto = scope
            .handle_from_named_root::<JsCell>("weak.ref.proto")
            .map_err(host_gc)?;
        let final_reg_proto = scope
            .handle_from_named_root::<JsCell>("final.reg.proto")
            .map_err(host_gc)?;
        let disposable_proto = scope
            .handle_from_named_root::<JsCell>("disposable.proto")
            .map_err(host_gc)?;
        let async_disposable_proto = scope
            .handle_from_named_root::<JsCell>("async.disposable.proto")
            .map_err(host_gc)?;
        let array_buffer_proto = scope
            .handle_from_named_root::<JsCell>("array.buffer.proto")
            .map_err(host_gc)?;
        let shared_array_buffer_proto = scope
            .handle_from_named_root::<JsCell>("shared.array.buffer.proto")
            .map_err(host_gc)?;
        let data_view_proto = scope
            .handle_from_named_root::<JsCell>("data.view.proto")
            .map_err(host_gc)?;
        let promise_proto = scope
            .handle_from_named_root::<JsCell>("promise.proto")
            .map_err(host_gc)?;
        let promise_ctor = scope
            .handle_from_named_root::<JsCell>("promise.ctor")
            .map_err(host_gc)?;
        let date_proto = scope
            .handle_from_named_root::<JsCell>("date.proto")
            .map_err(host_gc)?;
        let aggregate_error_proto = scope
            .handle_from_named_root::<JsCell>("aggregate.error.proto")
            .map_err(host_gc)?;
        let mut typed_slots: [Option<Gc<'gc, JsCell>>; 12] = std::array::from_fn(|_| None);
        for element in crate::buffer::ELEMENTS {
            let proto = scope
                .handle_from_named_root::<JsCell>(element.proto_root)
                .map_err(host_gc)?;
            let index = element.kind as usize;
            let slot = typed_slots
                .get_mut(index)
                .ok_or_else(|| VmError::Host("bad typed array kind".to_owned()))?;
            *slot = Some(proto);
        }
        let typed_protos = typed_slots
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                VmError::Host("typed prototype root missing after install".to_owned())
            })?;
        let typed_protos = <[_; 12]>::try_from(typed_protos)
            .map_err(|_| VmError::Host("typed prototype root missing after install".to_owned()))?;
        Ok(Self {
            delegate_forward: false,
            delegate_async: false,
            scope,
            program: std::rc::Rc::new(program),
            const_strings: Vec::new(),
            symbols,
            symbol_registry,
            bigints,
            regexp_statics,
            regex_cache: crate::regex_cache::RegexCache::new(),
            prng,
            global,
            lexical,
            object_proto,
            function_proto,
            async_function_proto,
            generator_proto,
            iterator_helper_proto,
            generator_function_proto,
            async_generator_proto,
            async_generator_function_proto,
            array_proto,
            string_proto,
            number_proto,
            boolean_proto,
            symbol_proto,
            bigint_proto,
            error_proto,
            type_error_proto,
            reference_error_proto,
            syntax_error_proto,
            range_error_proto,
            eval_error_proto,
            uri_error_proto,
            suppressed_error_proto,
            regexp_proto,
            iter_proto,
            map_proto,
            set_proto,
            weak_map_proto,
            weak_set_proto,
            weak_ref_proto,
            disposable_proto,
            async_disposable_proto,
            final_reg_proto,
            array_buffer_proto,
            shared_array_buffer_proto,
            data_view_proto,
            promise_proto,
            promise_ctor,
            date_proto,
            aggregate_error_proto,
            typed_protos,
            buffer_registry,
            frames: Vec::new(),
            envs: Vec::new(),
            arg_stack: Vec::new(),
            slot_pool: crate::frame::SlotPool::default(),
            safepoint_roots: Vec::new(),
            marks: Vec::new(),
            native_callees: Vec::new(),
            resume_pins: Vec::new(),
            exception: None,
            returned: None,
            throw_floor: 0,
            closed_iters: Vec::new(),
            debugger_hits: 0,
            microtasks: std::collections::VecDeque::new(),
            performance: super::perf_api::PerformanceClock::process(),
            canvas2d: std::collections::BTreeMap::new(),
            idb: super::indexeddb::IdbState::default(),
            listener_errors: 0,
            script_tasks: 0,
            web_storage_host: None,
            fetch_host: None,
            pending_fetches: super::fetch_api::PendingFetches::default(),
            console_host: None,
            dom_host: None,
            dom_active_traversers: Vec::new(),
            dom_live_node_iterators: Vec::new(),
            ce_pending_roots: Vec::new(),
            module_loader: None,
            module_byte_loader: None,
            script_referrer: String::new(),
            import_map: crate::import_map::ImportMap::default(),
            module_parent: None,
            module_import_waiters: Vec::new(),
            fuel: u64::MAX,
            code_policy: crate::exec::CodePolicy::default(),
            interrupt: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            deadline_tick: 0,
            gc_epoch: 1,
            task_deadline: None,
            eval_deadline: None,
            last_observer_layout_rev: None,
            has_animation_event_listeners: false,
            document_ready_state: "loading",
            allow_cross_origin_navigation: false,
            pending_navigation: None,
            dom_collection_cache: None,
            timer_nesting: 0,
            prefix_stop: None,
            jit: jit::JitState::default(),
            script_telemetry: jit::ScriptTelemetry::default(),
            module_this: false,
            module_graph: Vec::new(),
            module_envs: Vec::new(),
            module_mains: Vec::new(),
            module_eval_pcs: Vec::new(),
            module_progress: Vec::new(),
            module_async_counter: 0,
            module_entry: 0,
            module_entry_completion: None,
        })
    }

    /// Runs `main` from `start` until `stop`, or until the function returns
    /// when `stop` is `None`. The module linker uses this to instantiate every
    /// module before evaluating any body.
    ///
    /// The returned promise is the async function's result promise when this
    /// span evaluates an async module. Instantiation stops before evaluation
    /// and does not publish that promise (ECMA-262 §16.2.1.5 vs §16.2.1.6).
    pub(crate) fn run_span(
        &mut self,
        main: u32,
        start: u32,
        stop: Option<u32>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        // A deferred module can evaluate while an outer call is still
        // collecting arguments. `push_script` clears these stacks for the
        // nested body; root saved `arg_stack` values across GC and root the
        // async module promise across `run_until` (SPEC.md §9).
        self.with_native_roots(|vm| {
            let saved_marks = std::mem::take(&mut vm.marks);
            let saved_args = std::mem::take(&mut vm.arg_stack);
            let saved_arg_roots: Vec<_> = saved_args
                .into_iter()
                .map(|val| vm.root_native(val))
                .collect();
            let outcome = vm.run_span_body(main, start, stop);
            vm.marks = saved_marks;
            vm.arg_stack = saved_arg_roots.into_iter().map(|r| r.get(vm)).collect();
            outcome
        })
    }

    fn run_span_body(
        &mut self,
        main: u32,
        start: u32,
        stop: Option<u32>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        self.prefix_stop = stop;
        let depth = self.frames.len();
        let promise = self.push_script(main)?;
        let promise_root = promise.map(|cell| self.root_cell(cell));
        if stop.is_some()
            && let Some(frame) = self.frames.last_mut()
        {
            frame.async_promise = None;
        }
        if let Some(frame) = self.frames.last_mut() {
            frame.pc = usize::try_from(start).unwrap_or(usize::MAX);
        }
        // Stop when the span's own frame returns. A deferred module evaluated
        // from a namespace read must not resume the importer's frame.
        let result = self.run_until(depth);
        self.prefix_stop = None;
        result?;
        if stop.is_some() {
            Ok(None)
        } else {
            Ok(promise_root.map(|root| root.get(self)))
        }
    }

    pub(crate) fn module_outcome(&mut self) -> Result<EvalOutcome, VmError> {
        self.module_outcome_inner(false)
    }

    /// Completes a page `<script type="module">` evaluation.
    ///
    /// Spec: WHATWG HTML §8.1.6.4 ("execute a module script"): a module with
    /// top-level `await` whose evaluation promise is still pending settles
    /// asynchronously on future event-loop turns rather than throwing.
    pub(crate) fn page_module_outcome(&mut self) -> Result<EvalOutcome, VmError> {
        self.module_outcome_inner(true)
    }

    fn module_outcome_inner(&mut self, allow_pending: bool) -> Result<EvalOutcome, VmError> {
        let entry = self.module_entry;
        let promise = self
            .module_progress
            .get(entry)
            .and_then(|module| module.body);
        let error = self
            .module_progress
            .get(entry)
            .and_then(|module| module.error);
        let value = if let Some(promise) = promise {
            match self.async_evaluation_state(promise) {
                Ok(Some(Ok(value))) => value,
                Ok(Some(Err(reason))) => return Err(self.fail_to_vm(Fail::Throw(reason))),
                Ok(None) if allow_pending => Val::undef(),
                Ok(None) => return Err(self.fail_to_vm(host("module evaluation did not settle"))),
                Err(fail) => return Err(self.fail_to_vm(fail)),
            }
        } else if let Some(error) = error {
            return Err(self.fail_to_vm(Fail::Throw(error)));
        } else if let Some(value) = self.module_entry_completion {
            value
        } else {
            self.returned.unwrap_or_else(Val::undef)
        };
        let type_of = self
            .type_name(value)
            .map_err(|fail| self.fail_to_vm(fail))?;
        let text = match self.display(value) {
            Ok(text) => text,
            Err(_) => format!("[unprintable {type_of}]"),
        };
        Ok(EvalOutcome {
            value: text,
            type_of,
        })
    }

    pub(crate) fn run(&mut self, main: u32) -> Result<EvalOutcome, VmError> {
        let async_promise = match self.push_script(main) {
            Ok(promise) => promise,
            Err(fail) => return Err(self.fail_to_vm(fail)),
        };
        let script_result = self.run_loop();
        let cut = match &script_result {
            Ok(()) => false,
            Err(Fail::Host(_)) => true,
            Err(Fail::Throw(value)) => self.is_stack_overflow_value(*value),
        };
        if cut {
            self.idb.cut = true;
        }
        let mut preserved = self.returned.take().unwrap_or_else(Val::undef);
        // ECMA-262 §27.2 jobs are checkpointed after the outermost script, even
        // when that script completed abruptly. Promise reaction jobs catch script
        // exceptions into their derived promise; a drain error here is therefore
        // a host failure or an abrupt custom capability call. An async module
        // suspends on `await using` disposal and resumes from those jobs.
        // Pin the script's completion value (and async promise) so microtask
        // execution neither clobbers `self.returned` nor collects it.
        let mut async_val = async_promise.map(Val::from_cell);
        let drain_result = self.with_native_roots(|vm| {
            let ret_pin = vm.root_native(preserved);
            let async_pin = async_val.map(|v| vm.root_native(v));
            let res = vm.drain_microtasks();
            preserved = ret_pin.get(vm);
            if let Some(pin) = async_pin {
                async_val = Some(pin.get(vm));
            }
            res
        });
        if let Err(fail) = drain_result {
            return Err(self.fail_to_vm(fail));
        }
        if let Err(fail) = script_result {
            return Err(self.fail_to_vm(fail));
        }
        let value = if let Some(promise) = async_val.and_then(|v| v.cell) {
            match self.async_evaluation_state(promise) {
                Ok(Some(Ok(value))) => value,
                Ok(Some(Err(reason))) => return Err(self.fail_to_vm(Fail::Throw(reason))),
                Ok(None) => return Err(self.fail_to_vm(host("module evaluation did not settle"))),
                Err(fail) => return Err(self.fail_to_vm(fail)),
            }
        } else {
            preserved
        };
        let type_of = self
            .type_name(value)
            .map_err(|fail| self.fail_to_vm(fail))?;
        // The completion display is host-facing reporting, not script
        // semantics: a null-prototype object or a throwing @@toPrimitive must
        // not turn a successful script into a failure. Degrade to a tagged
        // placeholder when the conversion itself throws.
        let text = match self.display(value) {
            Ok(text) => text,
            Err(_) => format!("[unprintable {type_of}]"),
        };
        Ok(EvalOutcome {
            value: text,
            type_of,
        })
    }

    fn push_script(&mut self, main: u32) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let meta = self.meta(main)?;
        let async_promise = if meta.is_async {
            Some(self.new_async_promise()?)
        } else {
            None
        };
        self.envs.clear();
        self.envs.push(self.lexical);
        let (this_bits, this_cell) = if self.module_this {
            (value::undef(), None)
        } else {
            (
                value::heap_bits(self.global.compressed().raw()),
                Some(self.global),
            )
        };
        self.arg_stack.clear();
        self.marks.clear();
        self.frames.push(Frame {
            func: main,
            pc: 0,
            regs: crate::frame::Registers::new(value::u32_as_usize(meta.registers)),
            env_base: 0,
            entry_envs: 1,
            this_bits,
            this_cell,
            this_uninit: false,
            new_target: Val::undef(),
            callee: Val::undef(),
            captured_env: None,
            first_env_done: true,
            return_dst: NO_DST,
            tries: Vec::new(),
            pending: Pending::None,
            completion: Val::undef(),
            strict: meta.strict,
            derived: false,
            constructing: false,
            args: Vec::new(),
            var_env: VariableEnv::Global,
            param_phase: false,
            eval_frame: false,
            classic_script: false,
            this_owner: None,
            in_function: false,
            super_property: false,
            super_call: false,
            async_promise,
            generator: None,
            async_suspended: false,
            arg_base: 0,
            mark_base: 0,
            native_depth: self.native_callees.len(),
            slots_below: 0,
        });
        self.returned = None;
        self.throw_floor = 0;
        Ok(async_promise)
    }

    fn run_loop(&mut self) -> Result<(), Fail<'gc>> {
        self.run_until(0)
    }

    pub(super) fn run_until(&mut self, depth: usize) -> Result<(), Fail<'gc>> {
        let saved = self.throw_floor;
        self.throw_floor = depth;
        let outermost = self.script_telemetry.depth == 0;
        let started = if outermost {
            let active = ae_base::phase_trace::is_active();
            self.script_telemetry.reset(active);
            active.then(std::time::Instant::now)
        } else {
            None
        };
        self.script_telemetry.depth = self.script_telemetry.depth.saturating_add(1);
        let result = match self
            .check_interrupt()
            .and_then(|()| self.check_deadline())
            .and_then(|()| self.check_stack())
        {
            // The frames above `depth` are already in place, so the failure is
            // theirs to handle or unwind, as if their next opcode had thrown.
            Err(Fail::Throw(value)) => {
                self.exception = Some(value);
                self.raise().and_then(|()| self.drive(depth))
            }
            Err(fail) => Err(fail),
            Ok(()) => self.drive(depth),
        };
        self.script_telemetry.depth = self.script_telemetry.depth.saturating_sub(1);
        if let Some(started) = started {
            let total_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            let native_ns = self.script_telemetry.native_ns.min(total_ns);
            let compile_ns = self
                .script_telemetry
                .jit_compile_ns
                .min(total_ns.saturating_sub(native_ns));
            let interp_ns = total_ns
                .saturating_sub(native_ns)
                .saturating_sub(compile_ns);
            ae_base::phase_trace::record_script_execution(
                ae_base::phase_trace::ScriptExecutionSample {
                    native_ns,
                    interp_ns,
                    native_calls: self.script_telemetry.native_calls,
                    native_loop_calls: self.script_telemetry.native_loop_calls,
                    native_region_calls: self.script_telemetry.native_region_calls,
                    interpreted_steps: self.script_telemetry.interpreted_steps,
                },
            );
            self.script_telemetry.active = false;
        }
        self.throw_floor = saved;
        result
    }

    /// Checks the host interrupt flag (and periodic wall-clock deadline when
    /// configured) at loop back-edges, call entry, and native iteration loops.
    #[inline]
    pub(crate) fn check_interrupt(&mut self) -> Result<(), Fail<'gc>> {
        if self.interrupt.load(std::sync::atomic::Ordering::Relaxed) {
            self.idb.cut = true;
            return Err(host("script interrupted"));
        }
        if self.eval_deadline.is_some() {
            let tick = self.deadline_tick;
            self.deadline_tick = tick.wrapping_add(1);
            if tick.trailing_zeros() >= 12 {
                return self.check_deadline();
            }
        }
        Ok(())
    }

    /// Native array and proxy walks check interrupts and, when a test or
    /// conformance harness sets finite fuel, decrement the instruction budget.
    pub(crate) fn charge_step(&mut self) -> Result<(), Fail<'gc>> {
        self.check_interrupt()?;
        if self.fuel == u64::MAX {
            return Ok(());
        }
        let Some(next) = self.fuel.checked_sub(1) else {
            self.idb.cut = true;
            return Err(host("instruction fuel exhausted"));
        };
        self.fuel = next;
        Ok(())
    }

    /// Reads the clock, so [`Self::check_interrupt`] asks only once in 4,096 checks.
    #[cold]
    #[inline(never)]
    fn check_deadline(&mut self) -> Result<(), Fail<'gc>> {
        if let Some(deadline) = self.eval_deadline
            && std::time::Instant::now() >= deadline
        {
            self.idb.cut = true;
            return Err(host("evaluation wall-clock deadline exceeded"));
        }
        Ok(())
    }

    fn drive(&mut self, depth: usize) -> Result<(), Fail<'gc>> {
        loop {
            if self.frames.len() <= depth {
                return Ok(());
            }
            if let Some(stop) = self.prefix_stop
                && self.frames.len() == depth + 1
                && self
                    .frames
                    .last()
                    .is_some_and(|frame| frame.pc >= usize::try_from(stop).unwrap_or(usize::MAX))
            {
                self.frames.pop();
                return Ok(());
            }
            if self.fuel != u64::MAX {
                self.charge_step()?;
            }
            // A compiled region raises its exceptions from inside the entry
            // gate, so they take the same path a thrown opcode does: the
            // driver records the value and unwinds, which is what lets an
            // enclosing `try` in the *interpreter* still catch it.
            match self.jit_try_enter() {
                Ok(true) => continue,
                Ok(false) => {}
                Err(Fail::Throw(value)) => {
                    self.exception = Some(value);
                    self.raise()?;
                    continue;
                }
                Err(fail) => return Err(fail),
            }
            match self.step() {
                Ok(()) => {}
                Err(Fail::Throw(value)) => {
                    self.exception = Some(value);
                    self.raise()?;
                }
                Err(fail) => return Err(fail),
            }
        }
    }

    pub(crate) fn raise(&mut self) -> Result<(), Fail<'gc>> {
        let value = self
            .exception
            .ok_or_else(|| host("raise without an exception"))?;
        loop {
            if self.frames.len() <= self.throw_floor {
                return Err(Fail::Throw(value));
            }
            if self.arm_throw(value)? {
                return Ok(());
            }
            let (entry, dst, async_promise, async_suspended, generator_owner, arg_base, mark_base) =
                self.frames
                    .last()
                    .map(|frame| {
                        (
                            frame.entry_envs,
                            frame.return_dst,
                            frame.async_promise,
                            frame.async_suspended,
                            frame.generator,
                            frame.arg_base,
                            frame.mark_base,
                        )
                    })
                    .unwrap_or((0, NO_DST, None, false, None, 0, 0));
            if let Some(generator) = generator_owner {
                if self.is_async_generator(generator)? {
                    // An exception crossing an async generator boundary
                    // completes the machine abruptly and rejects the
                    // head-of-queue request instead of throwing into the
                    // resumer — mirroring the normal-completion routing in
                    // finish_return (ECMA-262 §27.6.3.3 step 8). Synchronous
                    // generators deliberately keep propagating so the resume
                    // call itself throws.
                    self.envs.truncate(entry);
                    self.arg_stack.truncate(arg_base);
                    self.marks.truncate(mark_base);
                    self.frames.pop();
                    self.exception = None;
                    self.agen_settle(generator, Err(value))?;
                    return Ok(());
                }
            }
            if let Some(promise) = async_promise {
                // An exception crossing an async activation boundary rejects
                // its result promise instead of throwing synchronously into
                // the caller (ECMA-262 §27.7.5.2).
                self.async_reject_result(promise, value)?;
                self.envs.truncate(entry);
                self.arg_stack.truncate(arg_base);
                self.marks.truncate(mark_base);
                self.frames.pop();
                self.exception = None;
                if !async_suspended {
                    self.store_result(dst, Val::from_cell(promise))?;
                }
                return Ok(());
            }
            self.envs.truncate(entry);
            // An abrupt pop drops the frame's unconsumed argument pushes with
            // it — a throw mid-argument-list must not leave values for the
            // caller's next `take_args`.
            self.arg_stack.truncate(arg_base);
            self.marks.truncate(mark_base);
            self.frames.pop();
        }
    }

    fn arm_throw(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let len = self
            .frames
            .last()
            .map(|frame| frame.tries.len())
            .unwrap_or(0);
        for index in (0..len).rev() {
            let info = self.try_info(index)?;
            if info.phase == Phase::Trying && info.catch_pc != ABSENT {
                self.set_phase(index, Phase::InCatch)?;
                self.exception = Some(value);
                self.restore_env(info.env_len)?;
                self.restore_args(info.arg_len, info.mark_len)?;
                self.jump(info.catch_pc)?;
                return Ok(true);
            }
            if info.phase != Phase::InFinally && info.finally_pc != ABSENT {
                self.set_phase(index, Phase::InFinally)?;
                self.set_pending(Pending::Throw(value))?;
                // The exception is captured in the pending completion now —
                // nothing in the finally body may observe it as the current
                // exception: calls made there (disposal methods in
                // particular) start with a clean raise state rather than
                // instantly re-unwinding on the leftover value.
                self.exception = None;
                self.restore_env(info.env_len)?;
                self.restore_args(info.arg_len, info.mark_len)?;
                self.jump(info.finally_pc)?;
                return Ok(true);
            }
            // The exception propagates through a region whose handlers do not
            // capture it — no finally to run and either no catch or an
            // already-entered catch. The try activation is exited, so its
            // record leaves the stack instead of corrupting the ordering an
            // enclosing TryEnd depends on (ECMA-262 §14.15.2).
            self.pop_try()?;
        }
        Ok(false)
    }

    /// Loads a constant-pool value for `Op::LoadConst`. String constants are
    /// immutable primitives, so one cell per constant index is allocated and
    /// reused for the lifetime of this interpreter epoch (a script/timer task),
    /// instead of allocating two `String`s and a heap cell on every execution
    /// of the literal. The cache participates in moving-GC root updates in
    /// [`super::safepoint`].
    fn load_constant(&mut self, idx: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let slot = value::u32_as_usize(idx);
        if let Some(Some(value)) = self.const_strings.get(slot) {
            return Ok(*value);
        }
        enum Loaded {
            Number(f64),
            String(String),
            Units(Vec<u16>),
            BigInt(crate::bigint::BigInt),
        }
        let loaded = match self.program.constants.get(slot) {
            Some(Constant::Number(number)) => Loaded::Number(*number),
            Some(Constant::String(text)) => Loaded::String(text.clone()),
            Some(Constant::Wtf16(units)) => Loaded::Units(units.clone()),
            // Spec: ECMA-262 §12.8.3.2 (`NumericValue` of a literal).
            Some(Constant::BigInt(text)) => Loaded::BigInt(
                crate::bigint::BigInt::parse_literal(text)
                    .ok_or_else(|| host("bad BigInt constant"))?,
            ),
            None => return Err(host("bad constant")),
        };
        let (value, cacheable) = match loaded {
            Loaded::Number(number) => (Val::number(number), false),
            Loaded::String(text) => (self.new_string_owned(text)?, true),
            Loaded::Units(units) => (self.new_string_units_owned(units)?, true),
            Loaded::BigInt(value) => (self.new_bigint(value), false),
        };
        if cacheable {
            if self.const_strings.len() <= slot {
                self.const_strings.resize(slot + 1, None);
            }
            self.const_strings[slot] = Some(value);
        }
        Ok(value)
    }

    /// Runs the opcode at the frame's current `pc`.
    ///
    /// The guarded-region compiler uses this for the one shape with no
    /// machine-code lowering: a call, whose argument list is already pending on
    /// the frame. Dispatching the real opcode reproduces the call exactly.
    pub(crate) fn step(&mut self) -> Result<(), Fail<'gc>> {
        self.script_telemetry.count_interpreted_step();
        let Some(op) = self.fetch()? else {
            return self.do_return(Val::undef());
        };
        match op {
            Op::Nop => Ok(()),
            Op::LoadConst { dst, idx } => {
                let value = self.load_constant(idx)?;
                self.write_reg(dst, value)
            }
            Op::LoadUndef { dst } => self.write_reg(dst, Val::undef()),
            Op::FreshPrivate { dst } => {
                // ECMA-262 §9.2: one new Private Name per class evaluation.
                // The shape matches `compiled_private_key`.
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let text = format!("\u{0}#p#{id}");
                let value = self.new_string(&text)?;
                self.write_reg(dst, value)
            }
            Op::LoadNull { dst } => self.write_reg(dst, Val::null()),
            Op::LoadBool { dst, value } => self.write_reg(dst, Val::bool(value)),
            Op::LoadThis { dst } => {
                let value = self.current_this()?;
                self.write_reg(dst, value)
            }
            Op::LoadImportMeta { dst } => self.op_load_import_meta(dst),
            Op::LoadNewTarget { dst } => {
                let value = self.frame_new_target()?;
                self.write_reg(dst, value)
            }
            Op::LoadArg { dst, index } => {
                let args = self.frame_args()?;
                let value = args
                    .get(value::u32_as_usize(index))
                    .copied()
                    .unwrap_or_else(Val::undef);
                self.write_reg(dst, value)
            }
            Op::ArgsRest { dst, skip } => {
                let value = self.args_rest(skip)?;
                self.write_reg(dst, value)
            }
            Op::MakeArguments { dst } => {
                let value = self.make_arguments()?;
                self.write_reg(dst, value)
            }
            Op::LoadException { dst } => {
                let value = self.exception.unwrap_or_else(Val::undef);
                self.write_reg(dst, value)
            }
            Op::LoadCompletion { dst } => {
                let value = self
                    .frames
                    .last()
                    .map(|frame| frame.completion)
                    .unwrap_or_else(Val::undef);
                self.write_reg(dst, value)
            }
            Op::SetCompletion { src } => {
                let value = self.read_reg(src)?;
                self.frames
                    .last_mut()
                    .ok_or_else(|| host("no frame"))?
                    .completion = value;
                Ok(())
            }
            Op::Move { dst, src } => {
                let value = self.read_reg(src)?;
                self.write_reg(dst, value)
            }
            Op::GetName { dst, name } => {
                let value = self.with_const_str(name, |vm, name| vm.get_name(name))?;
                self.write_reg(dst, value)
            }
            Op::ResolveNameRef { dst, name } => {
                let base = self.with_const_str(name, |vm, name| vm.resolve_name_ref(name))?;
                self.write_reg(dst, base)
            }
            Op::GetNameRef { dst, name, ref_obj } => {
                let base = self.read_reg(ref_obj)?;
                let value = self.with_const_str(name, |vm, name| vm.get_name_ref(name, base))?;
                self.write_reg(dst, value)
            }
            Op::TemplateObject { dst, base, count } => {
                // Spec: ECMA-262 §13.3.8 (`GetTemplateObject`). Both segment
                // arrays are frozen; `raw` is a non-enumerable, non-writable,
                // non-configurable own property of the cooked array. The object
                // is cached per template site: the rebased constant-pool base is
                // unique per site because eval-compiled functions link into the
                // same pool with disjoint ranges — which also reproduces the
                // parse-node keying exactly, since identical source re-evaluated
                // lands in a fresh range. The cache lives under a user-inaccessible
                // key on %Object.prototype%, following the wrap-iterator precedent,
                // which keeps entries rooted per-realm without plumbing.
                let cache_key = format!("\u{200c}template-object#{base}");
                let host = Val::from_cell(self.object_proto);
                let existing = self.get_str(host, &cache_key)?;
                if self.is_object(existing)? {
                    self.write_reg(dst, existing)?;
                    return Ok(());
                }
                let mut raws = Vec::with_capacity(count as usize);
                for i in 0..count {
                    raws.push(self.const_str(base + count + i)?);
                }
                let cooked_arr = self.new_array()?;
                let raw_arr = self.new_array()?;
                for (index, raw) in raws.iter().enumerate() {
                    let idx =
                        u32::try_from(index).map_err(|_| self.type_error("template too large"))?;
                    let cooked_text = match self.program.constants.get(value::u32_as_usize(
                        base + u32::try_from(index).unwrap_or(0),
                    )) {
                        Some(ae_js_bytecode::Constant::String(text)) => Some(text.clone()),
                        Some(ae_js_bytecode::Constant::Wtf16(units)) => {
                            Some(String::from_utf16_lossy(units))
                        }
                        _ => None,
                    };
                    let cv = match cooked_text {
                        Some(text) => self.new_string(&text)?,
                        None => Val::undef(),
                    };
                    self.create_data_index(cooked_arr, idx, cv)?;
                    let rv = self.new_string(raw)?;
                    self.create_data_index(raw_arr, idx, rv)?;
                }
                self.set_integrity_level(raw_arr, true)?;
                let mut desc = crate::exec::PropertyDesc::data_value(raw_arr);
                desc.writable = Some(false);
                desc.enumerable = Some(false);
                desc.configurable = Some(false);
                self.define_own_property(cooked_arr, &crate::exec::PKey::Str("raw".into()), desc)?;
                self.set_integrity_level(cooked_arr, true)?;
                let mut cache_desc = crate::exec::PropertyDesc::data_value(cooked_arr);
                cache_desc.writable = Some(true);
                cache_desc.enumerable = Some(false);
                cache_desc.configurable = Some(true);
                self.define_own_property(
                    host,
                    &crate::exec::PKey::Str(cache_key.into()),
                    cache_desc,
                )?;
                self.write_reg(dst, cooked_arr)
            }
            Op::SetNameRef { name, ref_obj, src } => {
                let base = self.read_reg(ref_obj)?;
                let value = self.read_reg(src)?;
                self.with_const_str(name, |vm, name| vm.set_name_ref(name, base, value))
            }
            Op::SetName { name, src } => {
                let value = self.read_reg(src)?;
                self.with_const_str(name, |vm, name| vm.set_name(name, value))
            }
            Op::ToPropKey { dst, src } => {
                let value = self.read_reg(src)?;
                let key = self.prop_key_val(value)?;
                self.write_reg(dst, key)
            }
            Op::SetVarName { name, src } => {
                let value = self.read_reg(src)?;
                self.with_const_str(name, |vm, name| vm.set_var_name(name, value))
            }
            Op::TypeofName { dst, name } => {
                let value = self.with_const_str(name, |vm, name| {
                    let text = vm.typeof_name(name)?;
                    vm.new_string(&text)
                })?;
                self.write_reg(dst, value)
            }
            Op::DeleteName { dst, name } => {
                let bit = self.with_const_str(name, |vm, name| vm.delete_name(name))?;
                self.write_reg(dst, Val::bool(bit))
            }
            Op::Declare { name, kind } => {
                self.with_const_str(name, |vm, name| vm.declare(name, kind))
            }
            Op::InitName { name, src } => {
                let value = self.read_reg(src)?;
                self.with_const_str(name, |vm, name| vm.init_name(name, value))
            }
            Op::Bin {
                dst,
                op,
                left,
                right,
            } => {
                let left = self.read_reg(left)?;
                let right = self.read_reg(right)?;
                let value = self.binary(op, left, right)?;
                self.write_reg(dst, value)
            }
            Op::Un { dst, op, src } => {
                let src = self.read_reg(src)?;
                let value = self.unary(op, src)?;
                self.write_reg(dst, value)
            }
            Op::Jump { pc } => self.jump(pc),
            Op::JumpIf { pc, src, when } => {
                let value = self.read_reg(src)?;
                if self.when(value, when)? {
                    self.jump(pc)
                } else {
                    Ok(())
                }
            }
            Op::Unwind { depth, pc } => self.unwind(depth, pc),
            Op::Object { dst } => {
                let value = self.new_object()?;
                self.write_reg(dst, value)
            }
            Op::Array { dst } => {
                let value = self.new_array()?;
                self.write_reg(dst, value)
            }
            Op::SetProto { obj, proto } => {
                let obj = self.read_reg(obj)?;
                let proto = self.read_reg(proto)?;
                // ECMA-262 §13.3.2.5 — the object-literal `__proto__` form is
                // inert unless the value is an object or null; primitives do
                // not throw, they simply leave the default prototype in place.
                if proto.cell.is_some() && self.is_object(proto)? || self.is_null(proto) {
                    self.set_prototype(obj, proto, self.frame_strict())?;
                }
                Ok(())
            }
            Op::GetProp { dst, obj, key } => {
                let obj = self.read_reg(obj)?;
                // The base null-check precedes key conversion, matching
                // GetValue's ordering — a throwing `toString` on the key must
                // not reach user code when the base already forces a
                // TypeError (ECMA-262 §6.2.5.4).
                if self.is_nullish(obj) {
                    return Err(self.nullish_access_error("read", "reading", key));
                }
                let key_val = self.read_reg(key)?;
                if let Some(cell) = obj.cell
                    && let Some(idx) = fast_u32_index(key_val.bits)
                    && self.scope.get(cell).map_err(fail_gc)?.kind()
                        == crate::cell::KIND_TYPED_ARRAY
                {
                    let value = self.typed_array_get_u32(cell, idx)?;
                    return self.write_reg(dst, value);
                }
                let key = self.val_key(key_val)?;
                let private =
                    matches!(&key, crate::exec::PKey::Str(text) if compiled_private_key(text));
                // ECMA-262 §15.7.1 PrivateGet: the element must be installed
                // on the receiver itself — the brand check is own-property,
                // so a private member inherited down the class hierarchy
                // (a static private method reaching a subclass constructor)
                // is a TypeError exactly as a missing one is.
                if private {
                    let own = obj
                        .cell
                        .map(|cell| self.prop_at(cell, &key))
                        .transpose()?
                        .flatten();
                    let Some(own) = own else {
                        return Err(self.type_error(
                            "cannot read private member from an object whose class did not declare it",
                        ));
                    };
                    if own.accessor && own.getter == 0 {
                        // PrivateGet step 6.b: an accessor whose getter is
                        // absent throws where an ordinary read is undefined.
                        return Err(self.type_error("private accessor has no getter"));
                    }
                }
                let value = self.get_key(obj, &key, obj)?;
                self.write_reg(dst, value)
            }
            Op::GetPropMemo { dst, obj, key, ck } => {
                let obj = self.read_reg(obj)?;
                if self.is_nullish(obj) {
                    return Err(self.nullish_access_error("read", "reading", key));
                }
                let converted = self.prop_key_val(self.read_reg(key)?)?;
                self.write_reg(ck, converted)?;
                let key = self.val_key(converted)?;
                let private =
                    matches!(&key, crate::exec::PKey::Str(text) if compiled_private_key(text));
                // ECMA-262 §15.7.1 PrivateGet: the element must be installed
                // on the receiver itself — the brand check is own-property,
                // so a private member inherited down the class hierarchy
                // (a static private method reaching a subclass constructor)
                // is a TypeError exactly as a missing one is.
                if private {
                    let own = obj
                        .cell
                        .map(|cell| self.prop_at(cell, &key))
                        .transpose()?
                        .flatten();
                    let Some(own) = own else {
                        return Err(self.type_error(
                            "cannot read private member from an object whose class did not declare it",
                        ));
                    };
                    if own.accessor && own.getter == 0 {
                        // PrivateGet step 6.b: an accessor whose getter is
                        // absent throws where an ordinary read is undefined.
                        return Err(self.type_error("private accessor has no getter"));
                    }
                }
                let value = self.get_key(obj, &key, obj)?;
                self.write_reg(dst, value)
            }
            Op::SetProp { obj, key, src } => {
                let obj = self.read_reg(obj)?;
                if self.is_nullish(obj) {
                    return Err(self.nullish_access_error("set", "setting", key));
                }
                let key_val = self.read_reg(key)?;
                let value = self.read_reg(src)?;
                // The index fast path writes the backing store directly, which
                // throws on an immutable buffer. An immutable view must instead
                // take `[[Set]]`, whose step 1.a.ii returns *false* without
                // converting: sloppy code then continues silently and strict
                // code throws from `set` (ECMA-262 §10.4.5.5, §13.15.1).
                if let Some(cell) = obj.cell
                    && let Some(idx) = fast_u32_index(key_val.bits)
                    && self.scope.get(cell).map_err(fail_gc)?.kind()
                        == crate::cell::KIND_TYPED_ARRAY
                    && !self.typed_array_immutable(cell)?
                {
                    return self.typed_array_set_u32(cell, idx, value);
                }
                let key = self.val_key(key_val)?;
                // Writes to a private element the receiver lacks throw —
                // assignment never creates private fields (ECMA-262 §15.7.1).
                // Field installation uses define semantics, so this branch
                // only sees genuine assignments.
                let private =
                    matches!(&key, crate::exec::PKey::Str(text) if compiled_private_key(text));
                // PrivateSet brand-checks the receiver itself. `HasProperty`
                // walks the prototype chain, so a subclass constructor would
                // see the base class's static auto-accessor slot and the
                // write would land on the base (proposal-decorators, and
                // ECMA-262 §15.7.1 PrivateSet).
                if private {
                    let own = obj
                        .cell
                        .map(|cell| self.prop_at(cell, &key))
                        .transpose()?
                        .flatten();
                    if own.is_none() {
                        return Err(self.type_error(
                            "cannot write private member to an object whose class did not declare it",
                        ));
                    }
                }
                // ECMA-262 §15.7.1 PrivateSet: writes to a private method or a
                // setter-less private accessor throw unconditionally — unlike
                // ordinary sloppy-mode writes there is no silent failure, so
                // the write runs with strict failure semantics regardless of
                // the containing code's strictness.
                self.set(obj, key, value, obj, self.frame_strict() || private)
            }
            Op::DelProp { dst, obj, key } => {
                let obj = self.read_reg(obj)?;
                let key = self.val_key(self.read_reg(key)?)?;
                let bit = self.delete(obj, key, self.frame_strict())?;
                self.write_reg(dst, Val::bool(bit))
            }
            Op::DefMethod {
                obj,
                key,
                src,
                attrs,
            } => {
                let obj = self.read_reg(obj)?;
                if obj.cell.is_none() {
                    return Err(self.type_error("method target is not an object"));
                }
                let key = self.val_key(self.read_reg(key)?)?;
                let value = self.read_reg(src)?;
                if attrs & 8 != 0 {
                    self.set_function_name_runtime(value, &key, "")?;
                }
                // DefineMethodProperty runs [[DefineOwnProperty]] validation:
                // overwriting a non-configurable own property — the class
                // constructor's own `prototype` in particular — is a
                // TypeError (ECMA-262 §15.7.14, §10.1.6.3).
                // Incompatibility per [[DefineOwnProperty]] validation: a
                // non-configurable, non-writable data property cannot become
                // writable or configurable, which is exactly the shape of a
                // method definition colliding with the constructor's own
                // `prototype` (ECMA-262 §10.1.6.3).
                if let Some(cell) = obj.cell
                    && let Some(view) = self.prop_at(cell, &key)?
                {
                    let _ = view;
                    // ECMA-262 §15.7.10 step 2-3 / §15.7.5 PrivateFieldAdd:
                    // installing a private method or field when the receiver
                    // already carries the element is a TypeError — ordinary
                    // define semantics would silently overwrite. Reachable
                    // when a constructor override reuses one object across
                    // two constructions.
                    if matches!(&key, crate::exec::PKey::Str(text) if compiled_private_key(text)) {
                        return Err(
                            self.type_error("private member is already present on the object")
                        );
                    }
                }
                // DefineMethodProperty and CreateDataPropertyOrThrow share
                // [[DefineOwnProperty]] validation (ECMA-262 §10.1.6.3):
                // frozen receivers reject, non-configurable collisions reject,
                // and proxies observe the defineProperty trap — the raw
                // internal define bypassed all three.
                let defined = self.define_own_property(
                    obj,
                    &key,
                    crate::exec::PropertyDesc {
                        value: Some(value),
                        writable: Some(attrs & 1 != 0),
                        getter: None,
                        setter: None,
                        enumerable: Some(attrs & 2 != 0),
                        configurable: Some(attrs & 4 != 0),
                    },
                )?;
                if !defined {
                    return Err(self.type_error("Cannot define property on the receiver"));
                }
                Ok(())
            }
            Op::ArrayElem { arr, src } => {
                let arr = self.read_reg(arr)?;
                let value = self.read_reg(src)?;
                self.create_data_push(arr, value)
            }
            Op::ArrayHole { arr } => {
                let arr = self.read_reg(arr)?;
                self.array_hole(arr)
            }
            Op::SpreadDirect { src } => {
                // ECMA-262 §10.2.3 step 4: the default derived constructor
                // forwards the argument list itself, not the iterable —
                // user-overridden array iterators must not fire. The rest
                // array is compiler-fresh with dense own elements, so a
                // direct indexed copy is observationally exact.
                let arr = self.read_reg(src)?;
                let len_val = self.get_str(arr, "length")?;
                let len = self.to_number(len_val)? as u32;
                for index in 0..len {
                    let value = self.get_index(arr, index)?;
                    self.arg_stack.push(value);
                }
                Ok(())
            }
            Op::SpreadArr { arr, src } => {
                let arr = self.read_reg(arr)?;
                let src = self.read_reg(src)?;
                self.spread_array(arr, src)
            }
            Op::SpreadObj { obj, src } => {
                let obj = self.read_reg(obj)?;
                let src = self.read_reg(src)?;
                self.spread_object(obj, src)
            }
            Op::Arg { src } => {
                let value = self.read_reg(src)?;
                self.arg_stack.push(value);
                Ok(())
            }
            Op::SpreadArg { src } => {
                let src = self.read_reg(src)?;
                self.spread_args(src)
            }
            Op::ArgMark => {
                self.marks.push(self.arg_stack.len());
                Ok(())
            }
            Op::Call {
                dst,
                callee,
                this_reg,
                mode,
            } => {
                self.check_interrupt()?;
                self.op_call(dst, callee, this_reg, mode)
            }
            Op::CallName { dst, name } => {
                self.check_interrupt()?;
                self.with_const_str(name, |vm, name| vm.call_name(dst, name))
            }
            Op::Return { src } => {
                let value = self.read_reg(src)?;
                self.do_return(value)
            }
            Op::Throw { src } => {
                let value = self.read_reg(src)?;
                self.exception = Some(value);
                Err(Fail::Throw(value))
            }
            Op::Closure { dst, func } => {
                let value = self.make_closure(func)?;
                self.write_reg(dst, value)
            }
            Op::SetHome { func, home } => {
                let func = self.read_reg(func)?;
                let home = self.read_reg(home)?;
                self.set_home(func, home)
            }
            Op::DefGetter {
                obj,
                key,
                src,
                enumerable,
            } => {
                let obj = self.read_reg(obj)?;
                let key = self.val_key(self.read_reg(key)?)?;
                let src = self.read_reg(src)?;
                self.set_function_name_runtime(src, &key, "get ")?;
                // ECMA-262 §15.7.10: re-installing the getter half of a
                // private accessor — possible only when one object passes
                // through the same constructor twice — is a TypeError. A
                // present setter half merges quietly (get/set pairs share
                // one private element), as does a vacant descriptor.
                if matches!(&key, crate::exec::PKey::Str(text) if compiled_private_key(text))
                    && let Some(cell) = obj.cell
                {
                    // ECMA-262 PrivateFieldAdd/PrivateElementAdd: installing a
                    // private element on a non-extensible receiver is a
                    // TypeError ahead of the reinstallation check — the
                    // element model treats the brand as an own slot the
                    // frozen object cannot accept.
                    if self.prop_at(cell, &key)?.is_none() && !self.flags(cell)?.1 {
                        return Err(
                            self.type_error("Cannot add private member to a non-extensible object")
                        );
                    }
                    if let Some(view) = self.prop_at(cell, &key)?
                        && (!view.accessor || view.getter != 0)
                    {
                        return Err(
                            self.type_error("private member is already present on the object")
                        );
                    }
                }
                self.def_accessor(obj, &key, Some(src), None, enumerable != 0)
            }
            Op::DefSetter {
                obj,
                key,
                src,
                enumerable,
            } => {
                let obj = self.read_reg(obj)?;
                let key = self.val_key(self.read_reg(key)?)?;
                let src = self.read_reg(src)?;
                self.set_function_name_runtime(src, &key, "set ")?;
                if matches!(&key, crate::exec::PKey::Str(text) if compiled_private_key(text))
                    && let Some(cell) = obj.cell
                {
                    if self.prop_at(cell, &key)?.is_none() && !self.flags(cell)?.1 {
                        return Err(
                            self.type_error("Cannot add private member to a non-extensible object")
                        );
                    }
                    if let Some(view) = self.prop_at(cell, &key)?
                        && (!view.accessor || view.setter != 0)
                    {
                        return Err(
                            self.type_error("private member is already present on the object")
                        );
                    }
                }
                self.def_accessor(obj, &key, None, Some(src), enumerable != 0)
            }
            Op::Try {
                catch_pc,
                finally_pc,
                end_pc,
            } => self.op_try(catch_pc, finally_pc, end_pc),
            Op::TryEnd => self.op_try_end(),
            Op::FinallyEnd => self.op_finally_end(),
            Op::ForIn { dst, obj } => {
                let obj = self.read_reg(obj)?;
                let iter = self.for_in(obj)?;
                self.write_reg(dst, iter)
            }
            Op::ForInNext { dst, iter, done_pc } => self.for_in_next(dst, iter, done_pc),
            Op::CheckStaticKey { key } => {
                let key_val = self.read_reg(key)?;
                self.check_static_key(key_val)
            }
            Op::ClassHeritage { dst, super_reg } => {
                let super_val = self.read_reg(super_reg)?;
                let proto = self.class_heritage_proto(super_val)?;
                self.write_reg(dst, proto)
            }
            Op::GetIterator { dst, next, src } => {
                let src = self.read_reg(src)?;
                let iter = self.get_iterator(src)?;
                // GetIteratorFromMethod (ECMA-262 §7.4.2) only performs
                // Get(iterator, "next") here — callability is checked when
                // IteratorStep actually calls the method, never eagerly.
                let next_fn = self.iter_next_method(iter)?;
                self.write_reg(next, next_fn)?;
                self.write_reg(dst, iter)
            }
            Op::IterStep {
                dst,
                iter,
                next,
                done_pc,
            } => self.iter_step_op(dst, iter, next, done_pc),
            Op::GetAsyncIterator { dst, src } => {
                let src = self.read_reg(src)?;
                let iter = self.get_async_iterator(src)?;
                self.write_reg(dst, iter)
            }
            Op::RequireCoercible { src } => {
                let value = self.read_reg(src)?;
                if self.is_nullish(value) {
                    return Err(self.type_error("Cannot destructure null or undefined value"));
                }
                Ok(())
            }
            Op::IterClose { iter } => {
                let iter = self.read_reg(iter)?;
                // ECMA-262 §7.4.8 step ordering: when the completion already
                // in flight is a throw, it propagates regardless of what the
                // close itself does — close errors only supersede non-throw
                // completions. The pending completion lives on the frame
                // while the synthetic close region runs, so a close failure
                // against Pending::Throw is swallowed here rather than
                // replacing the original exception at FinallyEnd.
                let result = self.iter_close(iter);
                if result.is_err()
                    && self
                        .frames
                        .last()
                        .is_some_and(|frame| matches!(frame.pending, super::Pending::Throw(_)))
                {
                    return Ok(());
                }
                result
            }
            Op::UsingAcquire { dst, src } => {
                let value = self.read_reg(src)?;
                let method = self.using_acquire(value)?;
                self.write_reg(dst, method)
            }
            Op::Dispose { method, value } => {
                let method = self.read_reg(method)?;

                // The boolean-false witness marks a declarator control flow
                // bypassed entirely — no resource ever registered, so no
                // Dispose call exists at all. Acquired nullish resources
                // record undefined and skip identically for the sync hint.
                if self.is_nullish(method)
                    || (method.cell.is_none() && method.bits == crate::value::bool_bits(false))
                {
                    return Ok(());
                }
                let value = self.read_reg(value)?;
                let result = self.dispose_resource(method, value);
                // ECMA-262 §7.4.7 DisposeResources: the disposal loop always
                // runs to completion, so a dispose failure merges into the
                // frame's pending completion instead of propagating — pairing
                // through SuppressedError when a throw is already in flight,
                // becoming it otherwise — and FinallyEnd re-raises the
                // accumulated completion once every resource has released.
                if let Err(Fail::Throw(error)) = result {
                    let pairing = match self.frames.last() {
                        Some(frame) => match frame.pending {
                            super::Pending::Throw(suppressed) => {
                                Some(self.make_suppressed_error(error, suppressed, None))
                            }
                            super::Pending::None | super::Pending::Normal => Some(Ok(error)),
                            _ => None,
                        },
                        None => Some(Ok(error)),
                    };
                    match pairing {
                        Some(Ok(value)) => {
                            if let Some(frame) = self.frames.last_mut() {
                                frame.pending = super::Pending::Throw(value);
                                return Ok(());
                            }
                            return Err(Fail::Throw(value));
                        }
                        Some(Err(fail)) => return Err(fail),
                        None => return Ok(()),
                    }
                }
                result
            }
            Op::UsingAcquireAsync { dst, src } => {
                let value = self.read_reg(src)?;
                let method = self.using_acquire_async(value)?;
                self.write_reg(dst, method)
            }
            Op::DisposeAsync {
                method,
                value,
                scratch,
            } => {
                let method = self.read_reg(method)?;
                let value = self.read_reg(value)?;
                // ECMA-262 §7.4.6 Dispose step 3: an async disposal awaits its
                // result unconditionally — even when the method is undefined
                // because the resource was nullish, since CreateDisposableResource
                // still records those for the async hint. The observable is
                // microtask timing, so the skip must itself suspend.
                // The boolean-false witness is the bypassed-declarator
                // sentinel: nothing ever registered, no Dispose call exists,
                // and — unlike an acquired nullish resource — no await hop
                // suspends either (ECMA-262 §7.4.7 — the disposal list only
                // ever holds resources CreateDisposableResource produced).
                if method.cell.is_none() && method.bits == crate::value::bool_bits(false) {
                    return Ok(());
                }
                if self.is_nullish(method) {
                    self.write_reg(scratch, Val::undef())?;
                    return self.op_await(scratch, scratch);
                }
                // The await suspension is the dispatch's final act — the frame
                // capture happens after the call completes, so resumption
                // re-enters at the next op exactly as a compiled call/await
                // pair would arrange.
                let call_result = self.call_value(method, value, &[], super::CallMode::Call);
                match call_result {
                    Err(err) => {
                        // A synchronously throwing disposer completes its
                        // Dispose step immediately — no await follows — and
                        // the failure merges into the frame's pending
                        // completion exactly like the sync op: paired through
                        // SuppressedError over a throw in flight, becoming
                        // the pending throw otherwise, while the disposal
                        // sequence continues with the remaining resources
                        // (ECMA-262 §7.4.6 step 2 with §7.4.7 step 4).
                        if let Fail::Throw(error) = err {
                            let pairing = match self.frames.last() {
                                Some(frame) => match frame.pending {
                                    super::Pending::Throw(suppressed) => {
                                        Some(self.make_suppressed_error(error, suppressed, None))
                                    }
                                    super::Pending::None | super::Pending::Normal => {
                                        Some(Ok(error))
                                    }
                                    _ => None,
                                },
                                None => Some(Ok(error)),
                            };
                            match pairing {
                                Some(Ok(value)) => {
                                    if let Some(frame) = self.frames.last_mut() {
                                        frame.pending = super::Pending::Throw(value);
                                        return Ok(());
                                    }
                                    return Err(Fail::Throw(value));
                                }
                                Some(Err(fail)) => return Err(fail),
                                None => return Ok(()),
                            }
                        }
                        Err(err).map(|_: Val<'gc>| ())
                    }
                    Ok(result) => {
                        self.write_reg(scratch, result)?;
                        // The disposal await carries a bespoke rejection
                        // continuation: a rejected disposer is the disposal
                        // result, which merges into the pending completion
                        // rather than raising over it (ECMA-262 §7.4.7).
                        self.op_await_dispose(scratch, scratch)
                    }
                }
            }
            Op::SuperCall { dst } => {
                self.check_interrupt()?;
                self.super_call(dst)
            }
            Op::GetSuper { dst, key } => {
                let raw = self.read_reg(key)?;
                let value = self.get_super_val(raw)?;
                self.write_reg(dst, value)
            }
            Op::SetSuper { key, src } => {
                let raw = self.read_reg(key)?;
                let value = self.read_reg(src)?;
                self.set_super_val(raw, value)
            }
            Op::GetSuperMemo { dst, key, ck } => {
                let raw = self.read_reg(key)?;
                let value = self.get_super_memo(raw, ck)?;
                self.write_reg(dst, value)
            }
            Op::SetSuperMemo { key, ck, src } => {
                let raw = self.read_reg(key)?;
                let value = self.read_reg(src)?;
                self.set_super_memo(raw, ck, value)
            }
            Op::RaiseSuperDelete => Err(self.reference_error("Unsupported reference to 'super'")),
            Op::RaiseAssignTarget => {
                Err(self.reference_error("Invalid left-hand side in assignment"))
            }
            Op::EnterEnv => self.enter_env(false, None),
            Op::EnterVarEnv => self.enter_var_env(),
            Op::LeaveEnv => self.leave_env(),
            Op::EnterWith { obj } => {
                let obj = self.read_reg(obj)?;
                // The with statement applies ToObject to its expression
                // (ECMA-262 §14.11.2 step 4): nullish values are a TypeError
                // at entry rather than a silently ordinary scope.
                if self.is_nullish(obj) {
                    return Err(self.type_error("with requires an object"));
                }
                self.enter_env(true, obj.cell)
            }
            Op::RegExp {
                dst,
                pattern,
                flags,
                units,
            } => {
                let pattern = self.const_str(pattern)?;
                let flags = self.const_str(flags)?;
                let exact = match units {
                    Some(units) => Some(self.const_units(units)?),
                    None => None,
                };
                let value = match exact {
                    Some(units) => self.new_regexp_units(&pattern, &units, &flags)?,
                    None => self.new_regexp(&pattern, &flags)?,
                };
                self.write_reg(dst, value)
            }
            Op::RestObj { dst, src, keys } => {
                let src = self.read_reg(src)?;
                let keys = self.read_reg(keys)?;
                let value = self.rest_object(src, keys)?;
                self.write_reg(dst, value)
            }
            Op::Debugger => {
                self.debugger_hits = self.debugger_hits.saturating_add(1);
                Ok(())
            }
            Op::Await { dst, src } => self.op_await(dst, src),
            Op::DynamicImport {
                dst,
                src,
                options,
                source,
            } => self.op_dynamic_import(dst, src, options, source),
            Op::Yield { dst, src, delegate } => self.op_yield(dst, src, delegate != 0),
            Op::GeneratorStart => self.op_generator_start(),
            Op::Callee { dst } => {
                let callee = self
                    .frames
                    .last()
                    .map(|frame| frame.callee)
                    .unwrap_or(Val::undef());
                self.write_reg(dst, callee)
            }
            Op::RunInitializers { arr, this_reg } => {
                let arr_val = self.read_reg(arr)?;
                let this_val = self.read_reg(this_reg)?;
                self.run_initializer_list(arr_val, this_val)
            }
        }
    }

    fn nullish_access_error(&mut self, verb: &str, action: &str, key_reg: u32) -> Fail<'gc> {
        let label = self.read_reg(key_reg).ok().and_then(|val| {
            if let Ok(Some(text)) = self.primitive_string(val) {
                return Some(text);
            }
            if let Some(num) = self.as_number(val) {
                return Some(value::display_number(num));
            }
            if let Some(b) = self.as_bool(val) {
                return Some(b.to_string());
            }
            None
        });
        match label {
            Some(name) => self.type_error(&format!(
                "Cannot {verb} properties of null or undefined ({action} '{name}')"
            )),
            None => self.type_error(&format!("Cannot {verb} properties of null or undefined")),
        }
    }
}

/// Extracts a non-negative `u32` array/typed-array index directly from a
/// NaN-boxed numeric immediate without constructing a `PKey`.
///
/// Spec: ECMA-262 §7.1.19 (`ToPropertyKey`) & §10.4.5.8 — `-0.0` stringifies
/// to `"0"` and maps to index `0`; negative, fractional, or `> u32::MAX`
/// values return `None` so the general path handles them.
#[inline]
fn fast_u32_index(bits: u64) -> Option<u32> {
    if value::tag_of(bits) == Some(value::TAG_INT) {
        let i = value::payload(bits).cast_signed();
        u32::try_from(i).ok()
    } else if value::is_float(bits) {
        let n = f64::from_bits(bits);
        if n == 0.0 {
            Some(0)
        } else if n.is_finite() && n > 0.0 && n <= f64::from(u32::MAX) && n.fract() == 0.0 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Some(n as u32)
        } else {
            None
        }
    } else {
        None
    }
}
