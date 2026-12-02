//! HTML form input types and the microsyntaxes used by form validation.
//!
//! Spec: WHATWG HTML §4.10.5.1 (states of the `type` attribute),
//! §4.10.5.3.1, §4.10.5.3.4–§4.10.5.3.8 (common input attributes),
//! and §2.3 (common microsyntaxes). These functions are pure HTML algorithms;
//! element state, events, and constraint-validation side effects live in `ae-dom`.

/// The state of an `input` element's `type` attribute.
///
/// Spec: WHATWG HTML §4.10.5.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputType {
    /// `type=hidden`.
    Hidden,
    /// `type=text`.
    Text,
    /// `type=search`.
    Search,
    /// `type=tel`.
    Tel,
    /// `type=url`.
    Url,
    /// `type=email`.
    Email,
    /// `type=password`.
    Password,
    /// `type=date`.
    Date,
    /// `type=month`.
    Month,
    /// `type=week`.
    Week,
    /// `type=time`.
    Time,
    /// `type=datetime-local`.
    LocalDateTime,
    /// `type=number`.
    Number,
    /// `type=range`.
    Range,
    /// `type=color`.
    Color,
    /// `type=checkbox`.
    Checkbox,
    /// `type=radio`.
    Radio,
    /// `type=file`.
    File,
    /// `type=submit`.
    Submit,
    /// `type=image`.
    Image,
    /// `type=reset`.
    Reset,
    /// `type=button`.
    Button,
}

/// The mode of an `input` element's `value` IDL attribute.
///
/// Spec: WHATWG HTML §4.10.5.1 and §4.10.5.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputValueMode {
    /// Mode `default`.
    Default,
    /// Mode `default/on`.
    DefaultOn,
    /// Mode `value`.
    Value,
    /// Mode `filename`.
    Filename,
}

impl InputType {
    /// Resolves the content attribute keyword, including the missing and invalid
    /// value defaults.
    ///
    /// Spec: WHATWG HTML §4.10.5.1. Keywords are ASCII case-insensitive; both
    /// defaults are the Text state.
    #[must_use]
    pub fn from_attribute(value: Option<&str>) -> Self {
        let Some(value) = value else {
            return Self::Text;
        };
        for byte in value.bytes() {
            if byte == 0 {
                return Self::Text;
            }
        }
        match value {
            value if value.eq_ignore_ascii_case("hidden") => Self::Hidden,
            value if value.eq_ignore_ascii_case("text") => Self::Text,
            value if value.eq_ignore_ascii_case("search") => Self::Search,
            value if value.eq_ignore_ascii_case("tel") => Self::Tel,
            value if value.eq_ignore_ascii_case("url") => Self::Url,
            value if value.eq_ignore_ascii_case("email") => Self::Email,
            value if value.eq_ignore_ascii_case("password") => Self::Password,
            value if value.eq_ignore_ascii_case("date") => Self::Date,
            value if value.eq_ignore_ascii_case("month") => Self::Month,
            value if value.eq_ignore_ascii_case("week") => Self::Week,
            value if value.eq_ignore_ascii_case("time") => Self::Time,
            value if value.eq_ignore_ascii_case("datetime-local") => Self::LocalDateTime,
            value if value.eq_ignore_ascii_case("number") => Self::Number,
            value if value.eq_ignore_ascii_case("range") => Self::Range,
            value if value.eq_ignore_ascii_case("color") => Self::Color,
            value if value.eq_ignore_ascii_case("checkbox") => Self::Checkbox,
            value if value.eq_ignore_ascii_case("radio") => Self::Radio,
            value if value.eq_ignore_ascii_case("file") => Self::File,
            value if value.eq_ignore_ascii_case("submit") => Self::Submit,
            value if value.eq_ignore_ascii_case("image") => Self::Image,
            value if value.eq_ignore_ascii_case("reset") => Self::Reset,
            value if value.eq_ignore_ascii_case("button") => Self::Button,
            _ => Self::Text,
        }
    }

    /// The `value` IDL mode for this state.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.1–§4.10.5.1.21.
    #[must_use]
    pub const fn value_mode(self) -> InputValueMode {
        match self {
            Self::Hidden | Self::Submit | Self::Image | Self::Reset | Self::Button => {
                InputValueMode::Default
            }
            Self::Checkbox | Self::Radio => InputValueMode::DefaultOn,
            Self::File => InputValueMode::Filename,
            Self::Text
            | Self::Search
            | Self::Tel
            | Self::Url
            | Self::Email
            | Self::Password
            | Self::Date
            | Self::Month
            | Self::Week
            | Self::Time
            | Self::LocalDateTime
            | Self::Number
            | Self::Range
            | Self::Color => InputValueMode::Value,
        }
    }

