//! Native macOS window for the headed reference shell (display-only v1).
//!
//! Spec: Aux Engine SPEC §21 (`ae-shell`: minimal headed reference browser)
//! and SPEC §1 (a headed browser requires a real native window surface).
//! The window presents CPU RGBA frames uploaded as a `CGImage` into the
//! content view's `CALayer`. A `CAMetalLayer`/Metal texture path, `IOSurface`
//! zero-copy, and `CVDisplayLink` pacing are explicitly out of scope for this
//! first slice: the CPU raster source is the same one `ae-shell-headless`
//! renders, and a copied `CGImage` upload is the simplest correct present.
//!
//! `AppKit` calls are confined to the Tier 1 FFI in this crate (see
//! `security/unsafe-ledger.toml`). All public operations validate before any
//! FFI call and return typed [`AppKitError`] values; nothing panics on bad
//! dimensions, bad pixel lengths, or unavailable Objective-C classes.
//!
//! `AppKit` requires the main thread: [`Window::open`] and
//! [`Window::run_until_closed`] check `NSThread.isMainThread` and return
//! [`AppKitError::NotMainThread`] otherwise.
//!
//! Resize behavior in v1: the same presented image is re-presented (the
//! layer stretches its contents), with no re-render at the new size. Input
//! beyond the window close button is not wired in v1.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod ffi;
mod platform;

use std::fmt;
use std::time::Duration;

use platform::PlatformWindow;

/// Why the run loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseReason {
    /// The caller-supplied timeout elapsed before the user closed the window.
    Timeout,
    /// The user closed the window (close button), ending the loop cleanly.
    UserClosed,
}

impl fmt::Display for CloseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("timeout"),
            Self::UserClosed => f.write_str("user-closed"),
        }
    }
}

/// Outcome of [`Window::run_until_closed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    /// Frames presented, including the initial present and any resize
    /// re-presents of the same texture.
    pub frames_presented: u64,
    /// Why the loop ended.
    pub close_reason: CloseReason,
}

/// Typed failures of the native window. No failure path panics or silently
/// falls back to a pretend window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppKitError {
    /// This platform has no native window implementation.
    UnsupportedPlatform,
    /// `AppKit` calls must come from the main thread.
    NotMainThread,
    /// Zero or overflowing window/pixel dimensions.
    InvalidDimensions {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },
    /// Pixel slice length does not equal `width * height * 4`.
    InvalidPixelLength {
        /// Required byte length.
        expected: usize,
        /// Actual slice length.
        actual: usize,
    },
    /// An Objective-C class was not found in the linked frameworks.
    ClassNotFound(&'static str),
    /// An Objective-C selector could not be registered.
    SelectorNotFound(&'static str),
    /// A framework call returned null where an object was required.
    NullReturn(&'static str),
}

impl fmt::Display for AppKitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                f.write_str("native window unsupported here; use replay/headless")
            }
            Self::NotMainThread => f.write_str("AppKit window calls must run on the main thread"),
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid window dimensions {width}x{height}")
            }
            Self::InvalidPixelLength { expected, actual } => {
                write!(
                    f,
                    "RGBA pixel length {actual} does not equal expected {expected}"
                )
            }
            Self::ClassNotFound(name) => write!(f, "Objective-C class {name} not found"),
            Self::SelectorNotFound(name) => {
                write!(f, "Objective-C selector {name} unavailable")
            }
            Self::NullReturn(what) => write!(f, "{what} returned null"),
        }
    }
}

impl std::error::Error for AppKitError {}

/// Validates non-zero, non-overflowing dimensions.
///
/// # Errors
/// Either dimension is zero, or `width * height * 4` overflows `usize`.
pub fn validate_dimensions(width: u32, height: u32) -> Result<(), AppKitError> {
    let width_usize =
        usize::try_from(width).map_err(|_| AppKitError::InvalidDimensions { width, height })?;
    let height_usize =
        usize::try_from(height).map_err(|_| AppKitError::InvalidDimensions { width, height })?;
    let pixels = width_usize
        .checked_mul(height_usize)
        .ok_or(AppKitError::InvalidDimensions { width, height })?;
    let _bytes = pixels
        .checked_mul(4)
        .ok_or(AppKitError::InvalidDimensions { width, height })?;
    if width == 0 || height == 0 {
        return Err(AppKitError::InvalidDimensions { width, height });
    }
    Ok(())
}

/// Validates that `pixels` is exactly `width * height * 4` bytes of RGBA8.
///
/// # Errors
/// The dimensions are invalid, or the slice length does not match.
pub fn validate_rgba(pixels: &[u8], width: u32, height: u32) -> Result<(), AppKitError> {
    validate_dimensions(width, height)?;
    let width_usize =
        usize::try_from(width).map_err(|_| AppKitError::InvalidDimensions { width, height })?;
    let height_usize =
        usize::try_from(height).map_err(|_| AppKitError::InvalidDimensions { width, height })?;
    // Dimensions were validated above, so these products cannot overflow.
    let Some(expected) = width_usize
        .checked_mul(height_usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return Err(AppKitError::InvalidDimensions { width, height });
    };
    if pixels.len() != expected {
        return Err(AppKitError::InvalidPixelLength {
            expected,
            actual: pixels.len(),
        });
    }
    Ok(())
}

/// A native window (macOS `NSWindow` with a layer-backed content view).
///
/// Construct only via [`Window::open`] on the main thread. Dropping the
/// window releases the native objects exactly once.
#[derive(Debug)]
pub struct Window {
    platform: PlatformWindow,
    frames_presented: u64,
}

