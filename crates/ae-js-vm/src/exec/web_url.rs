//! `URL` and `URLSearchParams` inside the interpreter.
//!
//! Spec: WHATWG URL §6.1 (`URL` class) and §6.2 (`URLSearchParams` class),
//! with relative resolution against the embedder-supplied base URL. Parsing,
//! percent-encoding, host serialization, and IDNA are `ae-url`'s; the VM owns
//! the JavaScript objects, brand checks, Web IDL argument conversion, and the
//! live association between a URL and its `searchParams` object.

use ae_gc::Gc;
use ae_url::parser::Url as ParsedUrl;
use ae_url::search_params::UrlSearchParams as Params;

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_URL, KIND_URL_SEARCH_PARAMS};
use crate::native::{URL_BASE_ROOT, URL_PROTO_ROOT, URL_SEARCH_PARAMS_PROTO_ROOT};

/// `URL` interface attribute selected by a native getter or setter.
///
/// Spec: WHATWG URL §6.1 (`URL` interface members). `Origin` and `SearchParams`
/// are getter-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UrlPart {
    /// `href`.
    Href,
    /// `origin`.
    Origin,
    /// `protocol`.
    Protocol,
    /// `username`.
    Username,
    /// `password`.
    Password,
    /// `host`.
    Host,
    /// `hostname`.
    Hostname,
    /// `port`.
    Port,
    /// `pathname`.
    Pathname,
    /// `search`.
    Search,
    /// `searchParams`.
    SearchParams,
    /// `hash`.
    Hash,
}

impl<'gc> Interp<'gc> {
    /// `new URL(url, base)` (WHATWG URL §6.1.1).
    ///
    /// The second argument converts through `ToString` and parses as an
    /// absolute URL; when it is absent the embedder base URL is used, and with
    /// no base a relative input is a parse failure, so the constructor throws
    /// `TypeError`.
    pub(crate) fn url_constructor(
        &mut self,
        input: Val<'gc>,
        base: Val<'gc>,
        arg_count: usize,
        construct: bool,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor URL requires 'new'"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let text = self.to_string(input)?;
        let Some(parsed) = self.url_try_parse(&text, base, arg_count)? else {
            return Err(self.type_error(&format!("Invalid URL: {text}")));
        };
        let url = self.url_allocate(&parsed)?;
        crate::native::apply_new_target(self, url, new_target)
    }

    /// `URL.canParse(url, base)` (WHATWG URL §6.1.2).
    pub(crate) fn url_can_parse(
        &mut self,
        input: Val<'gc>,
        base: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let text = self.to_string(input)?;
        Ok(Val::bool(
            self.url_try_parse(&text, base, arg_count)?.is_some(),
        ))
    }

    /// `URL.parse(url, base)` (WHATWG URL §6.1.2). Returns `null` rather than
    /// throwing when the input (or base) does not parse.
    pub(crate) fn url_parse_static(
        &mut self,
        input: Val<'gc>,
        base: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let text = self.to_string(input)?;
        let Some(parsed) = self.url_try_parse(&text, base, arg_count)? else {
            return Ok(Val::null());
        };
        self.url_allocate(&parsed)
    }

    /// `URL.prototype.toString` (WHATWG URL §6.1.3). `toJSON` returns the same
    /// serialization but is a distinct function object.
    pub(crate) fn url_to_string(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.url_cell(this)?;
        let href = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        self.new_string(&href)
    }

    /// One `URL` attribute getter (§6.1.3).
    pub(crate) fn url_getter(
        &mut self,
        this: Val<'gc>,
        part: UrlPart,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.url_cell(this)?;
        if part == UrlPart::SearchParams {
            return self.url_search_params(cell);
        }
        let url = self.url_parsed(cell)?;
        let text = Self::url_part_string(&url, part)?;
        self.new_string(&text)
    }

