use super::*;

pub(super) fn json_parse<'gc>(
    vm: &mut Interp<'gc>,
    text: Val<'gc>,
    reviver: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let text = vm.to_string(text)?;
    let (parsed, mut spans, (start, end)) = parse_json(vm, &text)?;
    if vm.is_callable(reviver)? {
        // §25.5.1 step 8-10: the root internalizes through a fresh wrapper
        // object under the empty key, exactly like nested properties.
        let holder = vm.new_object()?;
        vm.create_data_property_or_throw(holder, &PKey::Str(String::new().into()), parsed)?;
        // The root value's source slice keys under the synthetic holder.
        if let Some(cell) = holder.cell() {
            spans.insert(
                (cell.compressed().raw(), String::new()),
                (text[start..end].to_owned(), parsed.raw_bits()),
            );
        }
        return vm.json_internalize(holder, "", reviver, &spans);
    }
    Ok(parsed)
}

pub(super) fn json_stringify<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    replacer: Val<'gc>,
    space: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let gap = json_gap(vm, space)?;
    let replacer = if vm.is_undefined(replacer) || vm.is_null(replacer) {
        Val::undef()
    } else {
        replacer
    };
    match vm.json_stringify_full(value, &gap, replacer)? {
        Some(text) => vm.new_string(&text),
        None => Ok(Val::undef()),
    }
}

fn json_gap<'gc>(vm: &mut Interp<'gc>, space: Val<'gc>) -> Result<String, Fail<'gc>> {
    vm.json_gap(space)
}

struct Json<'a> {
    text: &'a str,
    index: usize,
    spans: JsonSpans,
}

/// `JSON.rawJSON` (proposal-json-parse-with-source): the input converts
/// through `ToString` — symbols therefore throw `TypeError` — and the text
/// must be nonempty, free of edge whitespace, and parse as a complete JSON
/// document. The result is a null-prototype object branded so `stringify`
/// emits the raw text verbatim.
pub(super) fn json_raw_json<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let text = vm.to_string(value)?;
    let bytes = text.as_bytes();
    if bytes.is_empty()
        || matches!(bytes[0], b' ' | b'\t' | b'\n' | b'\r')
        || matches!(bytes[bytes.len() - 1], b' ' | b'\t' | b'\n' | b'\r')
    {
        return Err(vm.syntax_error("raw JSON text is empty or has edge whitespace"));
    }
    if parse_json(vm, &text).is_err() {
        return Err(vm.syntax_error("raw JSON text is not valid JSON"));
    }
    let out = vm.new_object()?;
    vm.set_prototype(out, Val::null(), true)?;
    let text_val = vm.new_string(&text)?;
    vm.create_data_property_or_throw(out, &PKey::Str("rawJSON".into()), text_val)?;
    vm.mutate_raw_json_brand(out, true)?;
    let _ = vm.set_integrity_level(out, true)?;
    Ok(out)
}

/// `JSON.isRawJSON` — the internal brand check.
pub(super) fn json_is_raw_json<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let branded = vm.has_raw_json_brand(value)?;
    Ok(Val::bool(branded))
}

/// The side table reviver contexts read their `source` property from: keyed
/// by the holder cell identity plus the member key exactly as the internalize
/// walk names them, carrying the verbatim source slice of each parsed child.
type JsonSpans = std::collections::HashMap<(u32, String), (String, u64)>;

/// `ParseJSONModule`'s grammar check. The value itself is built by [`parse_json`].
pub(crate) fn json_source_is_valid(text: &str) -> bool {
    let mut parser = Json {
        text,
        index: 0,
        spans: std::collections::HashMap::new(),
    };
    parser.skip();
    if !parser.accept_value() {
        return false;
    }
    parser.skip();
    parser.index == text.len()
}

/// `JSON.parse` of a module source, without a reviver.
pub(crate) fn parse_json_value<'gc>(
    vm: &mut Interp<'gc>,
    text: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    Ok(parse_json(vm, text)?.0)
}

