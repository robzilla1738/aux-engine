//! Platform window implementation: real `AppKit` path on macOS arm64, typed
//! unsupported stub everywhere else.
//!
//! Spec: Aux Engine SPEC §21 (headed reference shell) and §1 (native headed
//! surface requirement). The macOS path pairs `NSApplication`/`NSWindow` with
//! a layer-backed content view whose `CALayer.contents` is a `CGImage`
//! uploaded from CPU RGBA bytes (copied via `CFData`), which is the simplest
//! correct display-only present for v1.

use std::time::Duration;

use crate::{AppKitError, CloseReason};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod platform_impl {
    use super::{AppKitError, CloseReason, Duration};
    use crate::ffi::{self, Id, NsRect, Sel};
    use std::ffi::{CStr, c_void};
    use std::ptr;
    use std::time::Instant;

    /// `kCGBitmapByteOrder32Big | kCGImageAlphaLastNonPremult`: interprets
    /// tightly packed bytes as straight (non-premultiplied) R, G, B, A.
    const RGBA_BITMAP_INFO: u32 = 0x4003;
    /// `NSUTF8StringEncoding`.
    const NS_UTF8_STRING_ENCODING: usize = 4;
    /// `NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskResizable`.
    const WINDOW_STYLE_MASK: u64 = 1 | 2 | 4;
    /// `NSBackingStoreBuffered`.
    const WINDOW_BACKING_BUFFERED: i64 = 2;
    /// `NSApplicationActivationPolicyRegular`.
    const ACTIVATION_POLICY_REGULAR: usize = 0;
    /// Event pump slice: each `nextEventMatchingMask:` call waits at most this
    /// long so timeouts and close detection stay responsive.
    const PUMP_SLICE: Duration = Duration::from_millis(50);

    /// Owned native window state. `window` is our `alloc`/`init` (+1)
    /// reference, released exactly once in `Drop`. `app` is the borrowed
    /// `NSApplication` singleton and is never released. `layer` is borrowed
    /// from the layer-backed content view, which the window retains for as
    /// long as this struct lives. `current_image` is our `CGImageCreate`
    /// (+1) reference to the last presented frame, or null before the first
    /// present. `last_seen_size` is the last window content size for which
    /// the current image was presented, used to re-present on resize.
    #[derive(Debug)]
    pub(crate) struct PlatformWindow {
        app: Id,
        window: Id,
        layer: Id,
        current_image: Id,
        last_seen_size: (f64, f64),
    }

    impl Drop for PlatformWindow {
        fn drop(&mut self) {
            if !self.current_image.is_null() {
                let image: *const c_void = self.current_image;
                ffi::cf_release(image);
                self.current_image = ptr::null_mut();
            }
            ffi::release_object(self.window);
        }
    }

    /// Scoped `NSAutoreleasePool`, drained on drop (ae-gpu pattern).
    #[derive(Debug)]
    struct AutoreleasePool {
        object: Id,
    }

    impl AutoreleasePool {
        fn new() -> Result<Self, AppKitError> {
            let cls = ffi::class(c"NSAutoreleasePool")
                .ok_or(AppKitError::ClassNotFound("NSAutoreleasePool"))?;
            let new_sel = required_selector(c"new", "new")?;
            let object = ffi::send_id0(cls, new_sel);
            if object.is_null() {
                return Err(AppKitError::NullReturn("NSAutoreleasePool alloc"));
            }
            Ok(Self { object })
        }
    }

    impl Drop for AutoreleasePool {
        fn drop(&mut self) {
            if let Some(drain) = ffi::selector(c"drain") {
                ffi::send_void0(self.object, drain);
            }
        }
    }

    fn required_selector(name: &'static CStr, label: &'static str) -> Result<Sel, AppKitError> {
        ffi::selector(name).ok_or(AppKitError::SelectorNotFound(label))
    }

    fn required_class(name: &'static CStr) -> Result<Id, AppKitError> {
        ffi::class(name).ok_or(AppKitError::ClassNotFound(name.to_str().unwrap_or("class")))
    }

    /// Current window frame size in points, for resize detection. The frame
    /// includes window chrome, so it is only ever compared with itself.
    fn frame_size(window: Id) -> Result<(f64, f64), AppKitError> {
        let frame = ffi::send_rect0(window, required_selector(c"frame", "frame")?);
        Ok((frame.width, frame.height))
    }

    pub(crate) fn ensure_main_thread() -> Result<(), AppKitError> {
        let cls = required_class(c"NSThread")?;
        if ffi::send_bool0(cls, required_selector(c"isMainThread", "isMainThread")?) {
            Ok(())
        } else {
            Err(AppKitError::NotMainThread)
        }
    }

    pub(crate) fn open_platform(
        width: u32,
        height: u32,
        title: &str,
    ) -> Result<PlatformWindow, AppKitError> {
        // Drain temporaries (title string, internal autoreleases) when this
        // scope ends. The window and view are `alloc`/`init` (+1) objects
        // owned outside the pool, so draining cannot release them.
        let _pool = AutoreleasePool::new()?;
        // Touching the exported NSApp global anchors the AppKit framework
        // load before any class lookup.
        let _ = ffi::ns_app_global();

        let app_class = required_class(c"NSApplication")?;
        let app = ffi::send_id0(
            app_class,
            required_selector(c"sharedApplication", "sharedApplication")?,
        );
        if app.is_null() {
            return Err(AppKitError::NullReturn("NSApplication sharedApplication"));
        }
        ffi::send_void1_usize(
            app,
            required_selector(c"setActivationPolicy:", "setActivationPolicy:")?,
            ACTIVATION_POLICY_REGULAR,
        );
        ffi::send_void0(
            app,
            required_selector(c"finishLaunching", "finishLaunching")?,
        );
        // `activate` (macOS 14+) is the supported replacement for the
        // deprecated `activateIgnoringOtherApps:`-style activation, which
        // no longer brings the app forward on modern macOS.
        ffi::send_void0(app, required_selector(c"activate", "activate")?);

        let window_class = required_class(c"NSWindow")?;
        let alloc = ffi::send_id0(window_class, required_selector(c"alloc", "alloc")?);
        if alloc.is_null() {
            return Err(AppKitError::NullReturn("NSWindow alloc"));
        }
        let content_rect = NsRect {
            x: 0.0,
            y: 0.0,
            width: f64::from(width),
            height: f64::from(height),
        };
        let window = ffi::send_id_init_window(
            alloc,
            required_selector(
                c"initWithContentRect:styleMask:backing:defer:",
                "initWithContentRect:styleMask:backing:defer:",
            )?,
            content_rect,
            WINDOW_STYLE_MASK,
            WINDOW_BACKING_BUFFERED,
            0,
        );
        if window.is_null() {
            ffi::release_object(alloc);
            return Err(AppKitError::NullReturn("NSWindow init"));
        }

        let built = build_window(app, window, title);
        if built.is_err() {
            ffi::release_object(window);
        }
        built
    }

    /// Finishes configuring an owned (+1) window: keeps it alive after close
    /// (`setReleasedWhenClosed:NO`, so `Drop` releases it exactly once),
    /// sets the title, centers it, layer-backs the content view, and brings
    /// it to front.
    fn build_window(app: Id, window: Id, title: &str) -> Result<PlatformWindow, AppKitError> {
        ffi::send_void1_bool(
            window,
            required_selector(c"setReleasedWhenClosed:", "setReleasedWhenClosed:")?,
            false,
        );

        let string_class = required_class(c"NSString")?;
        let string_alloc = ffi::send_id0(string_class, required_selector(c"alloc", "alloc")?);
        if string_alloc.is_null() {
            return Err(AppKitError::NullReturn("NSString alloc"));
        }
        let ns_title = ffi::send_id2_ptr_usize_usize(
            string_alloc,
            required_selector(
                c"initWithBytes:length:encoding:",
                "initWithBytes:length:encoding:",
            )?,
            title.as_ptr().cast(),
            title.len(),
            NS_UTF8_STRING_ENCODING,
        );
        if ns_title.is_null() {
            ffi::release_object(string_alloc);
            return Err(AppKitError::NullReturn("NSString initWithBytes"));
        }
        ffi::send_void1_id(
            window,
            required_selector(c"setTitle:", "setTitle:")?,
            ns_title,
        );
        ffi::release_object(ns_title);

        ffi::send_void0(window, required_selector(c"center", "center")?);

        let content_view = ffi::send_id0(window, required_selector(c"contentView", "contentView")?);
        if content_view.is_null() {
            return Err(AppKitError::NullReturn("NSWindow contentView"));
        }
        ffi::send_void1_bool(
            content_view,
            required_selector(c"setWantsLayer:", "setWantsLayer:")?,
            true,
        );
        let layer = ffi::send_id0(content_view, required_selector(c"layer", "layer")?);
        if layer.is_null() {
            return Err(AppKitError::NullReturn("NSView layer"));
        }

        ffi::send_void1_id(
            window,
            required_selector(c"makeKeyAndOrderFront:", "makeKeyAndOrderFront:")?,
            ptr::null_mut(),
        );

        Ok(PlatformWindow {
            app,
            window,
            layer,
            current_image: ptr::null_mut(),
            last_seen_size: frame_size(window)?,
        })
    }

    pub(crate) fn present_platform(
        platform: &mut PlatformWindow,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), AppKitError> {
        let width_usize =
            usize::try_from(width).map_err(|_| AppKitError::InvalidDimensions { width, height })?;
        let height_usize = usize::try_from(height)
            .map_err(|_| AppKitError::InvalidDimensions { width, height })?;
        let bytes_per_row = width_usize
            .checked_mul(4)
            .ok_or(AppKitError::InvalidDimensions { width, height })?;

        // Copy the caller's bytes: CGImageCreate does not copy pixel data,
        // and the layer may retain the image past this call.
        let data = ffi::cf_data_create(pixels);
        if data.is_null() {
            return Err(AppKitError::NullReturn("CFDataCreate"));
        }
        let provider = ffi::cg_data_provider_create_with_cf_data(data);
        if provider.is_null() {
            ffi::cf_release(data);
            return Err(AppKitError::NullReturn("CGDataProviderCreateWithCFData"));
        }
        let color_space = ffi::cg_color_space_create_device_rgb();
        if color_space.is_null() {
            ffi::cf_release(provider);
            ffi::cf_release(data);
            return Err(AppKitError::NullReturn("CGColorSpaceCreateDeviceRGB"));
        }
        let image = ffi::cg_image_create(
            width_usize,
            height_usize,
            bytes_per_row,
            color_space,
            RGBA_BITMAP_INFO,
            provider,
        );
        // The CGImage retains the provider and color space; drop our refs.
        ffi::cf_release(provider);
        ffi::cf_release(color_space);
        ffi::cf_release(data);
        if image.is_null() {
            return Err(AppKitError::NullReturn("CGImageCreate"));
        }

        ffi::send_void1_id(
            platform.layer,
            required_selector(c"setContents:", "setContents:")?,
            image,
        );
        // The layer retained the new image; release the previous frame's
        // owning reference (the layer still holds its own if shown).
        if !platform.current_image.is_null() {
            let previous: *const c_void = platform.current_image;
            ffi::cf_release(previous);
        }
        platform.current_image = image;
        platform.last_seen_size = frame_size(platform.window)?;
        Ok(())
    }

    pub(crate) fn run_platform(
        platform: &mut PlatformWindow,
        timeout: Option<Duration>,
        frames_presented: &mut u64,
    ) -> Result<CloseReason, AppKitError> {
        let deadline = timeout.map(|span| Instant::now() + span);
        loop {
            // One pool per pump iteration, mirroring NSApplication's own
            // run-loop discipline. Everything this module retains across
            // iterations (window, current image) is +1 owned, never pooled.
            let _pool = AutoreleasePool::new()?;

            if !ffi::send_bool0(
                platform.window,
                required_selector(c"isVisible", "isVisible")?,
            ) {
                return Ok(CloseReason::UserClosed);
            }
            let slice = match deadline {
                Some(end) => {
                    let now = Instant::now();
                    if now >= end {
                        return Ok(CloseReason::Timeout);
                    }
                    end.saturating_duration_since(now).min(PUMP_SLICE)
                }
                None => PUMP_SLICE,
            };

            let date_class = required_class(c"NSDate")?;
            let until = ffi::send_id1_f64(
                date_class,
                required_selector(
                    c"dateWithTimeIntervalSinceNow:",
                    "dateWithTimeIntervalSinceNow:",
                )?,
                slice.as_secs_f64(),
            );
            if until.is_null() {
                return Err(AppKitError::NullReturn(
                    "NSDate dateWithTimeIntervalSinceNow",
                ));
            }
            let event = ffi::send_id_next_event(
                platform.app,
                required_selector(
                    c"nextEventMatchingMask:untilDate:inMode:dequeue:",
                    "nextEventMatchingMask:untilDate:inMode:dequeue:",
                )?,
                u64::MAX,
                until,
                ffi::ns_default_run_loop_mode(),
                true,
            );
            if !event.is_null() {
                ffi::send_void1_id(
                    platform.app,
                    required_selector(c"sendEvent:", "sendEvent:")?,
                    event,
                );
            }
            ffi::send_void0(
                platform.window,
                required_selector(c"displayIfNeeded", "displayIfNeeded")?,
            );

            // Resize v1: re-present the same texture (the layer stretches
            // it); no re-render at the new size.
            let frame = ffi::send_rect0(platform.window, required_selector(c"frame", "frame")?);
            if !platform.current_image.is_null()
                && (frame.width, frame.height) != platform.last_seen_size
            {
                ffi::send_void1_id(
                    platform.layer,
                    required_selector(c"setContents:", "setContents:")?,
                    platform.current_image,
                );
                platform.last_seen_size = (frame.width, frame.height);
                *frames_presented = frames_presented.saturating_add(1);
            }
        }
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
mod platform_impl {
    use super::{AppKitError, CloseReason, Duration};

    /// Stub state: never constructed, because `open_platform` always fails
    /// with [`AppKitError::UnsupportedPlatform`] on this platform.
    #[derive(Debug)]
    pub(crate) struct PlatformWindow;

    // The stub always succeeds, but the signature must stay uniform with
    // the macOS implementation, which can fail with NotMainThread or a
    // missing NSThread class.
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(clippy::unnecessary_wraps)
    )]
    pub(crate) fn ensure_main_thread() -> Result<(), AppKitError> {
        Ok(())
    }

    pub(crate) fn open_platform(
        _width: u32,
        _height: u32,
        _title: &str,
    ) -> Result<PlatformWindow, AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn present_platform(
        _platform: &mut PlatformWindow,
        _pixels: &[u8],
        _width: u32,
        _height: u32,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn run_platform(
        _platform: &mut PlatformWindow,
        _timeout: Option<Duration>,
        _frames_presented: &mut u64,
    ) -> Result<CloseReason, AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }
}

pub(crate) use platform_impl::{
    PlatformWindow, ensure_main_thread, open_platform, present_platform, run_platform,
};