    pub(crate) fn url_part_string(url: &ParsedUrl, part: UrlPart) -> Result<String, Fail<'gc>> {
        Ok(match part {
            UrlPart::Href => url.href(),
            UrlPart::Origin => url.origin().serialize(),
            UrlPart::Protocol => url.protocol(),
            UrlPart::Username => url.username().to_owned(),
            UrlPart::Password => url.password().to_owned(),
            UrlPart::Host => url.host(),
            UrlPart::Hostname => url.hostname(),
            UrlPart::Port => url.port_str(),
            UrlPart::Pathname => url.pathname(),
            UrlPart::Search => url.search(),
            UrlPart::Hash => url.hash(),
            UrlPart::SearchParams => {
                return Err(host("URL searchParams is not a string attribute"));
            }
        })
    }

    pub(crate) fn apply_url_part_mutation(
        url: &mut ParsedUrl,
        part: UrlPart,
        text: &str,
    ) -> Result<(), Fail<'gc>> {
        match part {
            UrlPart::Protocol => url.set_protocol(text),
            UrlPart::Username => url.set_username(text),
            UrlPart::Password => url.set_password(text),
            UrlPart::Host => url.set_host(text),
            UrlPart::Hostname => url.set_hostname(text),
            UrlPart::Port => url.set_port(text),
            UrlPart::Pathname => url.set_pathname(text),
            UrlPart::Search => url.set_search(text),
            UrlPart::Hash => url.set_hash(text),
            UrlPart::Href | UrlPart::Origin | UrlPart::SearchParams => {
                return Err(host("URL attribute cannot be mutated as a component"));
            }
        }
        Ok(())
    }

    /// One `URL` attribute setter (§6.1.3).
    ///
    /// `href` re-parses with no base and rejects invalid input; the component
    /// setters follow the URL parser's silent-no-op rules from `ae-url`, and
    /// a successful write re-syncs a live `searchParams` object.
    pub(crate) fn url_setter(
        &mut self,
        this: Val<'gc>,
        part: UrlPart,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.url_cell(this)?;
        let text = self.to_string(value)?;
        let mut url = self.url_parsed(cell)?;
        match part {
            UrlPart::Href => {
                url = ParsedUrl::parse(&text)
                    .map_err(|_| self.type_error(&format!("Invalid URL: {text}")))?;
            }
            UrlPart::Origin | UrlPart::SearchParams => {
                return Err(host("URL getter-only attribute has no setter"));
            }
            _ => Self::apply_url_part_mutation(&mut url, part, &text)?,
        }
        self.url_write_and_sync(cell, &url)
    }

    /// `new URLSearchParams(init)` (WHATWG URL §6.2.1).
    ///
    /// `init` is a string, a record of string values, or a sequence of
    /// two-element sequences, in that precedence order.
    pub(crate) fn url_search_params_constructor(
        &mut self,
        init: Val<'gc>,
        arg_count: usize,
        construct: bool,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor URLSearchParams requires 'new'"));
        }
        let params = if arg_count == 0 || self.is_undefined(init) {
            Params::new()
        } else {
            self.params_from_init(init)?
        };
        let object = self.params_allocate(&params)?;
        crate::native::apply_new_target(self, object, new_target)
    }

    /// `URLSearchParams.prototype.append(name, value)` (§6.2.3).
    pub(crate) fn params_append(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.params_cell(this)?;
        let name = self.to_string(name)?;
        let value = self.to_string(value)?;
        let mut params = self.params_load(cell)?;
        params.append(name, value);
        self.params_store(cell, &params)?;
        Ok(Val::undef())
    }

    /// `URLSearchParams.prototype.delete(name, value)` (§6.2.3).
    pub(crate) fn params_delete(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        value: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.params_cell(this)?;
        let name = self.to_string(name)?;
        let value = self.params_optional_string(value, arg_count)?;
        let mut params = self.params_load(cell)?;
        params.delete(&name, value.as_deref());
        self.params_store(cell, &params)?;
        Ok(Val::undef())
    }

    /// `URLSearchParams.prototype.get(name)` (§6.2.3).
    pub(crate) fn params_get(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.params_cell(this)?;
        let name = self.to_string(name)?;
        let params = self.params_load(cell)?;
        match params.get(&name) {
            Some(value) => self.new_string(value),
            None => Ok(Val::null()),
        }
    }

    /// `URLSearchParams.prototype.getAll(name)` (§6.2.3).
    pub(crate) fn params_get_all(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.params_cell(this)?;
        let name = self.to_string(name)?;
        let params = self.params_load(cell)?;
        let values: Vec<String> = params
            .get_all(&name)
            .iter()
            .map(|v| (*v).to_owned())
            .collect();
        let array = self.new_array()?;
        for (index, value) in values.iter().enumerate() {
            let value = self.new_string(value)?;
            let index = u32::try_from(index).map_err(|_| host("search params index overflow"))?;
            self.create_data_index(array, index, value)?;
        }
        let length = f64::from(
            u32::try_from(values.len()).map_err(|_| host("search params length overflow"))?,
        );
        self.set_length(array, length)?;
        Ok(array)
    }

    /// `URLSearchParams.prototype.has(name, value)` (§6.2.3).
    pub(crate) fn params_has(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        value: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.params_cell(this)?;
        let name = self.to_string(name)?;
        let value = self.params_optional_string(value, arg_count)?;
        let params = self.params_load(cell)?;
        Ok(Val::bool(params.has(&name, value.as_deref())))
    }

    /// `URLSearchParams.prototype.set(name, value)` (§6.2.3).
    pub(crate) fn params_set(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.params_cell(this)?;
        let name = self.to_string(name)?;
        let value = self.to_string(value)?;
        let mut params = self.params_load(cell)?;
        params.set(name, value);
        self.params_store(cell, &params)?;
        Ok(Val::undef())
    }

    /// `URLSearchParams.prototype.sort()` (§6.2.3). The stable sort compares
    /// names as UTF-16 code unit sequences, not UTF-8 bytes.
    pub(crate) fn params_sort(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.params_cell(this)?;
        let params = self.params_load(cell)?;
        let mut pairs: Vec<(String, String)> = params
            .iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        pairs.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        let mut sorted = Params::new();
        for (name, value) in pairs {
            sorted.append(name, value);
        }
        self.params_store(cell, &sorted)?;
        Ok(Val::undef())
    }

    /// `URLSearchParams.prototype.toString()` (§6.2.3).
    pub(crate) fn params_to_string(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.params_cell(this)?;
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        self.new_string(&text)
    }

    /// `URLSearchParams.prototype.forEach(callback, thisArg)` (§6.2.3). The
    /// callback receives `(value, name, params)` and visits a snapshot of the
    /// entry list, so mutations made by the callback are applied to the object
    /// but not visited in the same pass.
    pub(crate) fn params_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.params_cell(this)?;
        if !self.is_callable(callback)? {
            return Err(self.type_error("URLSearchParams forEach callback is not a function"));
        }
        let pairs: Vec<(String, String)> = self
            .params_load(cell)?
            .iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        self.with_native_roots(|vm| {
            let cell_root = vm.root_cell(cell);
            let callback_root = vm.root_native(callback);
            let this_arg_root = vm.root_native(this_arg);
            for (name, value) in pairs {
                let value = vm.new_string(&value)?;
                let name = vm.new_string(&name)?;
                let receiver = Val::from_cell(cell_root.get(vm));
                let _passed = vm.call_value(
                    callback_root.get(vm),
                    this_arg_root.get(vm),
                    &[value, name, receiver],
                    CallMode::Call,
                )?;
            }
            Ok(Val::undef())
        })
    }

    /// `URLSearchParams.prototype.keys/values/entries` and `@@iterator`
    /// (§6.2.3). Iteration runs over a snapshot of the entry list. `0` builds
    /// the values sequence, `1` the names, and `2` the `[name, value]` pairs.
    pub(crate) fn params_iterator(
        &mut self,
        this: Val<'gc>,
        mode: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        const VALUES: u32 = 0;
        const KEYS: u32 = 1;
        const ENTRIES: u32 = 2;
        let cell = self.params_cell(this)?;
        let pairs: Vec<(String, String)> = self
            .params_load(cell)?
            .iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        let array = self.new_array()?;
        for (index, (name, value)) in pairs.iter().enumerate() {
            let item = match mode {
                KEYS => self.new_string(name)?,
                ENTRIES => {
                    let pair = self.new_array()?;
                    let name = self.new_string(name)?;
                    let value = self.new_string(value)?;
                    self.create_data_index(pair, 0, name)?;
                    self.create_data_index(pair, 1, value)?;
                    self.set_length(pair, 2.0)?;
                    pair
                }
                VALUES => self.new_string(value)?,
                _ => return Err(host("unknown search params iterator mode")),
            };
            let index = u32::try_from(index).map_err(|_| host("search params index overflow"))?;
            self.create_data_index(array, index, item)?;
        }
        let length = f64::from(
            u32::try_from(pairs.len()).map_err(|_| host("search params length overflow"))?,
        );
        self.set_length(array, length)?;
        self.make_iterator(array)
    }

    /// `get URLSearchParams.prototype.size` (§6.2.3).
    pub(crate) fn params_size(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.params_cell(this)?;
        let count = self.params_load(cell)?.iter().count();
        Ok(Val::number(count as f64))
    }

    /// Resolves `input` against `base` (§6.1.1). `None` is a parse failure;
    /// only `ToString` conversion of the arguments can still throw.
    fn url_try_parse(
        &mut self,
        input: &str,
        base: Val<'gc>,
        arg_count: usize,
    ) -> Result<Option<ParsedUrl>, Fail<'gc>> {
        let base = if arg_count >= 2 && !self.is_undefined(base) {
            let text = self.to_string(base)?;
            match ParsedUrl::parse(&text) {
                Ok(parsed) => Some(parsed),
                Err(_) => return Ok(None),
            }
        } else {
            self.url_base()?
        };
        Ok(ParsedUrl::parse_with_base(input, base.as_ref()).ok())
    }

    /// The embedder base URL, set through `Realm::set_url_base`.
    fn url_base(&mut self) -> Result<Option<ParsedUrl>, Fail<'gc>> {
        let cell = self
            .scope
            .handle_from_named_root::<JsCell>(URL_BASE_ROOT)
            .map_err(fail_gc)?;
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        if text.is_empty() {
            return Ok(None);
        }
        match ParsedUrl::parse(&text) {
            Ok(parsed) => Ok(Some(parsed)),
            Err(_) => Err(host("the realm base URL does not parse")),
        }
    }

    fn url_allocate(&mut self, parsed: &ParsedUrl) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(URL_PROTO_ROOT)
            .map_err(fail_gc)?;
        let href = parsed.href();
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_URL);
            cell.set_proto(token.field(proto));
            cell.assign_text(&href);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    fn params_allocate(&mut self, params: &Params) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(URL_SEARCH_PARAMS_PROTO_ROOT)
            .map_err(fail_gc)?;
        let text = params.serialize();
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_URL_SEARCH_PARAMS);
            cell.set_proto(token.field(proto));
            cell.assign_text(&text);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// The `URL.searchParams` getter (§6.1.3).
    ///
    /// The pair is `[SameObject]` and live in both directions: the params
    /// object is rooted on the URL cell's `target` edge, mutations write the
    /// serialized list back into the URL's query, and URL writes refresh the
    /// params object's serialization.
    fn url_search_params(&mut self, url: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(params) = self
            .scope
            .read_field(url, |cell| cell.target())
            .map_err(fail_gc)?
        {
            return Ok(Val::from_cell(params));
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(URL_SEARCH_PARAMS_PROTO_ROOT)
            .map_err(fail_gc)?;
        let query = self.url_parsed(url)?.query().unwrap_or_default().to_owned();
        let params = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_URL_SEARCH_PARAMS);
            cell.set_proto(token.field(proto));
            cell.set_text(query);
            cell.set_target(token.field(url));
            cell
        })?;
        self.scope
            .mutate_cell(url, |cell, token| {
                cell.set_target(token.field(params));
            })
            .map_err(fail_gc)?;
        Ok(Val::from_cell(params))
    }

    fn url_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_URL {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn params_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_URL_SEARCH_PARAMS {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn url_parsed(&mut self, cell: Gc<'gc, JsCell>) -> Result<ParsedUrl, Fail<'gc>> {
        let href = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        ParsedUrl::parse(&href).map_err(|_| host("a URL object holds an unparseable serialization"))
    }

    fn params_load(&mut self, cell: Gc<'gc, JsCell>) -> Result<Params, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        Ok(Params::parse(&text))
    }

    fn params_store(&mut self, cell: Gc<'gc, JsCell>, params: &Params) -> Result<(), Fail<'gc>> {
        let text = params.serialize();
        self.scope
            .mutate_cell(cell, |cell, _| cell.assign_text(&text))
            .map_err(fail_gc)?;
        self.params_update_url(cell)
    }

    /// Writes a URL serialization and refreshes the live `searchParams` view.
    fn url_write_and_sync(
        &mut self,
        cell: Gc<'gc, JsCell>,
        url: &ParsedUrl,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let href = url.href();
        let query = url.query().unwrap_or_default().to_owned();
        self.scope
            .mutate_cell(cell, |cell, _| cell.assign_text(&href))
            .map_err(fail_gc)?;
        if let Some(params) = self
            .scope
            .read_field(cell, |cell| cell.target())
            .map_err(fail_gc)?
        {
            self.scope
                .mutate_cell(params, |cell, _| cell.assign_text(&query))
                .map_err(fail_gc)?;
        }
        Ok(Val::undef())
    }

    /// Mirrors a `URLSearchParams` mutation into its associated URL's query
    /// (§6.2.3, "update").
    fn params_update_url(&mut self, params: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        let Some(url) = self
            .scope
            .read_field(params, |cell| cell.target())
            .map_err(fail_gc)?
        else {
            return Ok(());
        };
        if self.kind(url)? != KIND_URL {
            return Ok(());
        }
        let text = self.scope.get(params).map_err(fail_gc)?.text().to_owned();
        let mut parsed = self.url_parsed(url)?;
        parsed.set_search(&text);
        let href = parsed.href();
        self.scope
            .mutate_cell(url, |cell, _| cell.assign_text(&href))
            .map_err(fail_gc)
    }

    /// Web IDL `sequence<sequence<USVString>>` | `record<USVString, USVString>`
    /// conversion for the `URLSearchParams` constructor (§6.2.1).
    fn params_from_init(&mut self, init: Val<'gc>) -> Result<Params, Fail<'gc>> {
        if self.is_object(init)? {
            let iterator = self.get(init, PKey::Sym(crate::native::SYM_ITERATOR), init)?;
            if !self.is_nullish(iterator) {
                return self.params_from_iterable(init);
            }
            let mut params = Params::new();
            for name in self.own_keys(init, true)? {
                let value = self.get(init, PKey::Str(name.as_str().into()), init)?;
                let value = self.to_string(value)?;
                params.append(name, value);
            }
            return Ok(params);
        }
        let text = self.to_string(init)?;
        Ok(Params::parse(&text))
    }

    fn params_from_iterable(&mut self, init: Val<'gc>) -> Result<Params, Fail<'gc>> {
        let iter = self.get_iterator(init)?;
        let next = self.iter_next_method(iter)?;
        let mut params = Params::new();
        loop {
            let step = match self.iter_step_with(iter, next) {
                Ok(None) => return Ok(params),
                Ok(Some(step)) => step,
                Err(fail) => {
                    let _ = self.iter_close(iter);
                    return Err(fail);
                }
            };
            if !self.is_object(step)? {
                let _ = self.iter_close(iter);
                return Err(self.type_error("Iterator value is not an entry object"));
            }
            let name = match self.get_index(step, 0) {
                Ok(name) => name,
                Err(fail) => {
                    let _ = self.iter_close(iter);
                    return Err(fail);
                }
            };
            if self.is_undefined(name) {
                let _ = self.iter_close(iter);
                return Err(self.type_error("URLSearchParams entry has no name"));
            }
            let value = match self.get_index(step, 1) {
                Ok(value) => value,
                Err(fail) => {
                    let _ = self.iter_close(iter);
                    return Err(fail);
                }
            };
            if self.is_undefined(value) {
                let _ = self.iter_close(iter);
                return Err(self.type_error("URLSearchParams entry has no value"));
            }
            let name = match self.to_string(name) {
                Ok(name) => name,
                Err(fail) => {
                    let _ = self.iter_close(iter);
                    return Err(fail);
                }
            };
            let value = match self.to_string(value) {
                Ok(value) => value,
                Err(fail) => {
                    let _ = self.iter_close(iter);
                    return Err(fail);
                }
            };
            params.append(name, value);
        }
    }

    fn params_optional_string(
        &mut self,
        value: Val<'gc>,
        arg_count: usize,
    ) -> Result<Option<String>, Fail<'gc>> {
        if arg_count < 2 || self.is_undefined(value) {
            return Ok(None);
        }
        Ok(Some(self.to_string(value)?))
    }
}

#[cfg(test)]
mod tests {
    use crate::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    fn assert_eval(realm: &mut Realm, source: &str, expected: &str) -> Result<(), VmError> {
        assert_eq!(eval(realm, source)?, expected, "{source}");
        Ok(())
    }

    #[test]
    fn url_constructor_parses_and_serializes_components() -> Result<(), VmError> {
        let mut realm = realm()?;
        for (source, expected) in [
            (
                "new URL('https://EXAMPLE.com:443/a/../b?x=1#f').href",
                "https://example.com/b?x=1#f",
            ),
            ("new URL('https://example.com/b?x=1#f').protocol", "https:"),
            (
                "new URL('https://user:pass@example.com:8080/p').username",
                "user",
            ),
            (
                "new URL('https://user:pass@example.com:8080/p').password",
                "pass",
            ),
            (
                "new URL('https://user:pass@example.com:8080/p').host",
                "example.com:8080",
            ),
            (
                "new URL('https://user:pass@example.com:8080/p').hostname",
                "example.com",
            ),
            (
                "new URL('https://user:pass@example.com:8080/p').port",
                "8080",
            ),
            ("new URL('https://example.com/b?x=1#f').pathname", "/b"),
            ("new URL('https://example.com/b?x=1#f').search", "?x=1"),
            ("new URL('https://example.com/b?x=1#f').hash", "#f"),
            (
                "new URL('https://example.com/b?x=1#f').origin",
                "https://example.com",
            ),
            ("new URL('ftp://example.com/x').origin", "ftp://example.com"),
            ("new URL('data:text/plain,hi').origin", "null"),
            (
                "new URL('https://example.com/b').toString()",
                "https://example.com/b",
            ),
            ("URL.prototype.toString === URL.prototype.toJSON", "false"),
            (
                "var t = new URL('https://example.com/b'); t.toJSON() === t.href",
                "true",
            ),
            (
                "typeof URL.canParse === 'function' && typeof URL.parse === 'function'",
                "true",
            ),
            (
                "URL.length + ',' + URL.canParse.length + ',' + URL.parse.length",
                "1,1,1",
            ),
            (
                "URLSearchParams.length + ',' + URLSearchParams.prototype.delete.length",
                "0,1",
            ),
            (
                "typeof Object.getOwnPropertyDescriptor(URL.prototype, 'href').set",
                "function",
            ),
            (
                "Object.getOwnPropertyDescriptor(URL.prototype, 'origin').set",
                "undefined",
            ),
        ] {
            assert_eval(&mut realm, source, expected)?;
        }
        assert_eval(
            &mut realm,
            "new URL('https://example.com').searchParams instanceof URLSearchParams",
            "true",
        )?;
        Ok(())
    }

    #[test]
    fn url_constructor_requires_arguments_and_rejects_bad_input() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eval(
            &mut realm,
            "try { new URL(); } catch (e) { e instanceof TypeError }",
            "true",
        )?;
        assert_eval(
            &mut realm,
            "try { URL(); } catch (e) { e instanceof TypeError }",
            "true",
        )?;
        assert_eval(
            &mut realm,
            "try { new URL('not a url'); } catch (e) { e instanceof TypeError }",
            "true",
        )?;
        assert_eval(&mut realm, "URL.canParse('not a url')", "false")?;
        assert_eval(&mut realm, "URL.canParse('https://example.com')", "true")?;
        assert_eval(&mut realm, "URL.parse('not a url')", "null")?;
        assert_eval(
            &mut realm,
            "URL.parse('https://example.com/x').pathname",
            "/x",
        )?;
        assert_eval(&mut realm, "typeof URL.parse('nope')", "object")?;
        Ok(())
    }

    #[test]
    fn relative_urls_resolve_against_the_realm_base() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eval(
            &mut realm,
            "try { new URL('/x'); } catch (e) { e instanceof TypeError }",
            "true",
        )?;
        assert_eval(&mut realm, "URL.canParse('/x')", "false")?;
        realm.set_url_base("https://example.com/dir/page?q=1")?;
        assert_eval(&mut realm, "new URL('/x').href", "https://example.com/x")?;
        assert_eval(&mut realm, "new URL('y').href", "https://example.com/dir/y")?;
        assert_eval(
            &mut realm,
            "new URL('?z=2').href",
            "https://example.com/dir/page?z=2",
        )?;
        assert_eval(
            &mut realm,
            "new URL('#f').href",
            "https://example.com/dir/page?q=1#f",
        )?;
        assert_eval(
            &mut realm,
            "new URL('/x', 'https://other.test/a/b').href",
            "https://other.test/x",
        )?;
        assert_eval(&mut realm, "URL.parse('/x').origin", "https://example.com")?;
        realm.set_url_base("")?;
        assert_eval(&mut realm, "URL.canParse('/x')", "false")?;
        assert!(realm.set_url_base("not a url").is_err());
        Ok(())
    }

    #[test]
    fn url_setters_rewrite_the_serialization() -> Result<(), VmError> {
        let mut realm = realm()?;
        let _ = eval(
            &mut realm,
            "var u = new URL('https://user:pass@example.com:8080/a/b?x=1#f');",
        )?;
        for (source, expected) in [
            (
                "u.href = 'https://example.org/p'; u.href",
                "https://example.org/p",
            ),
            ("u.protocol = 'http'; u.protocol", "http:"),
            ("u.username = 'me'; u.username", "me"),
            ("u.password = 'secret'; u.password", "secret"),
            ("u.host = 'example.net:81'; u.host", "example.net:81"),
            ("u.hostname = 'example.edu'; u.hostname", "example.edu"),
            ("u.port = '8443'; u.port", "8443"),
            ("u.pathname = '/one/two'; u.pathname", "/one/two"),
            ("u.search = '?a=1&b=2'; u.search", "?a=1&b=2"),
            ("u.hash = '#top'; u.hash", "#top"),
            ("u.search = ''; u.search", ""),
            ("u.hash = ''; u.hash", ""),
        ] {
            assert_eval(&mut realm, source, expected)?;
        }
        assert_eval(
            &mut realm,
            "try { u.href = '::::'; } catch (e) { e instanceof TypeError && u.protocol === 'http:' }",
            "true",
        )?;
        Ok(())
    }

    #[test]
    fn search_params_is_same_object_and_stays_live() -> Result<(), VmError> {
        let mut realm = realm()?;
        for (source, expected) in [
            (
                "var u = new URL('https://example.com/?a=1&b=2'); u.searchParams === u.searchParams",
                "true",
            ),
            ("u.searchParams.get('a')", "1"),
            ("u.searchParams.constructor === URLSearchParams", "true"),
            ("u.searchParams.append('c', '3'); u.search", "?a=1&b=2&c=3"),
            (
                "u.searchParams.set('a', '9'); u.href",
                "https://example.com/?a=9&b=2&c=3",
            ),
            (
                "u.searchParams.delete('b'); u.searchParams.toString()",
                "a=9&c=3",
            ),
            ("u.search = '?z=26'; u.searchParams.get('z')", "26"),
            (
                "u.href = 'https://example.com/?q=new'; u.searchParams.get('q')",
                "new",
            ),
            ("u.searchParams.delete('q'); u.href", "https://example.com/"),
            ("u.searchParams.size", "0"),
        ] {
            assert_eval(&mut realm, source, expected)?;
        }
        Ok(())
    }

    #[test]
    fn search_params_construct_from_string_record_and_sequence() -> Result<(), VmError> {
        let mut realm = realm()?;
        for (source, expected) in [
            ("new URLSearchParams('a=1&b=2').toString()", "a=1&b=2"),
            ("new URLSearchParams('?a=1').get('a')", "1"),
            (
                "new URLSearchParams({ a: '1', b: '2' }).toString()",
                "a=1&b=2",
            ),
            (
                "new URLSearchParams([['a', '1'], ['a', '2']]).getAll('a').join(',')",
                "1,2",
            ),
            ("new URLSearchParams().toString()", ""),
            ("new URLSearchParams(undefined).toString()", ""),
            ("String(new URLSearchParams('a=1+2&b=%26'))", "a=1+2&b=%26"),
            ("new URLSearchParams('a=1+2').get('a')", "1 2"),
            ("new URLSearchParams('b=%26').get('b')", "&"),
            ("new URLSearchParams('a=1').has('a')", "true"),
            ("new URLSearchParams('a=1').has('a', '1')", "true"),
            ("new URLSearchParams('a=1').has('a', '2')", "false"),
            ("new URLSearchParams('a=1&a=2').has('a', '2')", "true"),
            ("new URLSearchParams('a=1&a=2').delete('a'); 'ok'", "ok"),
        ] {
            assert_eval(&mut realm, source, expected)?;
        }
        assert_eval(
            &mut realm,
            "var p = new URLSearchParams('a=1&a=2'); p.delete('a', '2'); p.toString()",
            "a=1",
        )?;
        assert_eval(
            &mut realm,
            "var p = new URLSearchParams('a=1'); p.delete('a', '2'); p.toString()",
            "a=1",
        )?;
        assert_eval(
            &mut realm,
            "try { new URLSearchParams([['only']]); } catch (e) { e instanceof TypeError }",
            "true",
        )?;
        assert_eval(
            &mut realm,
            "try { URLSearchParams(); } catch (e) { e instanceof TypeError }",
            "true",
        )?;
        Ok(())
    }

    #[test]
    fn search_params_sort_iteration_and_for_each() -> Result<(), VmError> {
        let mut realm = realm()?;
        let _ = eval(&mut realm, "var p = new URLSearchParams('b=2&a=1&c=3');")?;
        for (source, expected) in [
            ("p.sort(); p.toString()", "a=1&b=2&c=3"),
            ("[...p.keys()].join(',')", "a,b,c"),
            ("[...p.values()].join(',')", "1,2,3"),
            (
                "[...p].map(pair => pair.join('=')).join('&')",
                "a=1&b=2&c=3",
            ),
            ("p[Symbol.iterator] === p.entries", "true"),
            ("p.size", "3"),
            ("[...new URLSearchParams('a=1&b=2').entries()][1][0]", "b"),
        ] {
            assert_eval(&mut realm, source, expected)?;
        }
        let _ = eval(
            &mut realm,
            "var seen = []; p.forEach(function (value, name, owner) {
                 seen.push(name + '=' + value + ':' + (owner === p));
             });",
        )?;
        assert_eval(&mut realm, "seen.join('|')", "a=1:true|b=2:true|c=3:true")?;
        assert_eval(
            &mut realm,
            "try { p.forEach(1); } catch (e) { e instanceof TypeError }",
            "true",
        )?;
        assert_eval(
            &mut realm,
            "var q = new URLSearchParams('b=1&a=2&a=1'); q.sort(); q.toString()",
            "a=2&a=1&b=1",
        )?;
        Ok(())
    }

    #[test]
    fn url_objects_survive_snapshot_and_minor_gc() -> Result<(), VmError> {
        let mut realm = realm()?;
        let _ = eval(
            &mut realm,
            "var u = new URL('https://example.com/a?b=1'); var p = u.searchParams;",
        )?;
        assert_eval(
            &mut realm,
            "Object.prototype.toString.call(u)",
            "[object URL]",
        )?;
        assert_eval(
            &mut realm,
            "Object.prototype.toString.call(p)",
            "[object URLSearchParams]",
        )?;
        let saved = realm.snapshot()?;
        let _ = eval(&mut realm, "u.href = 'https://other.test/z';")?;
        realm.restore(&saved)?;
        assert_eval(&mut realm, "u.href", "https://example.com/a?b=1")?;
        assert_eval(&mut realm, "p === u.searchParams", "true")?;
        assert_eval(&mut realm, "p.get('b')", "1")?;
        realm.collect_minor()?;
        assert_eval(&mut realm, "u.searchParams.get('b')", "1")?;
        assert_eval(&mut realm, "u.searchParams === p", "true")?;
        Ok(())
    }

    #[test]
    fn url_members_reject_incompatible_receivers() -> Result<(), VmError> {
        let mut realm = realm()?;
        for source in [
            "(() => { try { Object.getOwnPropertyDescriptor(URL.prototype, 'origin').get.call({}); } catch (e) { return e instanceof TypeError; } return false; })()",
            "(() => { try { URL.prototype.toString.call({}); } catch (e) { return e instanceof TypeError; } return false; })()",
            "(() => { try { URLSearchParams.prototype.get.call({}, 'a'); } catch (e) { return e instanceof TypeError; } return false; })()",
        ] {
            let value = eval(&mut realm, source)?;
            assert_eq!(value, "true", "{source}");
        }
        Ok(())
    }
}