fn parse_json<'gc>(
    vm: &mut Interp<'gc>,
    text: &str,
) -> Result<(Val<'gc>, JsonSpans, (usize, usize)), Fail<'gc>> {
    let mut parser = Json {
        text,
        index: 0,
        spans: std::collections::HashMap::new(),
    };
    parser.skip();
    let (value, start, end) = parser.value(vm)?;
    parser.skip();
    if parser.index != parser.text.len() {
        return Err(vm.syntax_error("JSON parse error"));
    }
    Ok((value, parser.spans, (start, end)))
}

impl Json<'_> {
    fn skip(&mut self) {
        // JSON whitespace is exactly space, tab, line feed, and carriage
        // return (RFC 8259 §2) — the broader Unicode class must not skip
        // form feeds or non-breaking spaces into acceptance.
        while let Some(ch) = self.peek() {
            if matches!(ch, ' ' | '\t' | '\n' | '\r') {
                self.bump();
            } else {
                break;
            }
        }
    }
    fn peek(&self) -> Option<char> {
        self.text[self.index..].chars().next()
    }
    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.index += ch.len_utf8();
        Some(ch)
    }
    fn accept_value(&mut self) -> bool {
        if ae_base::stack::exhausted() {
            return false;
        }
        self.skip();
        match self.peek() {
            Some('n') => self.accept_word("null"),
            Some('t') => self.accept_word("true"),
            Some('f') => self.accept_word("false"),
            Some('"') => self.string().is_ok(),
            Some('[') => self.accept_array(),
            Some('{') => self.accept_object(),
            Some('-' | '0'..='9') => self.number().is_ok(),
            _ => false,
        }
    }

    fn accept_word(&mut self, word: &str) -> bool {
        if self.text[self.index..].starts_with(word) {
            self.index += word.len();
            true
        } else {
            false
        }
    }

    fn accept_array(&mut self) -> bool {
        self.bump();
        self.skip();
        if self.peek() == Some(']') {
            self.bump();
            return true;
        }
        loop {
            if !self.accept_value() {
                return false;
            }
            self.skip();
            match self.bump() {
                Some(',') => {}
                Some(']') => return true,
                _ => return false,
            }
        }
    }

    fn accept_object(&mut self) -> bool {
        self.bump();
        self.skip();
        if self.peek() == Some('}') {
            self.bump();
            return true;
        }
        loop {
            self.skip();
            if self.peek() != Some('"') || self.string().is_err() {
                return false;
            }
            self.skip();
            if self.bump() != Some(':') || !self.accept_value() {
                return false;
            }
            self.skip();
            match self.bump() {
                Some(',') => {}
                Some('}') => return true,
                _ => return false,
            }
        }
    }

    fn value<'gc>(&mut self, vm: &mut Interp<'gc>) -> Result<(Val<'gc>, usize, usize), Fail<'gc>> {
        vm.check_stack()?;
        self.skip();
        let start = self.index;
        let value = match self.peek() {
            Some('n') => self.literal(vm, "null", Val::null()),
            Some('t') => self.literal(vm, "true", Val::bool(true)),
            Some('f') => self.literal(vm, "false", Val::bool(false)),
            Some('"') => {
                let text = match self.string() {
                    Ok(text) => text,
                    Err(message) => return Err(vm.syntax_error(message)),
                };
                vm.new_string(&text)
            }
            Some('[') => self.array(vm),
            Some('{') => self.object(vm),
            Some('-' | '0'..='9') => {
                Ok(Val::number(self.number().map_err(|m| vm.syntax_error(m))?))
            }
            _ => Err(vm.syntax_error("JSON parse error")),
        }?;
        Ok((value, start, self.index))
    }
    fn literal<'gc>(
        &mut self,
        vm: &mut Interp<'gc>,
        word: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.text[self.index..].starts_with(word) {
            self.index += word.len();
            Ok(value)
        } else {
            Err(vm.syntax_error("JSON parse error"))
        }
    }
    fn array<'gc>(&mut self, vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.bump();
        let array = vm.new_array()?;
        self.skip();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(array);
        }
        let mut index = 0u32;
        loop {
            let (value, start, end) = self.value(vm)?;
            if let Some(cell) = array.cell() {
                self.spans.insert(
                    (cell.compressed().raw(), index.to_string()),
                    (self.text[start..end].to_owned(), value.raw_bits()),
                );
            }
            vm.create_data_index(array, index, value)?;
            index = index.saturating_add(1);
            self.skip();
            match self.bump() {
                Some(',') => {}
                Some(']') => return Ok(array),
                _ => return Err(vm.syntax_error("JSON parse error")),
            }
        }
    }
    fn object<'gc>(&mut self, vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.bump();
        let obj = vm.new_object()?;
        self.skip();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(obj);
        }
        loop {
            self.skip();
            if self.peek() != Some('"') {
                return Err(vm.syntax_error("JSON parse error"));
            }
            let key = self.string().map_err(|m| vm.syntax_error(m))?;
            self.skip();
            if self.bump() != Some(':') {
                return Err(vm.syntax_error("JSON parse error"));
            }
            let (value, start, end) = self.value(vm)?;
            if let Some(cell) = obj.cell() {
                self.spans.insert(
                    (cell.compressed().raw(), key.clone()),
                    (self.text[start..end].to_owned(), value.raw_bits()),
                );
            }
            vm.create_data_str(obj, &key, value)?;
            self.skip();
            match self.bump() {
                Some(',') => {}
                Some('}') => return Ok(obj),
                _ => return Err(vm.syntax_error("JSON parse error")),
            }
        }
    }
    fn number(&mut self) -> Result<f64, &'static str> {
        let start = self.index;
        if self.peek() == Some('-') {
            self.bump();
        }
        match self.peek() {
            Some('0') => {
                self.bump();
            }
            Some('1'..='9') => {
                while matches!(self.peek(), Some('0'..='9')) {
                    self.bump();
                }
            }
            _ => return Err("JSON parse error"),
        }
        if self.peek() == Some('.') {
            self.bump();
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err("JSON parse error");
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err("JSON parse error");
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        }
        self.text[start..self.index]
            .parse()
            .map_err(|_| "JSON parse error")
    }
    fn string(&mut self) -> Result<String, &'static str> {
        if self.bump() != Some('"') {
            return Err("JSON parse error");
        }
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('"') => return Ok(out),
                Some('\\') => match self.bump() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('b') => out.push('\u{0008}'),
                    Some('f') => out.push('\u{000C}'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('u') => {
                        let rest = &self.text.as_bytes()[self.index..];
                        let n = hex4(rest, 0).ok_or("JSON parse error")?;
                        self.index += 4;
                        out.push(char::from_u32(n).unwrap_or('\u{FFFD}'));
                    }
                    _ => return Err("JSON parse error"),
                },
                Some(ch) if u32::from(ch) >= 0x20 => out.push(ch),
                _ => return Err("JSON parse error"),
            }
        }
    }
}
