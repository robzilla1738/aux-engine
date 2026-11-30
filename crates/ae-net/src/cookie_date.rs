//! RFC 6265bis §5.1.1 cookie-date parser — the exact algorithm with delimiters,
//! time/month/day-of-month/year production rules, and the 70/99 year windowing.

/// Parsed cookie date as Unix seconds, or `None` when the grammar rejects.
///
/// Spec: RFC 6265bis-13 §5.1.1 (cookie-date parse algorithm).
#[must_use]
pub fn parse_cookie_date(input: &str) -> Option<i64> {
    let tokens = split_cookie_date_tokens(input);
    let mut hour: Option<u64> = None;
    let mut minute: Option<u64> = None;
    let mut second: Option<u64> = None;
    let mut day: Option<u32> = None;
    let mut month: Option<u32> = None;
    let mut year: Option<i64> = None;

    for token in &tokens {
        // time production: hh:mm:ss
        if hour.is_none()
            && let Some((h, m, s)) = parse_time_production(token)
        {
            hour = Some(h);
            minute = Some(m);
            second = Some(s);
            continue;
        }
        // day-of-month production: 1-2 digits
        if day.is_none()
            && let Some(d) = parse_digits(token, 1, 2)
        {
            day = Some(u32::try_from(d).ok()?);
            continue;
        }
        // month production: first three letters
        if month.is_none()
            && let Some(m) = parse_month_production(token)
        {
            month = Some(m);
            continue;
        }
        // year production: 2-4 digits
        if year.is_none()
            && let Some(y) = parse_digits(token, 2, 4)
        {
            year = Some(i64::try_from(y).ok()?);
        }
    }

    // Failure if any production missing. Spec step 9.
    let (hour, minute, second, day, month, mut year) =
        (hour?, minute?, second?, day?, month?, year?);

    // Steps 10-11: two-digit year windowing.
    if (70..=99).contains(&year) {
        year += 1900;
    } else if (0..=69).contains(&year) {
        year += 2000;
    }

    // Step 12: failure if year < 1601 or day outside month length.
    if year < 1601 {
        return None;
    }
    let leap = is_leap_year(year);
    let month_len = month_length(month, leap)?;
    if day < 1 || day > month_len {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let days = days_from_civil(year, month, day);
    // Signed arithmetic: dates before 1970 yield negative epoch seconds, which
    // correctly means "already expired" — an unsigned representation cannot
    // express them and silently turned such cookies into session cookies.
    let hour = i64::try_from(hour).ok()?;
    let minute = i64::try_from(minute).ok()?;
    let second = i64::try_from(second).ok()?;
    days.checked_mul(86_400)?
        .checked_add(
            hour.checked_mul(3600)?
                .checked_add(minute.checked_mul(60)?)?,
        )?
        .checked_add(second)
}

fn split_cookie_date_tokens(input: &str) -> Vec<String> {
    // Spec §5.1.1 step 1: split on delimiters (0x09, 0x20-0x2F, 0x3B-0x40,
    // 0x5B-0x60, 0x7B-0x7E), dropping empty tokens.
    input
        .split(|c: char| {
            matches!(
                c,
                '\t' | ' '
                    | '!'
                    | '"'
                    | '#'
                    | '$'
                    | '%'
                    | '&'
                    | '\''
                    | '('
                    | ')'
                    | '*'
                    | '+'
                    | ','
                    | '-'
                    | '.'
                    | '/'
                    | ';'
                    | '<'
                    | '='
                    | '>'
                    | '?'
                    | '@'
                    | '['
                    | '\\'
                    | ']'
                    | '^'
                    | '_'
                    | '`'
                    | '{'
                    | '|'
                    | '}'
                    | '~'
            )
        })
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_time_production(token: &str) -> Option<(u64, u64, u64)> {
    let parts: Vec<&str> = token.split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let h = parse_digits(parts.first()?, 1, 2)?;
    let m = parse_digits(parts.get(1)?, 1, 2)?;
    let s = parse_digits(parts.get(2)?, 1, 2)?;
    Some((h, m, s))
}

fn parse_digits(token: &str, min_len: usize, max_len: usize) -> Option<u64> {
    if token.len() < min_len || token.len() > max_len || !token.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    token.parse().ok()
}

fn parse_month_production(token: &str) -> Option<u32> {
    if token.len() < 3 {
        return None;
    }
    let prefix: String = token
        .chars()
        .take(3)
        .collect::<String>()
        .to_ascii_lowercase();
    Some(match prefix.as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    })
}

const fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn month_length(month: u32, leap: bool) -> Option<u32> {
    Some(match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    })
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    // Howard Hinnant's civil-from-days inverse.
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_rfc_example_formats() {
        // RFC 6265 example dates must all parse identically.
        let expected = parse_cookie_date("Sun, 06-Nov-1994 08:49:37 GMT");
        assert_eq!(expected, Some(784_111_777));
        assert_eq!(
            parse_cookie_date("Sunday, 06-Nov-94 08:49:37 GMT"),
            expected
        );
        assert_eq!(parse_cookie_date("Sun Nov  6 08:49:37 1994"), expected);
        assert_eq!(parse_cookie_date("06 Nov 1994 08:49:37 GMT"), expected);
    }

    #[test]
    fn rejects_invalid_dates() {
        assert_eq!(parse_cookie_date("Tue, 32-Jan-9999 99:99:99 GMT"), None);
        assert_eq!(parse_cookie_date("garbage"), None);
        // Year 1600 must fail per spec step 12.
        assert_eq!(parse_cookie_date("01 Jan 1600 00:00:00"), None);
        // Feb 30 invalid.
        assert_eq!(parse_cookie_date("30 Feb 2020 00:00:00"), None);
    }

    #[test]
    fn two_digit_year_windowing() {
        // 70 -> 1970; 69 -> 2069.
        assert!(parse_cookie_date("01 Jan 70 00:00:01").is_some());
        let y69 = parse_cookie_date("01 Jan 69 00:00:01");
        let y2069 = parse_cookie_date("01 Jan 2069 00:00:01");
        assert_eq!(y69, y2069);
    }
}