    /// Whether `required` applies in this input state.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.1–§4.10.5.1.21 applicability tables.
    #[must_use]
    pub const fn applies_required(self) -> bool {
        matches!(
            self,
            Self::Text
                | Self::Search
                | Self::Tel
                | Self::Url
                | Self::Email
                | Self::Password
                | Self::Date
                | Self::Month
                | Self::Week
                | Self::Time
                | Self::LocalDateTime
                | Self::Number
                | Self::Checkbox
                | Self::Radio
                | Self::File
        )
    }

    /// Whether the state uses text length constraints (`maxlength`/`minlength`).
    ///
    /// Spec: WHATWG HTML §4.10.5.1.2–§4.10.5.1.6.
    #[must_use]
    pub const fn applies_length_constraints(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Search | Self::Tel | Self::Url | Self::Email | Self::Password
        )
    }

    /// Whether `pattern` applies in this input state.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.2–§4.10.5.1.6.
    #[must_use]
    pub const fn applies_pattern(self) -> bool {
        self.applies_length_constraints()
    }

    /// Whether `multiple` applies in this input state.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.5 and §4.10.5.1.17.
    #[must_use]
    pub const fn applies_multiple(self) -> bool {
        matches!(self, Self::Email | Self::File)
    }

    /// Whether `min`, `max`, and `step` apply in this input state.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.7–§4.10.5.1.13.
    #[must_use]
    pub const fn applies_range_constraints(self) -> bool {
        matches!(
            self,
            Self::Date
                | Self::Month
                | Self::Week
                | Self::Time
                | Self::LocalDateTime
                | Self::Number
                | Self::Range
        )
    }

    /// Whether the input state is explicitly barred from constraint validation.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.1, §4.10.5.1.20, and §4.10.5.1.21.
    #[must_use]
    pub const fn barred_from_constraint_validation(self) -> bool {
        matches!(self, Self::Hidden | Self::Reset | Self::Button)
    }

    /// Whether this input state has a periodic domain.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.10 and §4.10.5.3.7.
    #[must_use]
    pub const fn has_periodic_domain(self) -> bool {
        matches!(self, Self::Time)
    }

    /// The input state's step scale factor.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.7–§4.10.5.1.13.
    #[must_use]
    pub const fn step_scale_factor(self) -> f64 {
        match self {
            Self::Date => 86_400_000.0,
            Self::Week => 604_800_000.0,
            Self::Time | Self::LocalDateTime => 1_000.0,
            _ => 1.0,
        }
    }

    /// The input state's default step, before applying the scale factor.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.7–§4.10.5.1.13.
    #[must_use]
    pub const fn default_step(self) -> f64 {
        match self {
            Self::Time | Self::LocalDateTime => 60.0,
            _ => 1.0,
        }
    }

    /// The input state's default step base, when one is defined.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.9.
    #[must_use]
    pub const fn default_step_base(self) -> Option<f64> {
        match self {
            Self::Week => Some(-259_200_000.0),
            _ => None,
        }
    }

    /// The input state's default minimum, when one is defined.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.13.
    #[must_use]
    pub const fn default_minimum(self) -> Option<f64> {
        match self {
            Self::Range => Some(0.0),
            _ => None,
        }
    }

    /// The input state's default maximum, when one is defined.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.13.
    #[must_use]
    pub const fn default_maximum(self) -> Option<f64> {
        match self {
            Self::Range => Some(100.0),
            _ => None,
        }
    }

    /// Converts a string to the numeric representation used by range and step constraints.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.7–§4.10.5.1.13, each state's
    /// "convert a string to a number" algorithm.
    #[must_use]
    pub fn string_to_number(self, value: &str) -> Option<f64> {
        match self {
            Self::Date => date_string_to_milliseconds(value),
            Self::Month => month_string_to_months(value),
            Self::Week => week_string_to_milliseconds(value),
            Self::Time => time_string_to_milliseconds(value),
            Self::LocalDateTime => local_date_time_string_to_milliseconds(value),
            Self::Number | Self::Range => parse_floating_point_number(value),
            _ => None,
        }
    }
}

