#![no_main]
#![forbid(unsafe_code)]

//! Totality target for namespace-aware XML 1.0 and XHTML parsing.

use ae_xml::XmlParser;
use libfuzzer_sys::fuzz_target;

const MAX_ENTITY_EXPANSION: usize = 64 * 1024;
const MAX_PULL_EVENTS: usize = 8192;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = XmlParser::parse_document(&text);
    let _ = XmlParser::parse_xhtml(&text);

    let mut parser = XmlParser::new(&text);
    parser.set_entity_expansion_limit(MAX_ENTITY_EXPANSION);
    for _ in 0..MAX_PULL_EVENTS {
        match parser.next_event() {
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
});
