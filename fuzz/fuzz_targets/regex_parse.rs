#![no_main]
#![forbid(unsafe_code)]

//! Totality target for ECMAScript regular expression parsing, compilation, and bounded execution.

use libfuzzer_sys::fuzz_target;

const FLAG_SETS: &[&str] = &["", "i", "g", "m", "s", "u", "v", "y", "dgimsu"];

fuzz_target!(|data: &[u8]| {
    let Some((&flag_byte, rest)) = data.split_first() else {
        return;
    };
    let flags = FLAG_SETS[usize::from(flag_byte) % FLAG_SETS.len()];
    let text = String::from_utf8_lossy(rest);
    let (pattern, haystack) = text.split_once('\0').unwrap_or((text.as_ref(), "abc123"));

    let _ = ae_regex::Flags::parse(pattern);
    let _ = ae_regex::RegExp::validate(pattern, flags);
    if let Ok(re) = ae_regex::RegExp::compile(pattern, flags) {
        let short = haystack.get(..256).unwrap_or(haystack);
        let _ = re.exec(short, 0);
    }
});