/// Removes every U+000A LF and U+000D CR from `value`.
///
/// Spec: WHATWG HTML §4.10.5.1.2–§4.10.5.1.6 value sanitization algorithms.
#[must_use]
pub fn strip_newlines(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !matches!(ch, '\n' | '\r'))
        .collect()
}

/// Removes leading and trailing WHATWG ASCII whitespace.
///
/// Spec: WHATWG Infra §3.5 (ASCII whitespace).
#[must_use]
pub fn strip_ascii_whitespace(value: &str) -> &str {
    value.trim_matches(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000c}'))
}

/// Sanitizes a single-line input value by stripping newlines.
///
/// Spec: WHATWG HTML §4.10.5.1.2–§4.10.5.1.4 and §4.10.5.1.6.
#[must_use]
pub fn sanitize_single_line_value(value: &str) -> String {
    strip_newlines(value)
}

/// Sanitizes a URL or single-email input value.
///
/// Spec: WHATWG HTML §4.10.5.1.4–§4.10.5.1.5: strip newlines, then strip
/// leading and trailing ASCII whitespace.
#[must_use]
pub fn sanitize_trimmed_line_value(value: &str) -> String {
    strip_ascii_whitespace(&strip_newlines(value)).to_owned()
}

/// Sanitizes the comma-separated value of `type=email multiple`.
///
/// Spec: WHATWG HTML §4.10.5.1.5, multiple-specified value sanitization algorithm.
#[must_use]
pub fn sanitize_email_list_value(value: &str) -> String {
    strip_newlines(value)
        .split(',')
        .map(strip_ascii_whitespace)
        .collect::<Vec<_>>()
        .join(",")
}

/// Splits the value of `type=email multiple` into the element's values.
///
/// Spec: WHATWG HTML §4.10.5.1.5 and §4.10.5.3.6.
#[must_use]
pub fn email_input_values(value: &str) -> Vec<String> {
    if value.is_empty() {
        return Vec::new();
    }
    value.split(',').map(str::to_owned).collect()
}

/// Whether `value` is a single valid HTML email address.
///
/// Spec: WHATWG HTML §4.10.5.1.5, `email` ABNF. This intentionally implements
/// the HTML production rather than the broader RFC 5322 grammar.
#[must_use]
pub fn is_valid_email_address(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || local.contains('@') || domain.contains('@') {
        return false;
    }
    if !local.bytes().all(is_email_atext_or_dot) {
        return false;
    }
    let mut labels = domain.split('.');
    if !labels.all(|label| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 63
            && bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
    }) {
        return false;
    }
    true
}

fn is_email_atext_or_dot(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'.' | b'!'
                | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'/'
                | b'='
                | b'?'
                | b'^'
                | b'_'
                | b'`'
                | b'{'
                | b'|'
                | b'}'
                | b'~'
                | b'-'
        )
}

/// Whether `value` is a valid comma-separated email address list.
///
/// Spec: WHATWG HTML §4.10.5.1.5. The empty string is a valid list; otherwise
/// every token must itself be a valid email address.
#[must_use]
pub fn is_valid_email_address_list(value: &str) -> bool {
    value.is_empty() || value.split(',').all(is_valid_email_address)
}

/// Parses a non-negative integer using the HTML rules.
///
/// Spec: WHATWG HTML §2.3.4.1 (rules for parsing non-negative integers).
/// ASCII whitespace before the number is skipped; trailing non-digits make the
/// result an error.
#[must_use]
pub fn parse_nonnegative_integer(value: &str) -> Option<u32> {
    let bytes = value.as_bytes();
    let mut index = 0;
    while bytes
        .get(index)
        .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c))
    {
        index += 1;
    }
    if bytes.get(index) == Some(&b'+') {
        index += 1;
    }
    let start = index;
    let mut number = 0u32;
    while let Some(byte) = bytes.get(index).copied() {
        if !byte.is_ascii_digit() {
            return None;
        }
        number = number
            .checked_mul(10)?
            .checked_add(u32::from(byte - b'0'))?;
        index += 1;
    }
    if index == start {
        return None;
    }
    Some(number)
}

