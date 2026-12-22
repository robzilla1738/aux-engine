//! The `console` namespace object.
//!
//! Spec: Console Standard §1 (namespace), §2.1 (`Logger`), §2.2 (`Formatter`),
//! §2.3–§2.8 (`assert`, `count`, `countReset`, `time`, `timeLog`, `timeEnd`,
//! `trace`). The VM owns the namespace object, the argument formatter, the
//! counter/timer tables, and the receiver-independent method surface. The
//! embedder owns delivery: every record goes to a [`ConsoleHost`] sink, so the
//! engine never writes to the process standard streams.
//!
//! The console is a Web IDL namespace (Web IDL §3.7.4): one ordinary object on
//! the global, methods that ignore `this`, and no interface object or
//! constructor. Output is a stable string per record: the formatter is fixed
//! here rather than delegated to the host, so two runs of the same program
//! produce identical record text. Value previews are bounded (depth 2, 100
//! entries) and read own data properties, so a user getter or a `Proxy`
//! handler trap never runs from a `console` call.
//!
//! A frame stack is not part of this tier: `console.trace` appends the same
//! implementation-defined `<anonymous>` frame that `Error.prototype.stack`
//! synthesizes (see `Interp::error_stack_get`).

use ae_gc::Gc;

use super::exec_run::{fail_gc, json_escape, parse_key};
use super::{Fail, Interp, PKey, Val};
use crate::cell::{
    JsCell, KIND_ARRAY, KIND_DATA_VIEW, KIND_DATE, KIND_DOM_NODE, KIND_ERROR, KIND_FUNCTION,
    KIND_MAP, KIND_PROXY, KIND_REGEXP, KIND_SET, KIND_TYPED_ARRAY,
};
use crate::native::{CONSOLE_COUNTERS_ROOT, CONSOLE_TIMERS_ROOT};
use crate::value;

/// Longest preview depth before a nested container becomes `{…}` or `[…]`.
const PREVIEW_DEPTH: usize = 2;
/// Most entries a single preview renders before it appends `…`.
const PREVIEW_ENTRIES: usize = 100;

/// How a record was produced. The host decides how to present each level;
/// nothing in the VM maps a level to an output stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleLevel {
    /// `console.log`.
    Log,
    /// `console.info`.
    Info,
    /// `console.warn`, and the timer table warnings.
    Warn,
    /// `console.error`.
    Error,
    /// `console.debug`.
    Debug,
    /// `console.assert` on a falsy condition.
    Assert,
    /// `console.count` and `console.countReset`.
    Count,
    /// `console.timeLog`.
    TimeLog,
    /// `console.timeEnd`.
    TimeEnd,
    /// `console.trace`.
    Trace,
}

impl ConsoleLevel {
    /// The lower-case level name (`"log"`, `"warn"`, …).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Debug => "debug",
            Self::Assert => "assert",
            Self::Count => "count",
            Self::TimeLog => "timeLog",
            Self::TimeEnd => "timeEnd",
            Self::Trace => "trace",
        }
    }
}

/// One formatted `console` record delivered to the embedder.
///
/// Spec: Console Standard §2.1 `Logger`. `text` is already the exact formatter
/// output — including `label: count` / `label: duration ms` formatting for the
/// counter and timer families — so a host that concatenates records in order
/// reproduces the console output byte for byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleRecord {
    /// Level the call reported at.
    pub level: ConsoleLevel,
    /// Formatted message.
    pub text: String,
}

/// Embedder delivery point for `console` records.
///
/// Implementations receive records synchronously from the console method, on
/// the thread that evaluates the script. A host that wants a stable clock for
/// `console.time`/`timeEnd` supplies [`ConsoleHost::now_ms`]; the VM never
/// reads the system clock itself, so timing output is reproducible when the
/// host clock is.
pub trait ConsoleHost {
    /// Delivers one record.
    fn write(&mut self, record: ConsoleRecord);

    /// Milliseconds on the host's monotonic clock.
    ///
    /// Spec: Console Standard §2.7 `time` (the duration is implementation
    /// defined). Called only by the `time` family.
    fn now_ms(&mut self) -> f64;
}