impl Window {
    /// Opens a `width`x`height` window titled `title` and brings it to front.
    ///
    /// Must be called from the main thread.
    ///
    /// # Errors
    /// [`AppKitError::NotMainThread`] off the main thread,
    /// [`AppKitError::InvalidDimensions`] for zero/overflowing sizes,
    /// [`AppKitError::UnsupportedPlatform`] off macOS arm64, or a typed
    /// framework failure if a class, selector, or allocation is unavailable.
    pub fn open(width: u32, height: u32, title: &str) -> Result<Self, AppKitError> {
        validate_dimensions(width, height)?;
        platform::ensure_main_thread()?;
        let platform = platform::open_platform(width, height, title)?;
        Ok(Self {
            platform,
            frames_presented: 0,
        })
    }

    /// Presents one tightly packed RGBA8 frame of `width`x`height` pixels.
    ///
    /// The bytes are copied (`CFDataCreate`), so `pixels` need only live for
    /// the duration of this call. On resize the same image is re-presented
    /// (stretched by the layer); no re-render happens in v1.
    ///
    /// # Errors
    /// [`AppKitError::InvalidDimensions`] or [`AppKitError::InvalidPixelLength`]
    /// for bad input (checked before any FFI call), or a typed framework
    /// failure from the image upload.
    pub fn present_rgba(
        &mut self,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), AppKitError> {
        validate_rgba(pixels, width, height)?;
        platform::present_platform(&mut self.platform, pixels, width, height)?;
        self.frames_presented = self.frames_presented.saturating_add(1);
        Ok(())
    }

    /// Pumps `AppKit` events until the user closes the window or `timeout`
    /// elapses, whichever comes first. `None` means no deadline.
    ///
    /// Implemented as a `nextEventMatchingMask:untilDate:inMode:dequeue:` loop with
    /// 50 ms slices (never `[NSApp run]`), so a timeout always bounds the
    /// call. Must be called from the main thread.
    ///
    /// # Errors
    /// [`AppKitError::NotMainThread`], or a typed framework failure from the
    /// event pump.
    pub fn run_until_closed(&mut self, timeout: Option<Duration>) -> Result<Receipt, AppKitError> {
        platform::ensure_main_thread()?;
        let close_reason =
            platform::run_platform(&mut self.platform, timeout, &mut self.frames_presented)?;
        Ok(Receipt {
            frames_presented: self.frames_presented,
            close_reason,
        })
    }

    /// Frames presented so far, including resize re-presents.
    #[must_use]
    pub const fn frames_presented(&self) -> u64 {
        self.frames_presented
    }
}

#[cfg(test)]
mod tests {
    use super::{AppKitError, CloseReason, validate_dimensions, validate_rgba};

    #[test]
    fn error_display_is_typed_and_honest() {
        assert_eq!(
            AppKitError::UnsupportedPlatform.to_string(),
            "native window unsupported here; use replay/headless"
        );
        assert_eq!(
            AppKitError::NotMainThread.to_string(),
            "AppKit window calls must run on the main thread"
        );
        assert_eq!(
            AppKitError::InvalidPixelLength {
                expected: 16,
                actual: 3
            }
            .to_string(),
            "RGBA pixel length 3 does not equal expected 16"
        );
        assert_eq!(CloseReason::Timeout.to_string(), "timeout");
        assert_eq!(CloseReason::UserClosed.to_string(), "user-closed");
    }

    #[test]
    fn validate_dimensions_rejects_zero_and_overflow() {
        assert_eq!(
            validate_dimensions(0, 10),
            Err(AppKitError::InvalidDimensions {
                width: 0,
                height: 10
            })
        );
        assert_eq!(
            validate_dimensions(10, 0),
            Err(AppKitError::InvalidDimensions {
                width: 10,
                height: 0
            })
        );
        assert_eq!(
            validate_dimensions(u32::MAX, u32::MAX),
            Err(AppKitError::InvalidDimensions {
                width: u32::MAX,
                height: u32::MAX
            })
        );
        assert_eq!(validate_dimensions(2, 2), Ok(()));
    }

    #[test]
    fn validate_rgba_refuses_wrong_lengths_without_panicking() {
        assert_eq!(validate_rgba(&[0_u8; 16], 2, 2), Ok(()));
        assert_eq!(
            validate_rgba(&[0_u8; 15], 2, 2),
            Err(AppKitError::InvalidPixelLength {
                expected: 16,
                actual: 15
            })
        );
        assert_eq!(
            validate_rgba(&[0_u8; 17], 2, 2),
            Err(AppKitError::InvalidPixelLength {
                expected: 16,
                actual: 17
            })
        );
        assert_eq!(
            validate_rgba(&[], 2, 2),
            Err(AppKitError::InvalidPixelLength {
                expected: 16,
                actual: 0
            })
        );
        assert!(matches!(
            validate_rgba(&[0_u8; 4], 0, 1),
            Err(AppKitError::InvalidDimensions { .. })
        ));
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn open_off_main_thread_is_a_typed_error() {
        // cargo test runs tests off the main thread, so on macOS the typed
        // NotMainThread rejection is directly observable here.
        let result =
            std::thread::spawn(|| super::Window::open(64, 64, "spawned").map(|_window| ()))
                .join()
                .unwrap_or(Err(AppKitError::NotMainThread));
        assert!(matches!(result, Err(AppKitError::NotMainThread)));
    }
}