/// Whether `value` matches the valid floating-point number syntax.
///
/// Spec: WHATWG HTML §2.3.5.1. This is the authoring syntax: a leading plus
/// sign and trailing ASCII whitespace are not part of it, and a decimal point
/// must be followed by at least one digit.
#[must_use]
pub fn is_valid_floating_point_number(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut index = usize::from(bytes[0] == b'-');
    let integer_start = index;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    let integer_digits = index - integer_start;
    let mut fraction_digits = 0;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let fraction_start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        fraction_digits = index - fraction_start;
        if fraction_digits == 0 {
            return false;
        }
    }
    if integer_digits == 0 && fraction_digits == 0 {
        return false;
    }
    if index < bytes.len() {
        if !matches!(bytes[index], b'e' | b'E') {
            return false;
        }
        index += 1;
        if bytes
            .get(index)
            .is_some_and(|byte| matches!(byte, b'-' | b'+'))
        {
            index += 1;
        }
        let exponent_start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == exponent_start {
            return false;
        }
    }
    index == bytes.len()
}

/// Applies the rules for parsing floating-point number values.
///
/// Spec: WHATWG HTML §2.3.5.2. Unlike the valid floating-point number syntax,
/// this algorithm skips leading ASCII whitespace, accepts a leading plus sign,
/// accepts a trailing decimal point, ignores malformed trailing input, and
/// returns an error when the correctly rounded result has magnitude 2^1024.
#[must_use]
pub fn parse_floating_point_number(value: &str) -> Option<f64> {
    let input = strip_ascii_whitespace_start(value);
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut index = 0;
    let mut number = String::new();
    if matches!(bytes[0], b'-' | b'+') {
        if bytes.len() == 1 {
            return None;
        }
        if bytes[0] == b'-' {
            number.push('-');
        }
        index = 1;
    }
    let integer_start = index;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    let integer_digits = index - integer_start;
    if integer_digits != 0 {
        number.push_str(input.get(integer_start..index)?);
    }
    let mut position = index;
    let mut fraction_digits = 0;
    if bytes.get(position) == Some(&b'.') {
        position += 1;
        let fraction_start = position;
        while bytes.get(position).is_some_and(u8::is_ascii_digit) {
            position += 1;
        }
        fraction_digits = position - fraction_start;
        if fraction_digits != 0 {
            number.push('.');
            number.push_str(input.get(fraction_start..position)?);
        }
    }
    if integer_digits == 0 && fraction_digits == 0 {
        return None;
    }
    if bytes
        .get(position)
        .is_some_and(|byte| matches!(byte, b'e' | b'E'))
    {
        let mut cursor = position + 1;
        let mut exponent = String::from("e");
        if bytes
            .get(cursor)
            .is_some_and(|byte| matches!(byte, b'-' | b'+'))
        {
            exponent.push(char::from(bytes[cursor]));
            cursor += 1;
        }
        let exponent_start = cursor;
        while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
        if cursor == exponent_start {
            return None;
        }
        exponent.push_str(input.get(exponent_start..cursor)?);
        number.push_str(&exponent);
    }
    let parsed = number.parse::<f64>().ok()?;
    if parsed.is_infinite() {
        return None;
    }
    Some(parsed)
}

fn strip_ascii_whitespace_start(value: &str) -> &str {
    value.trim_start_matches([' ', '\t', '\n', '\r', '\u{000c}'])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DateParts {
    year: i64,
    month: u8,
    day: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TimeParts {
    hour: u8,
    minute: u8,
    millisecond: u32,
}

/// Whether `value` is a valid date string.
///
/// Spec: WHATWG HTML §2.3.6.2.
#[must_use]
pub fn is_valid_date_string(value: &str) -> bool {
    parse_date(value).is_some()
}

/// Whether `value` is a valid month string.
///
/// Spec: WHATWG HTML §2.3.6.1.
#[must_use]
pub fn is_valid_month_string(value: &str) -> bool {
    parse_year_month(value).is_some()
}

/// Whether `value` is a valid week string.
///
/// Spec: WHATWG HTML §2.3.6.6.
#[must_use]
pub fn is_valid_week_string(value: &str) -> bool {
    parse_week(value).is_some()
}

/// Whether `value` is a valid time string.
///
/// Spec: WHATWG HTML §2.3.6.3.
#[must_use]
pub fn is_valid_time_string(value: &str) -> bool {
    parse_time(value).is_some()
}

/// Whether `value` is a valid local date and time string.
///
/// Spec: WHATWG HTML §2.3.6.4.
#[must_use]
pub fn is_valid_local_date_time_string(value: &str) -> bool {
    parse_local_date_time(value).is_some()
}

/// Normalizes a valid local date and time string.
///
/// Spec: WHATWG HTML §2.3.6.4: use `T` and express the time in the shortest
/// possible form. Returns `None` when the input is invalid.
#[must_use]
pub fn normalize_local_date_time_string(value: &str) -> Option<String> {
    let (date, time) = parse_local_date_time(value)?;
    let mut out = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}",
        date.year, date.month, date.day, time.hour, time.minute
    );
    if time.millisecond == 0 {
        return Some(out);
    }
    let seconds = time.millisecond / 1000;
    let fraction = time.millisecond % 1000;
    out.push(':');
    write_u2(&mut out, seconds);
    if fraction != 0 {
        let mut digits = format!("{fraction:03}");
        while digits.ends_with('0') {
            digits.pop();
        }
        out.push('.');
        out.push_str(&digits);
    }
    Some(out)
}