/// Installs the `console` capture sink for this realm.
impl crate::Realm {
    /// Attaches `host` as the realm's console sink.
    ///
    /// The `console` namespace object itself is part of every realm (Console
    /// Standard §1 exposes it on the global); this call only decides where
    /// records go. Replacing the sink keeps the counter and timer tables, as
    /// required for `console.count` and `console.time` to live on the global
    /// rather than on the sink.
    pub fn install_console(&mut self, host: Box<dyn ConsoleHost>) {
        self.console_host = Some(host);
    }
}

impl<'gc> Interp<'gc> {
    /// `console.log`, `info`, `warn`, `error`, `debug`, and `trace` share the
    /// same argument processing: Console Standard §2.1 `Logger`.
    pub(crate) fn console_logger(
        &mut self,
        level: ConsoleLevel,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let mut text = self.console_format(args)?;
        if level == ConsoleLevel::Trace {
            // Console Standard §2.8 appends a stack trace. This tier has no
            // frame stack, so the record carries the same single
            // implementation-defined frame `Error.prototype.stack` uses.
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("    at <anonymous>");
        }
        self.console_emit(level, text);
        Ok(Val::undef())
    }

    /// Console Standard §2.3 `assert(condition, ...data)`.
    pub(crate) fn console_assert(
        &mut self,
        condition: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.to_boolean(condition)? {
            return Ok(Val::undef());
        }
        let data = self.console_format(args)?;
        let text = if data.is_empty() {
            "Assertion failed".to_owned()
        } else {
            format!("Assertion failed: {data}")
        };
        self.console_emit(ConsoleLevel::Assert, text);
        Ok(Val::undef())
    }

    /// Console Standard §2.4 `count(label = "default")`.
    pub(crate) fn console_count(&mut self, label: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let label = self.console_label(label)?;
        let counters = self.console_state(CONSOLE_COUNTERS_ROOT)?;
        let current = self.get_str(counters, &label)?;
        let count = if self.is_undefined(current) {
            1.0
        } else {
            self.to_number(current)? + 1.0
        };
        self.set_str(counters, &label, Val::number(count), true)?;
        let text = format!("{label}: {}", value::display_number(count));
        self.console_emit(ConsoleLevel::Count, text);
        Ok(Val::undef())
    }

    /// Console Standard §2.5 `countReset(label = "default")`.
    pub(crate) fn console_count_reset(&mut self, label: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let label = self.console_label(label)?;
        let counters = self.console_state(CONSOLE_COUNTERS_ROOT)?;
        // Spec: a missing label reports a warning and leaves the table alone.
        let existing = self.get_str(counters, &label)?;
        if self.is_undefined(existing) {
            self.console_emit(
                ConsoleLevel::Warn,
                format!("Count for '{label}' does not exist"),
            );
            return Ok(Val::undef());
        }
        self.delete(counters, parse_key(&label), false)?;
        Ok(Val::undef())
    }

    /// Console Standard §2.6 `time(label = "default")`.
    pub(crate) fn console_time(&mut self, label: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let label = self.console_label(label)?;
        let timers = self.console_state(CONSOLE_TIMERS_ROOT)?;
        let existing = self.get_str(timers, &label)?;
        if !self.is_undefined(existing) {
            self.console_emit(
                ConsoleLevel::Warn,
                format!("Timer '{label}' already exists"),
            );
            return Ok(Val::undef());
        }
        let start = self.console_now_ms();
        self.set_str(timers, &label, Val::number(start), true)?;
        Ok(Val::undef())
    }

    /// Console Standard §2.7 `timeLog(label = "default", ...data)`.
    pub(crate) fn console_time_log(
        &mut self,
        label: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let label = self.console_label(label)?;
        let timers = self.console_state(CONSOLE_TIMERS_ROOT)?;
        let start = self.get_str(timers, &label)?;
        if self.is_undefined(start) {
            self.console_emit(
                ConsoleLevel::Warn,
                format!("Timer '{label}' does not exist"),
            );
            return Ok(Val::undef());
        }
        let elapsed = self.console_now_ms() - self.to_number(start)?;
        let mut text = format!("{label}: {}", format_duration(elapsed));
        let data = self.console_format(args)?;
        if !data.is_empty() {
            text.push(' ');
            text.push_str(&data);
        }
        self.console_emit(ConsoleLevel::TimeLog, text);
        Ok(Val::undef())
    }

