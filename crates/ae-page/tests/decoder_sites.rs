//! `HOST-12`: the raster decoder is told which site each image is decoded for.
//!
//! The decoder is installed once per process, so this test has a binary of its
//! own.

use std::sync::{Arc, Mutex};

use ae_page::load::install_sandboxed_image_decoder;
use ae_page::render::{RenderOptions, render_html};

/// A 1x1 24-bit BMP.
const PIXEL: &str = "data:image/bmp;base64,\
    Qk06AAAAAAAAADYAAAAoAAAAAQAAAAEAAAABABgAAAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAAIhDhAA==";

#[test]
fn images_are_decoded_under_the_document_site() -> Result<(), Box<dyn std::error::Error>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    assert!(install_sandboxed_image_decoder(Box::new(
        move |site, _bytes| {
            record
                .lock()
                .map_err(|_| "poisoned".to_owned())?
                .push(site.to_owned());
            Ok(Some((1, 1, vec![255, 0, 0, 255])))
        }
    )));
    for document in ["https://a.one.example/page", "https://two.example/page"] {
        let options = RenderOptions {
            viewport_width: 16.0,
            viewport_height: 16.0,
            document_url: Some(document.to_owned()),
            ..RenderOptions::default()
        };
        render_html(&format!("<!doctype html><img src=\"{PIXEL}\">"), &options)?;
    }
    let seen = seen.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(seen, ["https://one.example", "https://two.example"]);
    Ok(())
}
