#![no_main]
#![forbid(unsafe_code)]

//! Totality target for XPath 1.0 evaluation and XSLT 1.0 compilation/transformation.

use std::collections::BTreeMap;

use ae_xslt::{XsltStylesheet, evaluate_xpath};
use libfuzzer_sys::fuzz_target;

const DEFAULT_SOURCE: &str = "<root><item id=\"1\">a</item><item id=\"2\">b</item></root>";

fuzz_target!(|data: &[u8]| {
    // Cap input size so each fuzz iteration stays responsive while still exercising deep XSLT/XPath.
    let bounded = data.get(..4096).unwrap_or(data);
    let text = String::from_utf8_lossy(bounded);
    let (first, second) = text
        .split_once('\0')
        .unwrap_or((text.as_ref(), DEFAULT_SOURCE));

    let _ = evaluate_xpath(second, first);

    if let Ok(mut sheet) = XsltStylesheet::compile(first) {
        let params = BTreeMap::new();
        let _ = sheet.transform(second, &params);
    }
});