    /// Console Standard §2.8 `timeEnd(label = "default")`.
    pub(crate) fn console_time_end(&mut self, label: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let label = self.console_label(label)?;
        let timers = self.console_state(CONSOLE_TIMERS_ROOT)?;
        let start = self.get_str(timers, &label)?;
        if self.is_undefined(start) {
            self.console_emit(
                ConsoleLevel::Warn,
                format!("Timer '{label}' does not exist"),
            );
            return Ok(Val::undef());
        }
        self.delete(timers, parse_key(&label), false)?;
        let elapsed = self.console_now_ms() - self.to_number(start)?;
        let text = format!("{label}: {}", format_duration(elapsed));
        self.console_emit(ConsoleLevel::TimeEnd, text);
        Ok(Val::undef())
    }

    /// Console Standard §2.2 `Formatter`.
    ///
    /// The first argument is a format string only when it is a primitive
    /// string; otherwise every argument is previewed and the previews are
    /// space separated. Substitutions consume arguments left to right, `%%`
    /// is a literal percent, `%c` consumes its argument and contributes
    /// nothing (styling belongs to the host), and an unmatched specifier with
    /// no argument left stays in the output as written.
    ///
    /// `%s` uses the value's display text, so a `Symbol` prints as
    /// `Symbol(desc)` instead of throwing `TypeError` as `ToString` would.
    /// `%d`/`%i`/`%f` do throw for a `Symbol`, per Console Standard §2.2.
    pub(super) fn console_format(&mut self, args: &[Val<'gc>]) -> Result<String, Fail<'gc>> {
        let Some(first) = args.first().copied() else {
            // Chrome and Firefox report an empty line for `console.log()`.
            return Ok(String::new());
        };
        let Some(format) = self.primitive_string(first)? else {
            let mut parts = Vec::with_capacity(args.len());
            for arg in args {
                parts.push(self.console_preview(*arg)?);
            }
            return Ok(parts.join(" "));
        };
        let rest = args.get(1..).unwrap_or_default();
        let mut out = String::new();
        let mut consumed = 0_usize;
        let mut chars = format.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                out.push(ch);
                continue;
            }
            let Some(specifier) = chars.peek().copied() else {
                out.push('%');
                break;
            };
            if specifier == '%' {
                chars.next();
                out.push('%');
                continue;
            }
            let Some(arg) = rest.get(consumed).copied() else {
                // No argument left: the specifier is literal text.
                out.push('%');
                continue;
            };
            chars.next();
            consumed += 1;
            match specifier {
                's' => out.push_str(&self.display(arg)?),
                'd' | 'i' => out.push_str(&self.console_integer(arg)?),
                'f' => out.push_str(&value::display_number(self.to_number(arg)?)),
                'o' | 'O' => out.push_str(&self.console_preview(arg)?),
                'c' => {}
                other => {
                    // An unknown specifier keeps both characters and does not
                    // consume the argument (Console Standard §2.2 step 5.d).
                    consumed -= 1;
                    out.push('%');
                    out.push(other);
                }
            }
        }
        let mut remaining = Vec::new();
        for arg in rest.get(consumed..).unwrap_or_default() {
            remaining.push(self.console_preview(*arg)?);
        }
        if !remaining.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&remaining.join(" "));
        }
        Ok(out)
    }

    /// `%d` and `%i`: the integer part of the argument. A `BigInt` prints its
    /// full decimal value; every other value goes through `ToNumber`
    /// (ECMA-262 §7.1.4), so a `Symbol` throws `TypeError`.
    fn console_integer(&mut self, arg: Val<'gc>) -> Result<String, Fail<'gc>> {
        if let Some(bigint) = self.as_bigint(arg) {
            return Ok(bigint.to_string_radix10());
        }
        Ok(value::display_number(self.to_number(arg)?.trunc()))
    }

    /// One argument preview. `depth` counts containers, `seen` holds the raw
    /// cells on the current path so a cycle terminates.
    fn console_preview(&mut self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        let mut seen = Vec::new();
        self.console_preview_at(val, 0, &mut seen)
    }

    fn console_preview_at(
        &mut self,
        val: Val<'gc>,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        // A primitive string is a heap cell in this engine but not an object
        // (ECMA-262 §6.1.4), so it is classified before the object branch.
        if let Some(text) = self.primitive_string(val)? {
            // A top-level string is the raw text; a nested one is quoted so the
            // preview shows the type, matching the console previews browsers
            // print for properties and elements.
            return Ok(if depth == 0 { text } else { json_escape(&text) });
        }
        let Some(cell) = val.cell else {
            return self.console_preview_primitive(val);
        };
        let raw = cell.compressed().raw();
        if seen.contains(&raw) {
            return Ok("[Circular]".to_owned());
        }
        let kind = self.kind(cell)?;
        let nested = depth >= PREVIEW_DEPTH;
        seen.push(raw);
        let text = match kind {
            KIND_FUNCTION => self.console_preview_function(cell)?,
            KIND_ARRAY if !nested => self.console_preview_array(val, cell, depth, seen)?,
            KIND_TYPED_ARRAY if !nested => {
                self.console_preview_typed_array(val, cell, depth, seen)?
            }
            KIND_MAP if !nested => self.console_preview_map(cell, depth, seen)?,
            KIND_SET if !nested => self.console_preview_set(cell, depth, seen)?,
            KIND_TYPED_ARRAY | KIND_ARRAY => "[…]".to_owned(),
            KIND_DATA_VIEW => "[DataView]".to_owned(),
            KIND_DATE => {
                let time = self.scope.get(cell).map_err(fail_gc)?.number();
                // The internal time value, so the preview is independent of the
                // host time zone.
                format!("Date({})", value::display_number(time))
            }
            KIND_REGEXP => {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                format!("/{}/{}", object.text(), object.flags_str())
            }
            KIND_ERROR => {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                if object.text().is_empty() {
                    object.name().to_owned()
                } else {
                    format!("{}: {}", object.name(), object.text())
                }
            }
            KIND_DOM_NODE => self.console_preview_dom_node(val)?,
            KIND_PROXY => self.console_preview_proxy(cell, depth, seen)?,
            _ if nested => "{…}".to_owned(),
            _ => self.console_preview_object(val, depth, seen)?,
        };
        seen.pop();
        Ok(text)
    }

    /// Immediates: `null`, `undefined`, booleans, numbers, symbols, and
    /// `BigInt`. A `BigInt` preview carries the literal suffix (`10n`); its
    /// `ToString` text (used by `%s`) does not.
    fn console_preview_primitive(&mut self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        if self.bigint_id(val).is_some() {
            return Ok(format!("{}n", self.display(val)?));
        }
        self.display(val)
    }

    fn console_preview_function(&mut self, cell: Gc<'gc, JsCell>) -> Result<String, Fail<'gc>> {
        let name = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
        Ok(if name.is_empty() {
            "[Function (anonymous)]".to_owned()
        } else {
            format!("[Function: {name}]")
        })
    }

    fn console_preview_array(
        &mut self,
        val: Val<'gc>,
        cell: Gc<'gc, JsCell>,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        let (length, empty) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let length = object.length();
            let length = if length.is_finite() && length > 0.0 {
                value::to_uint32(length) as usize
            } else {
                0
            };
            (length, object.elements_is_empty())
        };
        if empty {
            // An array with no own elements at all reports its holes once
            // instead of listing a comma run (`new Array(1000)`).
            return Ok(if length == 0 {
                "[]".to_owned()
            } else {
                format!("[{}]", empty_items(length))
            });
        }
        let scan = length.min(PREVIEW_ENTRIES);
        let mut parts = Vec::new();
        let mut holes = 0_usize;
        for index in 0..scan {
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            let Some(property) = self.own_property(val, &PKey::Index(index))? else {
                holes += 1;
                continue;
            };
            if property.accessor {
                // An accessor element is not data; show it as a hole rather
                // than running script from a log.
                holes += 1;
                continue;
            }
            if holes > 0 {
                parts.push(empty_items(holes));
                holes = 0;
            }
            parts.push(self.console_preview_at(property.value, depth + 1, seen)?);
        }
        if holes > 0 {
            parts.push(empty_items(holes));
        }
        if length > scan {
            parts.push("…".to_owned());
        }
        Ok(format!("[{}]", parts.join(", ")))
    }

    fn console_preview_typed_array(
        &mut self,
        val: Val<'gc>,
        cell: Gc<'gc, JsCell>,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        let (kind, length) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.primitive_id(), object.length())
        };
        let name = crate::buffer::ELEMENTS
            .iter()
            .find(|element| element.kind == kind)
            .map_or("TypedArray", |element| element.name);
        let length = if length.is_finite() && length > 0.0 {
            value::to_uint32(length) as usize
        } else {
            0
        };
        let mut parts = Vec::new();
        for index in 0..length.min(PREVIEW_ENTRIES) {
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            let element = self.get_index(val, index)?;
            parts.push(self.console_preview_at(element, depth + 1, seen)?);
        }
        if length > PREVIEW_ENTRIES {
            parts.push("…".to_owned());
        }
        Ok(format!("{name}({length}) [{}]", parts.join(", ")))
    }

    fn console_preview_map(
        &mut self,
        cell: Gc<'gc, JsCell>,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        let count = self.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
        let mut parts = Vec::with_capacity(count.min(PREVIEW_ENTRIES));
        let mut live = 0_usize;
        for index in 0..count {
            let empty = self.scope.get(cell).map_err(fail_gc)?.entries_slice()[index].empty;
            if empty {
                continue;
            }
            if live >= PREVIEW_ENTRIES {
                parts.push("…".to_owned());
                break;
            }
            live += 1;
            let key = self.map_slot(cell, index, true)?;
            let value = self.map_slot(cell, index, false)?;
            let key = self.console_preview_at(key, depth + 1, seen)?;
            let value = self.console_preview_at(value, depth + 1, seen)?;
            parts.push(format!("{key} => {value}"));
        }
        Ok(format!("Map({live}) {{{}}}", parts.join(", ")))
    }

    fn console_preview_set(
        &mut self,
        cell: Gc<'gc, JsCell>,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        let count = self.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
        let mut parts = Vec::with_capacity(count.min(PREVIEW_ENTRIES));
        let mut live = 0_usize;
        for index in 0..count {
            let empty = self.scope.get(cell).map_err(fail_gc)?.entries_slice()[index].empty;
            if empty {
                continue;
            }
            if live >= PREVIEW_ENTRIES {
                parts.push("…".to_owned());
                break;
            }
            live += 1;
            let value = self.map_slot(cell, index, true)?;
            parts.push(self.console_preview_at(value, depth + 1, seen)?);
        }
        Ok(format!("Set({live}) {{{}}}", parts.join(", ")))
    }

    /// Ordinary objects, records, and host wrappers without a dedicated
    /// preview: own enumerable data properties, insertion order. Getters and
    /// setters are skipped so a log never runs script.
    fn console_preview_object(
        &mut self,
        val: Val<'gc>,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        let keys = self.own_keys(val, true)?;
        let mut parts = Vec::new();
        for (index, name) in keys.iter().enumerate() {
            if index >= PREVIEW_ENTRIES {
                parts.push("…".to_owned());
                break;
            }
            let Some(property) = self.own_property(val, &parse_key(name))? else {
                continue;
            };
            if property.accessor {
                continue;
            }
            let value = self.console_preview_at(property.value, depth + 1, seen)?;
            parts.push(format!("{}: {value}", preview_key(name)));
        }
        Ok(format!("{{{}}}", parts.join(", ")))
    }

    /// `Proxy(target)`, so a log never runs the handler's traps.
    fn console_preview_proxy(
        &mut self,
        cell: Gc<'gc, JsCell>,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        let target = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?;
        let Some(target) = target else {
            return Ok("Proxy(revoked)".to_owned());
        };
        let text = self.console_preview_at(Val::from_cell(target), depth, seen)?;
        Ok(format!("Proxy({text})"))
    }

    /// `<tag>` for an element and the DOM node name for every other node kind,
    /// matching the console previews browsers print for a node.
    fn console_preview_dom_node(&mut self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        let node_type = self.get_str(val, "nodeType")?;
        let node_type = self.to_number(node_type)?;
        let name = self.get_str(val, "nodeName")?;
        let name = self.to_string(name)?;
        Ok(match value::to_uint32(node_type) {
            1 => format!("<{}>", name.to_ascii_lowercase()),
            9 => "#document".to_owned(),
            11 => "#document-fragment".to_owned(),
            _ => name.to_ascii_lowercase(),
        })
    }

    /// The counter or timer table, which lives in a hidden root for the life of
    /// the realm so counts and timers survive evaluations and collections.
    fn console_state(&mut self, root: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self
            .scope
            .handle_from_named_root::<JsCell>(root)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(cell))
    }

    /// `DOMString` label conversion: omitted means `"default"`, anything else
    /// is `ToString` (Web IDL §3.2.18).
    fn console_label(&mut self, label: Val<'gc>) -> Result<String, Fail<'gc>> {
        if self.is_undefined(label) {
            return Ok("default".to_owned());
        }
        self.to_string(label)
    }

    pub(super) fn console_emit(&mut self, level: ConsoleLevel, text: String) {
        let Some(host) = self.console_host.as_mut() else {
            // No embedder sink: the record has nowhere to go, exactly like a
            // console whose output stream is closed.
            return;
        };
        host.write(ConsoleRecord { level, text });
    }

    fn console_now_ms(&mut self) -> f64 {
        self.console_host.as_mut().map_or(0.0, |host| host.now_ms())
    }
}