fn write_u2(out: &mut String, value: u32) {
    out.push(char::from(b'0' + u8::try_from(value / 10).unwrap_or(0)));
    out.push(char::from(b'0' + u8::try_from(value % 10).unwrap_or(0)));
}

/// Converts an integer in the HTML date/time algorithms to an ECMAScript
/// Number. Rounding is intentional because HTML represents these values as
/// IEEE-754 doubles rather than arbitrary-precision integers.
#[expect(
    clippy::cast_precision_loss,
    reason = "HTML numeric conversion intentionally rounds integers to IEEE-754 doubles"
)]
fn integer_to_number(value: i64) -> f64 {
    value as f64
}

/// Converts a valid date string to milliseconds since the Unix epoch at UTC midnight.
///
/// Spec: WHATWG HTML §4.10.5.1.7, convert a string to a number.
#[must_use]
pub fn date_string_to_milliseconds(value: &str) -> Option<f64> {
    let date = parse_date(value)?;
    let days = days_from_civil(date.year, date.month, date.day)?;
    Some(integer_to_number(days) * 86_400_000.0)
}

/// Converts a valid month string to a count of months since January 1970.
///
/// Spec: WHATWG HTML §4.10.5.1.8, convert a string to a number.
#[must_use]
pub fn month_string_to_months(value: &str) -> Option<f64> {
    let (year, month) = parse_year_month(value)?;
    let months = year
        .checked_sub(1970)?
        .checked_mul(12)?
        .checked_add(i64::from(month) - 1)?;
    Some(integer_to_number(months))
}

/// Converts a valid week string to milliseconds since the Unix epoch at its Monday.
///
/// Spec: WHATWG HTML §4.10.5.1.9, convert a string to a number.
#[must_use]
pub fn week_string_to_milliseconds(value: &str) -> Option<f64> {
    let (year, week) = parse_week(value)?;
    let jan4 = days_from_civil(year, 1, 4)?;
    let jan4_monday_zero = (jan4 + 3).rem_euclid(7);
    let week_one_monday = jan4.checked_sub(jan4_monday_zero)?;
    let days = week_one_monday.checked_add(i64::from(week - 1).checked_mul(7)?)?;
    Some(integer_to_number(days) * 86_400_000.0)
}

/// Converts a valid time string to milliseconds after midnight.
///
/// Spec: WHATWG HTML §4.10.5.1.10, convert a string to a number.
#[must_use]
pub fn time_string_to_milliseconds(value: &str) -> Option<f64> {
    let time = parse_time(value)?;
    Some(
        f64::from(time.hour) * 3_600_000.0
            + f64::from(time.minute) * 60_000.0
            + f64::from(time.millisecond),
    )
}

/// Converts a valid local date and time string to milliseconds after 1970-01-01T00:00.
///
/// Spec: WHATWG HTML §4.10.5.1.11, convert a string to a number. No time-zone
/// conversion is performed.
#[must_use]
pub fn local_date_time_string_to_milliseconds(value: &str) -> Option<f64> {
    let (date, time) = parse_local_date_time(value)?;
    let days = days_from_civil(date.year, date.month, date.day)?;
    Some(
        integer_to_number(days) * 86_400_000.0
            + f64::from(time.hour) * 3_600_000.0
            + f64::from(time.minute) * 60_000.0
            + f64::from(time.millisecond),
    )
}

