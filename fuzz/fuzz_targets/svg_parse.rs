#![no_main]
#![forbid(unsafe_code)]

//! Totality target for SVG path data, transform, polygon points, viewBox, and preserveAspectRatio parsers.

use ae_layout::{
    SvgPreserveAspectRatio, ViewBox, parse_svg_path_data, parse_svg_transform, poly_to_svg_ops,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = parse_svg_path_data(&text);
    let _ = parse_svg_transform(&text);
    let _ = poly_to_svg_ops(&text, false);
    let _ = poly_to_svg_ops(&text, true);
    let _ = ViewBox::parse(&text);
    let _ = SvgPreserveAspectRatio::parse(&text);
});
