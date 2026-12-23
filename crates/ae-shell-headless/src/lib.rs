#![forbid(unsafe_code)]

//! Thin CLI and test-compatibility surface over [`ae_page`].

pub use ae_page::load::{net_loader, progressive, sandboxed_decode_counters};
pub use ae_page::render;
pub mod cdp_backend;
pub mod webdriver_backend;

/// Installs the process-wide sandboxed image decoder (HOST-12) backed by the
/// OS-sandboxed `ae-decoder` child at `binary`, so hostile raster bytes are
/// parsed out of process. Each site has a decoder of its own. Returns whether
/// this call installed it (the first installer wins; a decoder crash costs one
/// image and the service respawns).
#[must_use]
pub fn install_sandboxed_image_decoding(binary: std::path::PathBuf) -> bool {
    let pool = ae_kernel::decoder::DecoderPool::new(binary);
    ae_page::load::install_sandboxed_image_decoder(Box::new(move |site, bytes| {
        let service = pool.for_site(site);
        let mut guard = service
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.decode_image(bytes) {
            Ok(decoded) => Ok(Some((decoded.width, decoded.height, decoded.pixels))),
            Err(err) => Err(err.to_string()),
        }
    }))
}

/// Looks for the `ae-decoder` binary in the directories above `exe`
/// (the cargo target layout) and installs sandboxed image decoding when it
/// is present. Without the binary nothing is installed, this returns `false`,
/// and the caller has to say that images are decoded in its own process.
#[must_use]
pub fn install_sandboxed_image_decoding_near(exe: &std::path::Path) -> bool {
    for dir in exe.ancestors().skip(1) {
        let candidate = dir.join("ae-decoder");
        if candidate.is_file() {
            return install_sandboxed_image_decoding(candidate);
        }
    }
    false
}

#[cfg(test)]
mod web_animation_paint;