fn parse_year_month(value: &str) -> Option<(i64, u8)> {
    let (year_text, month_text) = value.split_once('-')?;
    if month_text.len() != 2
        || year_text.len() < 4
        || !year_text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    if year_text.len() > 18 {
        return None;
    }
    let year = year_text.parse::<i64>().ok()?;
    if year < 1 {
        return None;
    }
    let month = parse_fixed_u8(month_text)?;
    if !(1..=12).contains(&month) {
        return None;
    }
    Some((year, month))
}

fn parse_date(value: &str) -> Option<DateParts> {
    let (month_part, day_text) = value.rsplit_once('-')?;
    let (year, month) = parse_year_month(month_part)?;
    if day_text.len() != 2 {
        return None;
    }
    let day = parse_fixed_u8(day_text)?;
    if day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some(DateParts { year, month, day })
}

fn parse_week(value: &str) -> Option<(i64, u8)> {
    let (year_text, week_text) = value.split_once("-W")?;
    if week_text.len() != 2
        || year_text.len() < 4
        || !year_text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    if year_text.len() > 18 {
        return None;
    }
    let year = year_text.parse::<i64>().ok()?;
    if year < 1 {
        return None;
    }
    let week = parse_fixed_u8(week_text)?;
    if week == 0 || week > weeks_in_iso_year(year) {
        return None;
    }
    Some((year, week))
}

fn parse_time(value: &str) -> Option<TimeParts> {
    let bytes = value.as_bytes();
    if bytes.len() < 5 || bytes.get(2) != Some(&b':') {
        return None;
    }
    let hour = parse_fixed_u8(value.get(0..2)?)?;
    let minute = parse_fixed_u8(value.get(3..5)?)?;
    if hour > 23 || minute > 59 {
        return None;
    }
    let mut millisecond = 0;
    if bytes.len() == 5 {
        return Some(TimeParts {
            hour,
            minute,
            millisecond,
        });
    }
    if bytes.get(5) != Some(&b':') || bytes.len() < 8 {
        return None;
    }
    let second = parse_fixed_u8(value.get(6..8)?)?;
    if second > 59 {
        return None;
    }
    millisecond = u32::from(second) * 1000;
    if bytes.len() == 8 {
        return Some(TimeParts {
            hour,
            minute,
            millisecond,
        });
    }
    if bytes.get(8) != Some(&b'.') {
        return None;
    }
    let fraction = value.get(9..)?;
    if fraction.is_empty()
        || fraction.len() > 3
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let mut scale = 100;
    for byte in fraction.bytes() {
        millisecond += u32::from(byte - b'0') * scale;
        scale /= 10;
    }
    Some(TimeParts {
        hour,
        minute,
        millisecond,
    })
}

fn parse_local_date_time(value: &str) -> Option<(DateParts, TimeParts)> {
    let (date_text, time_text) = value.split_once('T').or_else(|| value.split_once(' '))?;
    if date_text.contains(' ') || time_text.contains('T') || time_text.contains(' ') {
        return None;
    }
    let date = parse_date(date_text)?;
    let time = parse_time(time_text)?;
    Some((date, time))
}

fn parse_fixed_u8(value: &str) -> Option<u8> {
    if value.len() != 2 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<u8>().ok()
}

fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days from 1970-01-01 using the proleptic Gregorian calendar.
///
/// This is Howard Hinnant's branch-free `days_from_civil` algorithm translated
/// to checked arithmetic so hostile input cannot overflow or panic.
fn days_from_civil(year: i64, month: u8, day: u8) -> Option<i64> {
    let adjusted_year = year - i64::from(month <= 2);
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year.checked_sub(era.checked_mul(400)?)?;
    let month_prime = i64::from(month) + if month > 2 { -3 } else { 9 };
    let day_of_year = (153_i64.checked_mul(month_prime)?.checked_add(2)? / 5)
        .checked_add(i64::from(day).checked_sub(1)?)?;
    let day_of_era = year_of_era
        .checked_mul(365)?
        .checked_add(year_of_era / 4)?
        .checked_sub(year_of_era / 100)?
        .checked_add(day_of_year)?;
    era.checked_mul(146_097)?
        .checked_add(day_of_era)?
        .checked_sub(719_468)
}

