#![no_main]
#![forbid(unsafe_code)]

//! Totality target for OpenType/TrueType font parsing, metrics, variation settings, and outlines.

use ae_text::{DecorationMetrics, Face, OutlineSink, TextMetrics, parse_variation_settings};
use libfuzzer_sys::fuzz_target;

struct NoopSink;

impl OutlineSink for NoopSink {
    fn move_to(&mut self, _x: f64, _y: f64) {}
    fn line_to(&mut self, _x: f64, _y: f64) {}
    fn quad_to(&mut self, _cx: f64, _cy: f64, _x: f64, _y: f64) {}
    fn cubic_to(&mut self, _c1x: f64, _c1y: f64, _c2x: f64, _c2y: f64, _x: f64, _y: f64) {}
    fn close(&mut self) {}
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let variations = parse_variation_settings(&text).unwrap_or_default();

    for index in [0_u32, 1] {
        if let Ok(face) = Face::from_bytes(data, index) {
            let _ = TextMetrics::for_face(&face, 16.0);
            let _ = DecorationMetrics::for_face(&face, 16.0);
            let _ = face.covers("Ag0");
            let mut sink = NoopSink;
            let _ = face.write_glyph_outline(0, 16.0, &variations, &mut sink);
            let _ = face.write_glyph_outline(1, 16.0, &[], &mut sink);
        }
    }
});