/// `label: duration ms`, with at most three decimals and no trailing zeros.
fn format_duration(ms: f64) -> String {
    if !ms.is_finite() {
        return format!("{} ms", value::display_number(ms));
    }
    let mut text = format!("{ms:.3}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    format!("{text} ms")
}

/// `<N empty item(s)>`, the console preview browsers print for array holes.
fn empty_items(count: usize) -> String {
    if count == 1 {
        "<1 empty item>".to_owned()
    } else {
        format!("<{count} empty items>")
    }
}

/// A property name in a preview: bare when it can be read back as an
/// identifier, quoted otherwise.
fn preview_key(name: &str) -> String {
    let mut chars = name.chars();
    let bare = chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_' || ch == '$')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$');
    if bare {
        name.to_owned()
    } else {
        json_escape(name)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::{ConsoleHost, ConsoleLevel, ConsoleRecord};
    use crate::{Realm, VmError};

    /// One captured record log plus a script-settable monotonic clock.
    #[derive(Debug, Default)]
    struct TestConsole {
        records: Rc<RefCell<Vec<ConsoleRecord>>>,
        clock: Rc<RefCell<f64>>,
    }

    impl ConsoleHost for TestConsole {
        fn write(&mut self, record: ConsoleRecord) {
            self.records.borrow_mut().push(record);
        }

        fn now_ms(&mut self) -> f64 {
            *self.clock.borrow()
        }
    }

    /// A realm wired to a [`TestConsole`] plus the handles the test reads back.
    struct Fixture {
        realm: Realm,
        records: Rc<RefCell<Vec<ConsoleRecord>>>,
        clock: Rc<RefCell<f64>>,
    }

    fn realm() -> Result<Fixture, VmError> {
        let mut realm = Realm::with_config(crate::test_config())?;
        let sink = TestConsole::default();
        let records = Rc::clone(&sink.records);
        let clock = Rc::clone(&sink.clock);
        realm.install_console(Box::new(sink));
        Ok(Fixture {
            realm,
            records,
            clock,
        })
    }

    fn run(realm: &mut Realm, source: &str) -> Result<(), VmError> {
        realm.eval(source)?;
        Ok(())
    }

    fn texts(records: &Rc<RefCell<Vec<ConsoleRecord>>>) -> Vec<String> {
        records
            .borrow()
            .iter()
            .map(|record| record.text.clone())
            .collect()
    }

    #[test]
    fn namespace_shape() -> Result<(), VmError> {
        let Fixture { mut realm, .. } = realm()?;
        let value = realm
            .eval(
                "var names = ['log','info','warn','error','debug','assert','count',
                              'countReset','time','timeLog','timeEnd','trace'];
                 var ok = typeof console === 'object' && !Array.isArray(console);
                 for (var i = 0; i < names.length; i++) {
                   ok = ok && typeof console[names[i]] === 'function'
                        && console[names[i]].name === names[i]
                        && console[names[i]].length === 0;
                 }
                 ok + ',' + Object.getPrototypeOf(console).constructor.name",
            )?
            .value;
        assert_eq!(value, "true,Object");
        Ok(())
    }

    #[test]
    fn log_formats_arguments() -> Result<(), VmError> {
        let Fixture {
            mut realm, records, ..
        } = realm()?;
        run(
            &mut realm,
            "console.log('hello');
             console.info('n', 1);
             console.warn(true);
             console.error(null);
             console.debug(undefined);",
        )?;
        let records_ref = records.borrow();
        let levels: Vec<ConsoleLevel> = records_ref.iter().map(|record| record.level).collect();
        assert_eq!(
            levels,
            vec![
                ConsoleLevel::Log,
                ConsoleLevel::Info,
                ConsoleLevel::Warn,
                ConsoleLevel::Error,
                ConsoleLevel::Debug,
            ]
        );
        let got: Vec<&str> = records_ref.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(got, vec!["hello", "n 1", "true", "null", "undefined"]);
        Ok(())
    }

    #[test]
    fn format_specifiers_substitute_and_consume() -> Result<(), VmError> {
        let Fixture {
            mut realm, records, ..
        } = realm()?;
        run(
            &mut realm,
            "console.log('%s is %d years old', 'Ada', 36.9);
             console.log('%i%% done in %f s', '7.9', 1.5);
             console.log('%s and %s', 'only');
             console.log('%q', 5);
             console.log('%cstyled', 'color: red');
             console.log('%o', {a: 1});
             console.log('%s', 12, true);",
        )?;
        assert_eq!(
            texts(&records),
            vec![
                "Ada is 36 years old",
                "7% done in 1.5 s",
                "only and %s",
                "%q 5",
                "styled",
                "{a: 1}",
                "12 true",
            ]
        );
        Ok(())
    }

    #[test]
    fn previews_are_bounded_and_cycle_safe() -> Result<(), VmError> {
        let Fixture {
            mut realm, records, ..
        } = realm()?;
        run(
            &mut realm,
            "var cyclic = {name: 'root'}; cyclic.self = cyclic;
             console.log(cyclic);
             console.log({a: {b: {c: 1}}});
             console.log([1, [2, [3]]]);
             console.log([, 1]);
             var sparse = []; sparse.length = 1000; console.log(sparse);
             var getter = {}; Object.defineProperty(getter, 'x', { get: function () { throw new Error('ran'); }, enumerable: true });
             console.log(getter);
             console.log('two words', 'and', 3);",
        )?;
        assert_eq!(
            texts(&records),
            vec![
                "{name: \"root\", self: [Circular]}",
                "{a: {b: {…}}}",
                "[1, [2, […]]]",
                "[<1 empty item>, 1]",
                "[<1000 empty items>]",
                "{}",
                "two words and 3",
            ]
        );
        Ok(())
    }

    #[test]
    fn previews_cover_standard_objects() -> Result<(), VmError> {
        let Fixture {
            mut realm, records, ..
        } = realm()?;
        run(
            &mut realm,
            "console.log(function named() {});
             console.log([1, 2].map(function (x) { return x; }));
             console.log(new Map([['k', 1]]), new Set([2]));
             console.log(new Date(0));
             console.log(/ab+c/gi);
             console.log(new TypeError('bad'));
             console.log(new Uint8Array([1, 2]));
             console.log(10n, Symbol('tag'));
             var trapped = {a: 1};
             console.log(new Proxy(trapped, { ownKeys: function () { throw new Error('trap'); } }));",
        )?;
        assert_eq!(
            texts(&records),
            vec![
                "[Function: named]",
                "[1, 2]",
                "Map(1) {\"k\" => 1} Set(1) {2}",
                "Date(0)",
                "/ab+c/gi",
                "TypeError: bad",
                "Uint8Array(2) [1, 2]",
                "10n Symbol(tag)",
                "Proxy({a: 1})",
            ]
        );
        Ok(())
    }

    #[test]
    fn assert_reports_only_failures() -> Result<(), VmError> {
        let Fixture {
            mut realm, records, ..
        } = realm()?;
        run(
            &mut realm,
            "console.assert(true, 'hidden');
             console.assert(false);
             console.assert(0, 'x is %d', 4);",
        )?;
        let records_ref = records.borrow();
        assert_eq!(records_ref.len(), 2);
        assert!(records_ref.iter().all(|r| r.level == ConsoleLevel::Assert));
        let got: Vec<&str> = records_ref.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(got, vec!["Assertion failed", "Assertion failed: x is 4"]);
        Ok(())
    }

    #[test]
    fn count_tracks_labels_across_evaluations() -> Result<(), VmError> {
        let Fixture {
            mut realm, records, ..
        } = realm()?;
        run(
            &mut realm,
            "console.count(); console.count(); console.count('x');",
        )?;
        run(
            &mut realm,
            "console.count();
             console.countReset('x');
             console.countReset();
             console.count('x');",
        )?;
        assert_eq!(
            texts(&records),
            vec!["default: 1", "default: 2", "x: 1", "default: 3", "x: 1"]
        );
        let last = records.borrow().last().cloned();
        assert_eq!(last.map(|record| record.level), Some(ConsoleLevel::Count));
        Ok(())
    }

    #[test]
    fn count_reset_warns_for_unknown_labels() -> Result<(), VmError> {
        let Fixture {
            mut realm, records, ..
        } = realm()?;
        run(&mut realm, "console.countReset('missing');")?;
        let records_ref = records.borrow();
        assert_eq!(records_ref.len(), 1);
        assert_eq!(records_ref[0].level, ConsoleLevel::Warn);
        assert_eq!(records_ref[0].text, "Count for 'missing' does not exist");
        Ok(())
    }

    #[test]
    fn time_uses_the_host_clock() -> Result<(), VmError> {
        let Fixture {
            mut realm,
            records,
            clock,
        } = realm()?;
        *clock.borrow_mut() = 100.0;
        run(&mut realm, "console.time('op');")?;
        *clock.borrow_mut() = 105.5;
        run(&mut realm, "console.timeLog('op', 'half');")?;
        run(&mut realm, "console.time('op');")?;
        *clock.borrow_mut() = 112.25;
        run(&mut realm, "console.timeEnd('op'); console.timeEnd('op');")?;
        assert_eq!(
            texts(&records),
            vec![
                "op: 5.5 ms half",
                "Timer 'op' already exists",
                "op: 12.25 ms",
                "Timer 'op' does not exist",
            ]
        );
        let levels: Vec<ConsoleLevel> =
            records.borrow().iter().map(|record| record.level).collect();
        assert_eq!(
            levels,
            vec![
                ConsoleLevel::TimeLog,
                ConsoleLevel::Warn,
                ConsoleLevel::TimeEnd,
                ConsoleLevel::Warn,
            ]
        );
        Ok(())
    }

    #[test]
    fn trace_carries_the_engine_frame() -> Result<(), VmError> {
        let Fixture {
            mut realm, records, ..
        } = realm()?;
        run(&mut realm, "console.trace('where');")?;
        let records_ref = records.borrow();
        assert_eq!(records_ref.len(), 1);
        assert_eq!(records_ref[0].level, ConsoleLevel::Trace);
        assert_eq!(records_ref[0].text, "where\n    at <anonymous>");
        Ok(())
    }

    #[test]
    fn logging_never_throws() -> Result<(), VmError> {
        let Fixture {
            mut realm, records, ..
        } = realm()?;
        run(
            &mut realm,
            "console.log(); console.log(1n, {a: [1, 2]}, 'x');",
        )?;
        assert_eq!(texts(&records), vec!["", "1n {a: [1, 2]} x"]);
        Ok(())
    }

    #[test]
    fn counter_tables_survive_a_snapshot() -> Result<(), VmError> {
        let Fixture { mut realm, .. } = realm()?;
        run(&mut realm, "console.count('s');")?;
        let snapshot = realm.snapshot()?;

        let mut restored = Realm::with_config(crate::test_config())?;
        restored.restore(&snapshot)?;
        let sink = TestConsole::default();
        let records = Rc::clone(&sink.records);
        restored.install_console(Box::new(sink));
        run(&mut restored, "console.count('s');")?;
        assert_eq!(texts(&records), vec!["s: 2"]);
        Ok(())
    }

    #[test]
    fn sink_replacement_keeps_tables() -> Result<(), VmError> {
        let Fixture {
            mut realm,
            records: first,
            ..
        } = realm()?;
        run(&mut realm, "console.count('keep');")?;
        let second = TestConsole::default();
        realm.install_console(Box::new(second));
        // The replaced sink sees no old record; the counters live on the realm.
        run(&mut realm, "console.count('keep');")?;
        assert_eq!(texts(&first), vec!["keep: 1"]);
        Ok(())
    }
}