fn weeks_in_iso_year(year: i64) -> u8 {
    let Some(jan1) = days_from_civil(year, 1, 1) else {
        return 52;
    };
    // 1970-01-01 was Thursday. Convert to ISO weekday, where Monday is zero.
    let weekday = (jan1 + 3).rem_euclid(7);
    if weekday == 3 || (weekday == 2 && is_leap_year(year)) {
        53
    } else {
        52
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_type_defaults_and_applicability_follow_the_spec_tables() {
        assert_eq!(InputType::from_attribute(None), InputType::Text);
        assert_eq!(InputType::from_attribute(Some("bogus")), InputType::Text);
        assert_eq!(
            InputType::from_attribute(Some("DATETIME-LOCAL")),
            InputType::LocalDateTime
        );
        assert!(InputType::Email.applies_multiple());
        assert!(InputType::File.applies_multiple());
        assert!(!InputType::Range.applies_required());
        assert!(InputType::Time.applies_range_constraints());
        assert!(InputType::Hidden.barred_from_constraint_validation());
        assert!(InputType::Reset.barred_from_constraint_validation());
        assert!(InputType::Button.barred_from_constraint_validation());
        assert!(!InputType::Submit.barred_from_constraint_validation());
    }

    #[test]
    fn floating_point_syntax_and_conversion_are_exact() {
        for valid in ["1", "-1", ".1", "1.2", "-.2e+3", "4e-2"] {
            assert!(is_valid_floating_point_number(valid), "{valid}");
        }
        for invalid in [
            "", "+1", "-", ".", "1.", "1e", "1e+", "01x", "NaN", "Infinity", " 1",
        ] {
            assert!(!is_valid_floating_point_number(invalid), "{invalid}");
        }
        assert_eq!(parse_floating_point_number(".5"), Some(0.5));
        assert_eq!(parse_floating_point_number("-0"), Some(-0.0));
        assert_eq!(parse_floating_point_number("1e309"), None);
        assert_eq!(parse_floating_point_number(" +1."), Some(1.0));
        assert_eq!(parse_floating_point_number("1.e2"), Some(100.0));
        assert_eq!(parse_floating_point_number("1x"), Some(1.0));
    }

    #[test]
    fn email_validation_implements_the_html_abnf() {
        assert!(is_valid_email_address("a+b@example.com"));
        assert!(is_valid_email_address("x@a-b.example"));
        assert!(is_valid_email_address("a..b@example.com"));
        assert!(!is_valid_email_address("missing-at"));
        assert!(!is_valid_email_address("a@-bad.example"));
        assert!(!is_valid_email_address("a@bad-.example"));
        assert!(is_valid_email_address_list("a@example.com,b@example.com"));
        assert!(is_valid_email_address_list(""));
        assert!(!is_valid_email_address_list("a@example.com,,b@example.com"));
    }

    #[test]
    fn date_time_month_week_and_local_values_convert_to_spec_numbers() {
        assert_eq!(date_string_to_milliseconds("1970-01-01"), Some(0.0));
        assert_eq!(
            date_string_to_milliseconds("1970-01-02"),
            Some(86_400_000.0)
        );
        assert_eq!(month_string_to_months("1970-01"), Some(0.0));
        assert_eq!(month_string_to_months("1969-12"), Some(-1.0));
        assert_eq!(
            week_string_to_milliseconds("1970-W01"),
            Some(-259_200_000.0)
        );
        assert_eq!(
            time_string_to_milliseconds("01:02:03.004"),
            Some(3_723_004.0)
        );
        assert_eq!(
            local_date_time_string_to_milliseconds("1970-01-02T01:00"),
            Some(90_000_000.0)
        );
        assert_eq!(
            normalize_local_date_time_string("1970-01-02 01:02:03.400"),
            Some("1970-01-02T01:02:03.4".to_owned())
        );
        assert!(is_valid_date_string("2024-02-29"));
        assert!(!is_valid_date_string("2023-02-29"));
        assert!(is_valid_week_string("2020-W53"));
        assert!(!is_valid_week_string("2021-W53"));
        assert!(!is_valid_time_string("24:00"));
        assert!(!is_valid_time_string("23:59:60"));
    }

    #[test]
    fn sanitizers_preserve_only_the_specified_characters() {
        assert_eq!(sanitize_single_line_value("a\r\nb\nc"), "abc");
        assert_eq!(sanitize_trimmed_line_value(" \ta\r\nb\u{000c}"), "ab");
        assert_eq!(
            sanitize_email_list_value(" a@example.com , b@example.com \n"),
            "a@example.com,b@example.com"
        );
        assert_eq!(parse_nonnegative_integer(" +42"), Some(42));
        assert_eq!(parse_nonnegative_integer("42x"), None);
        assert_eq!(parse_nonnegative_integer(""), None);
    }
}
