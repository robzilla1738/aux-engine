//! Platform window implementation: real `AppKit` path on macOS arm64, typed
//! unsupported stub everywhere else.
//!
//! Spec: Aux Engine SPEC §21 (headed reference shell) and §1 (native headed
//! surface requirement). The macOS path pairs `NSApplication`/`NSWindow` with
//! a layer-backed content view whose `CALayer.contents` is a `CGImage`
//! uploaded from CPU RGBA bytes (copied via `CFData`), which is the simplest
//! correct present. The event pump (v2) classifies dequeued events before
//! forwarding them, as documented in the crate root.

use std::time::Duration;

#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), test))]
use crate::SurfaceView;
use crate::{
    AppKitError, Appearance, CloseReason, EventCounts, EventDisposition, PumpWake, RichEvent,
    Visibility, WindowEvent,
};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod platform_impl {
    use super::{
        AppKitError, Appearance, CloseReason, Duration, EventCounts, EventDisposition, PumpWake,
        RichEvent, SurfaceView, Visibility, WindowEvent,
    };
    use crate::ffi::{self, Id, NsRect, Sel};
    use crate::{
        ContentPoint, DeadKeyComposer, RawEvent, RichRawEvent, classify_raw_event,
        classify_rich_raw_event, classify_window_visibility, compute_wait_duration,
        content_point_inside,
    };
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::ffi::{CStr, c_void};
    use std::ptr;
    use std::time::Instant;

    use ae_embed::host::{
        ColourSpace, PixelExtent, SurfaceDescriptor, SurfaceGeneration, ViewportPoints,
    };

    /// `kCGBitmapByteOrder32Big | kCGImageAlphaLastNonPremult`: interprets
    /// tightly packed bytes as straight (non-premultiplied) R, G, B, A.
    const RGBA_BITMAP_INFO: u32 = 0x4003;
    /// `kCGBitmapByteOrder32Little | kCGImageAlphaNoneSkipFirst`: native macOS
    /// opaque B, G, R, X backing format that skips `vImage` premultiplication
    /// and channel-order conversion during Core Animation commits.
    const BGRA_OPAQUE_BITMAP_INFO: u32 = 0x2006;
    /// `NSUTF8StringEncoding`.
    const NS_UTF8_STRING_ENCODING: usize = 4;
    /// `NSWindowStyleMaskTitled | Closable | Miniaturizable | Resizable | FullSizeContentView`.
    const WINDOW_STYLE_MASK: u64 = 1 | 2 | 4 | 8 | (1 << 15);
    /// `NSWindowTitleHidden`.
    const WINDOW_TITLE_HIDDEN: usize = 1;
    /// `NSBackingStoreBuffered`.
    const WINDOW_BACKING_BUFFERED: i64 = 2;
    /// `NSApplicationActivationPolicyRegular`.
    const ACTIVATION_POLICY_REGULAR: usize = 0;
    /// Maximum queued `NSEvent`s drained in one burst before invoking the
    /// schedule callback, coalescing high-rate pointer/scroll streams without
    /// starving frame presentation.
    const MAX_EVENT_BURST: usize = 64;
    /// Legacy event pump slice for `run_until_closed_with_idle`.
    const PUMP_SLICE: Duration = Duration::from_millis(16);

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
        patch_layer: Id,
        current_patch_image: Id,
        last_seen_size: (f64, f64),
        /// Installed surface layers keyed by `(view, surface generation)`.
        ///
        /// A generation is only unique inside one view: every host numbers its
        /// view's surfaces from 1, so two tabs both bind generation 1. Keying by
        /// the generation alone made the second tab's bind collide with the
        /// first tab's layer.
        ///
        /// The descriptor is pure data, so a frame can be checked against the
        /// binding it was produced for without any native object crossing into
        /// `ae-embed`. Layers are retained by their superlayer; the table only
        /// borrows the identifier.
        surfaces: BTreeMap<SurfaceKey, SurfaceLayer>,
        /// Frames refused because their generation was not installed.
        stale_surface_frames: u64,
    }

    /// Identity of one installed layer: the owning view (an opaque caller
    /// value, stable for the view's whole life) plus the generation minted for
    /// that view.
    pub(crate) type SurfaceKey = (SurfaceView, SurfaceGeneration);

    /// One installed surface layer record.
    #[derive(Debug)]
    pub(crate) struct SurfaceLayer {
        /// Sublayer of the content view that receives this generation's frames.
        layer: Id,
        /// Descriptor the shell bound the surface with.
        descriptor: SurfaceDescriptor,
        /// Whether the surface is awake.
        awake: bool,
    }

    impl Drop for PlatformWindow {
        fn drop(&mut self) {
            if !self.current_patch_image.is_null() {
                let image: *const c_void = self.current_patch_image;
                ffi::cf_release(image);
                self.current_patch_image = ptr::null_mut();
            }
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

    /// Current content-view size in points, for resize detection and for
    /// translating `locationInWindow` points to CSS pixels. The content
    /// rect excludes window chrome, which is exactly the CSS viewport the
    /// caller renders into.
    fn content_size(window: Id) -> Result<(f64, f64), AppKitError> {
        let content_view = ffi::send_id0(window, required_selector(c"contentView", "contentView")?);
        if content_view.is_null() {
            return Err(AppKitError::NullReturn("NSWindow contentView"));
        }
        let frame = ffi::send_rect0(content_view, required_selector(c"frame", "frame")?);
        Ok((frame.width, frame.height))
    }

    /// Copies of the owned/borrowed native ids the pump needs. Ids are raw
    /// pointers kept valid by the owning `Window` handle for the whole run,
    /// so the pump can copy them out and drop the platform borrow before
    /// calling the event handler (which may re-present through a clone).
    struct WindowIds {
        app: Id,
        window: Id,
        layer: Id,
    }

    fn window_ids(platform: &RefCell<PlatformWindow>) -> Result<WindowIds, AppKitError> {
        let borrowed = platform.try_borrow().map_err(|_| AppKitError::WindowBusy)?;
        Ok(WindowIds {
            app: borrowed.app,
            window: borrowed.window,
            layer: borrowed.layer,
        })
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
        install_main_menu(app)?;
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

    fn make_nsstring(text: &str) -> Result<Id, AppKitError> {
        let string_class = required_class(c"NSString")?;
        let string_alloc = ffi::send_id0(string_class, required_selector(c"alloc", "alloc")?);
        if string_alloc.is_null() {
            return Err(AppKitError::NullReturn("NSString alloc"));
        }
        let ns_string = ffi::send_id2_ptr_usize_usize(
            string_alloc,
            required_selector(
                c"initWithBytes:length:encoding:",
                "initWithBytes:length:encoding:",
            )?,
            text.as_ptr().cast(),
            text.len(),
            NS_UTF8_STRING_ENCODING,
        );
        if ns_string.is_null() {
            ffi::release_object(string_alloc);
            return Err(AppKitError::NullReturn("NSString initWithBytes"));
        }
        Ok(ns_string)
    }

    fn nsstring_to_rust(ns_string: Id) -> Result<String, AppKitError> {
        if ns_string.is_null() {
            return Ok(String::new());
        }
        let length = ffi::send_usize0(ns_string, required_selector(c"length", "length")?);
        let at_index = required_selector(c"characterAtIndex:", "characterAtIndex:")?;
        let mut units: Vec<u16> = Vec::with_capacity(length.min(1024));
        for index in 0..length {
            units.push(ffi::send_u16_1_usize(ns_string, at_index, index));
        }
        Ok(String::from_utf16_lossy(&units))
    }

    fn new_menu(title: &str) -> Result<Id, AppKitError> {
        let menu_class = required_class(c"NSMenu")?;
        let alloc = ffi::send_id0(menu_class, required_selector(c"alloc", "alloc")?);
        if alloc.is_null() {
            return Err(AppKitError::NullReturn("NSMenu alloc"));
        }
        let menu = ffi::send_id0(alloc, required_selector(c"init", "init")?);
        if menu.is_null() {
            ffi::release_object(alloc);
            return Err(AppKitError::NullReturn("NSMenu init"));
        }
        let ns_title = make_nsstring(title)?;
        ffi::send_void1_id(
            menu,
            required_selector(c"setTitle:", "setTitle:")?,
            ns_title,
        );
        ffi::release_object(ns_title);
        Ok(menu)
    }

    fn add_menu_item(
        menu: Id,
        title: &str,
        action: Option<&'static CStr>,
        target: Id,
    ) -> Result<Id, AppKitError> {
        let item_class = required_class(c"NSMenuItem")?;
        let alloc = ffi::send_id0(item_class, required_selector(c"alloc", "alloc")?);
        if alloc.is_null() {
            return Err(AppKitError::NullReturn("NSMenuItem alloc"));
        }
        let item = ffi::send_id0(alloc, required_selector(c"init", "init")?);
        if item.is_null() {
            ffi::release_object(alloc);
            return Err(AppKitError::NullReturn("NSMenuItem init"));
        }
        let ns_title = make_nsstring(title)?;
        ffi::send_void1_id(
            item,
            required_selector(c"setTitle:", "setTitle:")?,
            ns_title,
        );
        ffi::release_object(ns_title);
        if let Some(action_name) = action {
            let sel = required_selector(action_name, "menu action")?;
            ffi::send_void1_sel(item, required_selector(c"setAction:", "setAction:")?, sel);
            ffi::send_void1_id(
                item,
                required_selector(c"setTarget:", "setTarget:")?,
                target,
            );
        }
        ffi::send_void1_id(menu, required_selector(c"addItem:", "addItem:")?, item);
        ffi::release_object(item);
        Ok(item)
    }

    fn add_separator(menu: Id) -> Result<(), AppKitError> {
        let item_class = required_class(c"NSMenuItem")?;
        let sep = ffi::send_id0(
            item_class,
            required_selector(c"separatorItem", "separatorItem")?,
        );
        if !sep.is_null() {
            ffi::send_void1_id(menu, required_selector(c"addItem:", "addItem:")?, sep);
        }
        Ok(())
    }

    fn attach_submenu(menubar: Id, title: &str, submenu: Id) -> Result<(), AppKitError> {
        let item_class = required_class(c"NSMenuItem")?;
        let alloc = ffi::send_id0(item_class, required_selector(c"alloc", "alloc")?);
        if alloc.is_null() {
            return Err(AppKitError::NullReturn("NSMenuItem alloc"));
        }
        let holder = ffi::send_id0(alloc, required_selector(c"init", "init")?);
        if holder.is_null() {
            ffi::release_object(alloc);
            return Err(AppKitError::NullReturn("NSMenuItem init"));
        }
        let ns_title = make_nsstring(title)?;
        ffi::send_void1_id(
            holder,
            required_selector(c"setTitle:", "setTitle:")?,
            ns_title,
        );
        ffi::release_object(ns_title);
        ffi::send_void1_id(
            holder,
            required_selector(c"setSubmenu:", "setSubmenu:")?,
            submenu,
        );
        ffi::send_void1_id(menubar, required_selector(c"addItem:", "addItem:")?, holder);
        ffi::release_object(holder);
        Ok(())
    }

    fn install_main_menu(app: Id) -> Result<(), AppKitError> {
        let existing = ffi::send_id0(app, required_selector(c"mainMenu", "mainMenu")?);
        if !existing.is_null() {
            return Ok(());
        }
        let menubar = new_menu("")?;
        let app_menu = new_menu("Aux Engine Preview")?;
        let _ = add_menu_item(
            app_menu,
            "About Aux Engine Preview",
            Some(c"orderFrontStandardAboutPanel:"),
            app,
        )?;
        add_separator(app_menu)?;
        let _ = add_menu_item(app_menu, "Hide Aux Engine Preview", Some(c"hide:"), app)?;
        let _ = add_menu_item(
            app_menu,
            "Hide Others",
            Some(c"hideOtherApplications:"),
            app,
        )?;
        let _ = add_menu_item(app_menu, "Show All", Some(c"unhideAllApplications:"), app)?;
        add_separator(app_menu)?;
        let _ = add_menu_item(
            app_menu,
            "Quit Aux Engine Preview",
            Some(c"terminate:"),
            app,
        )?;
        attach_submenu(menubar, "Aux Engine Preview", app_menu)?;
        ffi::release_object(app_menu);

        let window_menu = new_menu("Window")?;
        let _ = add_menu_item(
            window_menu,
            "Minimize",
            Some(c"performMiniaturize:"),
            ptr::null_mut(),
        )?;
        let _ = add_menu_item(window_menu, "Zoom", Some(c"performZoom:"), ptr::null_mut())?;
        add_separator(window_menu)?;
        let _ = add_menu_item(
            window_menu,
            "Close Window",
            Some(c"performClose:"),
            ptr::null_mut(),
        )?;
        attach_submenu(menubar, "Window", window_menu)?;
        ffi::send_void1_id(
            app,
            required_selector(c"setWindowsMenu:", "setWindowsMenu:")?,
            window_menu,
        );
        ffi::release_object(window_menu);

        ffi::send_void1_id(
            app,
            required_selector(c"setMainMenu:", "setMainMenu:")?,
            menubar,
        );
        ffi::release_object(menubar);
        Ok(())
    }

    /// Finishes configuring an owned (+1) window: keeps it alive after close
    /// (`setReleasedWhenClosed:NO`, so `Drop` releases it exactly once),
    /// sets the title, enables transparent integrated titlebar + full-size
    /// content view + mouse moved events, centers it, layer-backs the content
    /// view, and brings it to front.
    fn build_window(app: Id, window: Id, title: &str) -> Result<PlatformWindow, AppKitError> {
        ffi::send_void1_bool(
            window,
            required_selector(c"setReleasedWhenClosed:", "setReleasedWhenClosed:")?,
            false,
        );
        ffi::send_void1_bool(
            window,
            required_selector(
                c"setTitlebarAppearsTransparent:",
                "setTitlebarAppearsTransparent:",
            )?,
            true,
        );
        ffi::send_void1_usize(
            window,
            required_selector(c"setTitleVisibility:", "setTitleVisibility:")?,
            WINDOW_TITLE_HIDDEN,
        );
        ffi::send_void1_bool(
            window,
            required_selector(
                c"setMovableByWindowBackground:",
                "setMovableByWindowBackground:",
            )?,
            false,
        );
        ffi::send_void1_bool(
            window,
            required_selector(
                c"setAcceptsMouseMovedEvents:",
                "setAcceptsMouseMovedEvents:",
            )?,
            true,
        );

        let ns_title = make_nsstring(title)?;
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
            patch_layer: ptr::null_mut(),
            current_patch_image: ptr::null_mut(),
            last_seen_size: content_size(window)?,
            surfaces: BTreeMap::new(),
            stale_surface_frames: 0,
        })
    }

    fn with_disabled_ca_actions(
        body: impl FnOnce() -> Result<(), AppKitError>,
    ) -> Result<(), AppKitError> {
        let tx = ffi::class(c"CATransaction");
        let begin_sel = ffi::selector(c"begin");
        let disable_sel = ffi::selector(c"setDisableActions:");
        let commit_sel = ffi::selector(c"commit");
        let use_tx =
            tx.is_some() && begin_sel.is_some() && disable_sel.is_some() && commit_sel.is_some();
        if let (true, Some(cls), Some(begin), Some(disable)) = (use_tx, tx, begin_sel, disable_sel)
        {
            ffi::send_void0(cls, begin);
            ffi::send_void1_bool(cls, disable, true);
        }
        let result = body();
        if let (true, Some(cls), Some(commit)) = (use_tx, tx, commit_sel) {
            ffi::send_void0(cls, commit);
        }
        result
    }

    fn create_window_cg_image(
        window: Id,
        pixels: &[u8],
        width: u32,
        height: u32,
        bitmap_info: u32,
        use_window_color_space: bool,
    ) -> Result<Id, AppKitError> {
        let width_usize =
            usize::try_from(width).map_err(|_| AppKitError::InvalidDimensions { width, height })?;
        let height_usize = usize::try_from(height)
            .map_err(|_| AppKitError::InvalidDimensions { width, height })?;
        let bytes_per_row = width_usize
            .checked_mul(4)
            .ok_or(AppKitError::InvalidDimensions { width, height })?;

        let cg_cs_sel = required_selector(c"CGColorSpace", "CGColorSpace")?;
        let mut color_space = if use_window_color_space {
            let ns_cs = ffi::send_id0(window, required_selector(c"colorSpace", "colorSpace")?);
            if ns_cs.is_null() {
                ptr::null_mut()
            } else {
                ffi::send_id0(ns_cs, cg_cs_sel)
            }
        } else {
            ptr::null_mut()
        };
        if color_space.is_null() {
            let ns_cs_cls = required_class(c"NSColorSpace")?;
            let device_ns_cs = ffi::send_id0(
                ns_cs_cls,
                required_selector(c"deviceRGBColorSpace", "deviceRGBColorSpace")?,
            );
            if !device_ns_cs.is_null() {
                color_space = ffi::send_id0(device_ns_cs, cg_cs_sel);
            }
            if color_space.is_null() {
                return Err(AppKitError::NullReturn("NSColorSpace deviceRGBColorSpace"));
            }
        }
        let data = ffi::cf_data_create(pixels);
        if data.is_null() {
            return Err(AppKitError::NullReturn("CFDataCreate"));
        }
        let provider = ffi::cg_data_provider_create_with_cf_data(data);
        if provider.is_null() {
            ffi::cf_release(data);
            return Err(AppKitError::NullReturn("CGDataProviderCreateWithCFData"));
        }
        let image = ffi::cg_image_create(
            width_usize,
            height_usize,
            bytes_per_row,
            color_space,
            bitmap_info,
            provider,
        );
        // The CGImage retains the provider and color space; drop our owned refs.
        ffi::cf_release(provider);
        ffi::cf_release(data);
        if image.is_null() {
            return Err(AppKitError::NullReturn("CGImageCreate"));
        }
        Ok(image)
    }

    pub(crate) fn present_platform(
        platform: &mut PlatformWindow,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), AppKitError> {
        present_platform_with_bitmap_info(platform, pixels, width, height, RGBA_BITMAP_INFO, false)
    }

    pub(crate) fn present_platform_bgra_opaque(
        platform: &mut PlatformWindow,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), AppKitError> {
        present_platform_with_bitmap_info(
            platform,
            pixels,
            width,
            height,
            BGRA_OPAQUE_BITMAP_INFO,
            true,
        )
    }

    // ---- surface lifecycle ------------------------------------------------

    /// Content-view bounds in points, as the surface geometry origin.
    fn surface_bounds(platform: &PlatformWindow) -> Result<NsRect, AppKitError> {
        let bounds = ffi::send_rect0(platform.layer, required_selector(c"bounds", "bounds")?);
        if !(bounds.width.is_finite() && bounds.height.is_finite())
            || bounds.width <= 0.0
            || bounds.height <= 0.0
        {
            return Err(AppKitError::Surface(format!(
                "content view has no positive bounds ({}x{})",
                bounds.width, bounds.height
            )));
        }
        Ok(bounds)
    }

    /// Builds the binding descriptor from live geometry and backing scale.
    pub(crate) fn surface_descriptor(
        platform: &RefCell<PlatformWindow>,
        colour_space: ColourSpace,
        visible: bool,
    ) -> Result<SurfaceDescriptor, AppKitError> {
        let borrowed = platform.try_borrow().map_err(|_| AppKitError::WindowBusy)?;
        let bounds = surface_bounds(&borrowed)?;
        let scale = ffi::send_f64_0(
            borrowed.window,
            required_selector(c"backingScaleFactor", "backingScaleFactor")?,
        );
        if !(scale.is_finite() && scale > 0.0) {
            return Err(AppKitError::Surface(format!(
                "backing scale {scale} is not usable"
            )));
        }
        let viewport = ViewportPoints::new(bounds.width, bounds.height);
        let (pixel_width, pixel_height) = viewport.to_pixels(scale);
        Ok(SurfaceDescriptor::new(
            scale,
            viewport,
            PixelExtent::new(pixel_width, pixel_height),
            colour_space,
            visible,
        ))
    }

    /// Layer frame for `descriptor`: the live content view when it has bounds,
    /// otherwise the viewport the descriptor states.
    ///
    /// A window opened while the display is unreachable keeps a 0x0 content
    /// view, and refusing every surface for that reason makes the whole host
    /// unusable; the descriptor is still validated on its own terms.
    fn surface_frame(platform: &PlatformWindow, descriptor: &SurfaceDescriptor) -> NsRect {
        if let Ok(bounds) = surface_bounds(platform) {
            return bounds;
        }
        NsRect {
            x: 0.0,
            y: 0.0,
            width: descriptor.viewport.width,
            height: descriptor.viewport.height,
        }
    }

    /// Checks that `descriptor` still describes the live view.
    fn check_descriptor(
        platform: &PlatformWindow,
        descriptor: &SurfaceDescriptor,
    ) -> Result<(), AppKitError> {
        descriptor
            .validate()
            .map_err(|reject| AppKitError::Surface(reject.to_string()))?;
        let Ok(bounds) = surface_bounds(platform) else {
            // No live geometry to disagree with; the descriptor stands alone.
            return Ok(());
        };
        if bounds.width <= 2.0 && bounds.height <= 2.0 {
            // A display-less window keeps a degenerate content view; the
            // descriptor still describes what the shell rasterizes.
            return Ok(());
        }
        let scale = ffi::send_f64_0(
            platform.window,
            required_selector(c"backingScaleFactor", "backingScaleFactor")?,
        );
        let live = SurfaceDescriptor::new(
            scale,
            ViewportPoints::new(bounds.width, bounds.height),
            descriptor.pixel_extent,
            descriptor.colour_space,
            descriptor.visible,
        );
        live.validate()
            .map_err(|reject| AppKitError::Surface(reject.to_string()))
    }

    pub(crate) fn install_surface(
        platform: &RefCell<PlatformWindow>,
        view: SurfaceView,
        generation: SurfaceGeneration,
        descriptor: SurfaceDescriptor,
    ) -> Result<(), AppKitError> {
        let mut borrowed = platform
            .try_borrow_mut()
            .map_err(|_| AppKitError::WindowBusy)?;
        if borrowed.surfaces.contains_key(&(view, generation)) {
            return Err(AppKitError::Surface(format!(
                "surface generation {} is already installed",
                generation.raw()
            )));
        }
        check_descriptor(&borrowed, &descriptor)?;
        let bounds = surface_frame(&borrowed, &descriptor);
        let cls = required_class(c"CALayer")?;
        let layer = ffi::send_id0(cls, required_selector(c"layer", "layer")?);
        if layer.is_null() {
            return Err(AppKitError::NullReturn("CALayer layer"));
        }
        ffi::send_void1_bool(layer, required_selector(c"setOpaque:", "setOpaque:")?, true);
        ffi::send_void1_rect(layer, required_selector(c"setFrame:", "setFrame:")?, bounds);
        ffi::send_void1_bool(
            layer,
            required_selector(c"setHidden:", "setHidden:")?,
            !descriptor.visible,
        );
        let superlayer = borrowed.layer;
        ffi::send_void1_id(
            superlayer,
            required_selector(c"addSublayer:", "addSublayer:")?,
            layer,
        );
        borrowed.surfaces.insert(
            (view, generation),
            SurfaceLayer {
                layer,
                descriptor,
                awake: descriptor.visible,
            },
        );
        Ok(())
    }

    /// Re-keys `from` as `to` for a resize, reattach, or replacement.
    pub(crate) fn rekey_surface(
        platform: &RefCell<PlatformWindow>,
        view: SurfaceView,
        from: SurfaceGeneration,
        to: SurfaceGeneration,
        descriptor: SurfaceDescriptor,
    ) -> Result<(), AppKitError> {
        let mut borrowed = platform
            .try_borrow_mut()
            .map_err(|_| AppKitError::WindowBusy)?;
        if borrowed.surfaces.contains_key(&(view, to)) {
            return Err(AppKitError::Surface(format!(
                "surface generation {} is already installed",
                to.raw()
            )));
        }
        if !borrowed.surfaces.contains_key(&(view, from)) {
            return Err(AppKitError::Surface(format!(
                "surface generation {} is not installed",
                from.raw()
            )));
        }
        check_descriptor(&borrowed, &descriptor)?;
        let bounds = surface_frame(&borrowed, &descriptor);
        let Some(previous) = borrowed.surfaces.remove(&(view, from)) else {
            return Err(AppKitError::Surface(format!(
                "surface generation {} is not installed",
                from.raw()
            )));
        };
        ffi::send_void1_rect(
            previous.layer,
            required_selector(c"setFrame:", "setFrame:")?,
            bounds,
        );
        ffi::send_void1_bool(
            previous.layer,
            required_selector(c"setHidden:", "setHidden:")?,
            !descriptor.visible,
        );
        borrowed.surfaces.insert(
            (view, to),
            SurfaceLayer {
                layer: previous.layer,
                descriptor,
                awake: descriptor.visible,
            },
        );
        Ok(())
    }

    pub(crate) fn suspend_surface(
        platform: &RefCell<PlatformWindow>,
        view: SurfaceView,
        generation: SurfaceGeneration,
    ) -> Result<(), AppKitError> {
        let mut borrowed = platform
            .try_borrow_mut()
            .map_err(|_| AppKitError::WindowBusy)?;
        let Some(entry) = borrowed.surfaces.get_mut(&(view, generation)) else {
            return Err(AppKitError::Surface(format!(
                "surface generation {} is not installed",
                generation.raw()
            )));
        };
        if !entry.awake {
            return Err(AppKitError::Surface("surface already suspended".to_owned()));
        }
        let layer = entry.layer;
        entry.awake = false;
        ffi::send_void1_bool(layer, required_selector(c"setHidden:", "setHidden:")?, true);
        Ok(())
    }

    pub(crate) fn detach_surface(
        platform: &RefCell<PlatformWindow>,
        view: SurfaceView,
        generation: SurfaceGeneration,
    ) -> Result<(), AppKitError> {
        let mut borrowed = platform
            .try_borrow_mut()
            .map_err(|_| AppKitError::WindowBusy)?;
        let Some(entry) = borrowed.surfaces.remove(&(view, generation)) else {
            return Err(AppKitError::Surface(format!(
                "surface generation {} is not installed",
                generation.raw()
            )));
        };
        ffi::send_void0(
            entry.layer,
            required_selector(c"removeFromSuperlayer", "removeFromSuperlayer")?,
        );
        Ok(())
    }

    /// Removes every installed layer of `view`, whatever generations it holds.
    ///
    /// Closing a tab must not depend on remembering the last generation: the
    /// view is gone either way, and a leaked layer outlives the tab.
    pub(crate) fn detach_view_surfaces(
        platform: &RefCell<PlatformWindow>,
        view: SurfaceView,
    ) -> Result<usize, AppKitError> {
        let mut borrowed = platform
            .try_borrow_mut()
            .map_err(|_| AppKitError::WindowBusy)?;
        let keys: Vec<SurfaceKey> = borrowed
            .surfaces
            .keys()
            .filter(|(owner, _)| *owner == view)
            .copied()
            .collect();
        let mut removed = 0_usize;
        for key in keys {
            let Some(entry) = borrowed.surfaces.remove(&key) else {
                continue;
            };
            ffi::send_void0(
                entry.layer,
                required_selector(c"removeFromSuperlayer", "removeFromSuperlayer")?,
            );
            removed = removed.saturating_add(1);
        }
        Ok(removed)
    }

    pub(crate) fn surface_counters(
        platform: &RefCell<PlatformWindow>,
    ) -> Result<(usize, u64), AppKitError> {
        let borrowed = platform.try_borrow().map_err(|_| AppKitError::WindowBusy)?;
        Ok((borrowed.surfaces.len(), borrowed.stale_surface_frames))
    }

    /// Resolves the presentation target. A frame for an uninstalled generation
    /// is counted and presented against the content view, so it stays harmless.
    fn deliver_target(
        platform: &mut PlatformWindow,
        view: SurfaceView,
        generation: SurfaceGeneration,
    ) -> (Id, Option<SurfaceDescriptor>) {
        if let Some(entry) = platform.surfaces.get(&(view, generation)) {
            (entry.layer, Some(entry.descriptor))
        } else {
            platform.stale_surface_frames = platform.stale_surface_frames.saturating_add(1);
            (platform.layer, None)
        }
    }

    pub(crate) fn present_surface_frame(
        platform: &mut PlatformWindow,
        view: SurfaceView,
        generation: SurfaceGeneration,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), AppKitError> {
        let (target, descriptor) = deliver_target(platform, view, generation);
        if let Some(descriptor) = descriptor
            && (width > descriptor.pixel_extent.width || height > descriptor.pixel_extent.height)
        {
            return Err(AppKitError::Surface(format!(
                "frame {width}x{height} outside surface {}x{}",
                descriptor.pixel_extent.width, descriptor.pixel_extent.height
            )));
        }
        present_platform_into(
            platform,
            Some(target),
            pixels,
            width,
            height,
            BGRA_OPAQUE_BITMAP_INFO,
            true,
        )
    }

    pub(crate) fn present_surface_patch(
        platform: &mut PlatformWindow,
        view: SurfaceView,
        generation: SurfaceGeneration,
        pixels: &[u8],
        rect_px: (u32, u32, u32, u32),
        full_width: u32,
        full_height: u32,
    ) -> Result<(), AppKitError> {
        let (target, descriptor) = deliver_target(platform, view, generation);
        if let Some(descriptor) = descriptor
            && (full_width > descriptor.pixel_extent.width
                || full_height > descriptor.pixel_extent.height)
        {
            return Err(AppKitError::Surface(format!(
                "patch surface {full_width}x{full_height} outside {}x{}",
                descriptor.pixel_extent.width, descriptor.pixel_extent.height
            )));
        }
        present_patch_into(platform, target, pixels, rect_px, full_width, full_height)
    }

    pub(crate) fn present_platform_bgra_opaque_patch(
        platform: &mut PlatformWindow,
        pixels: &[u8],
        rect_px: (u32, u32, u32, u32),
        full_width: u32,
        full_height: u32,
    ) -> Result<(), AppKitError> {
        let target = platform.layer;
        present_patch_into(platform, target, pixels, rect_px, full_width, full_height)
    }

    fn present_patch_into(
        platform: &mut PlatformWindow,
        target: Id,
        pixels: &[u8],
        rect_px: (u32, u32, u32, u32),
        full_width: u32,
        full_height: u32,
    ) -> Result<(), AppKitError> {
        let (rx, ry, rw, rh) = rect_px;
        let image = create_window_cg_image(
            platform.window,
            pixels,
            rw,
            rh,
            BGRA_OPAQUE_BITMAP_INFO,
            true,
        )?;
        let patch_layer = if platform.patch_layer.is_null() {
            let cls = required_class(c"CALayer")?;
            let sub = ffi::send_id0(cls, required_selector(c"layer", "layer")?);
            if sub.is_null() {
                ffi::cf_release(image);
                return Err(AppKitError::NullReturn("CALayer layer"));
            }
            ffi::send_void1_bool(sub, required_selector(c"setOpaque:", "setOpaque:")?, true);
            ffi::send_void1_id(
                target,
                required_selector(c"addSublayer:", "addSublayer:")?,
                sub,
            );
            platform.patch_layer = sub;
            sub
        } else {
            platform.patch_layer
        };
        let bounds = ffi::send_rect0(target, required_selector(c"bounds", "bounds")?);
        let is_flipped = ffi::send_bool0(
            target,
            required_selector(c"isGeometryFlipped", "isGeometryFlipped")?,
        );
        let sx = bounds.width / f64::from(full_width);
        let sy = bounds.height / f64::from(full_height);
        let frame = NsRect {
            x: f64::from(rx) * sx,
            y: if is_flipped {
                f64::from(ry) * sy
            } else {
                bounds.height - f64::from(ry.saturating_add(rh)) * sy
            },
            width: f64::from(rw) * sx,
            height: f64::from(rh) * sy,
        };
        let set_frame_sel = required_selector(c"setFrame:", "setFrame:")?;
        let set_contents_sel = required_selector(c"setContents:", "setContents:")?;
        let set_hidden_sel = required_selector(c"setHidden:", "setHidden:")?;
        let commit_res = with_disabled_ca_actions(|| {
            ffi::send_void1_rect(patch_layer, set_frame_sel, frame);
            ffi::send_void1_id(patch_layer, set_contents_sel, image);
            ffi::send_void1_bool(patch_layer, set_hidden_sel, false);
            Ok(())
        });
        if commit_res.is_err() {
            ffi::cf_release(image);
            return commit_res;
        }
        if !platform.current_patch_image.is_null() {
            let previous: *const c_void = platform.current_patch_image;
            ffi::cf_release(previous);
        }
        platform.current_patch_image = image;
        Ok(())
    }

    fn present_platform_with_bitmap_info(
        platform: &mut PlatformWindow,
        pixels: &[u8],
        width: u32,
        height: u32,
        bitmap_info: u32,
        use_window_color_space: bool,
    ) -> Result<(), AppKitError> {
        let target = platform.layer;
        present_platform_into(
            platform,
            Some(target),
            pixels,
            width,
            height,
            bitmap_info,
            use_window_color_space,
        )
    }

    fn present_platform_into(
        platform: &mut PlatformWindow,
        target: Option<Id>,
        pixels: &[u8],
        width: u32,
        height: u32,
        bitmap_info: u32,
        use_window_color_space: bool,
    ) -> Result<(), AppKitError> {
        let image = create_window_cg_image(
            platform.window,
            pixels,
            width,
            height,
            bitmap_info,
            use_window_color_space,
        )?;
        let set_contents_sel = required_selector(c"setContents:", "setContents:")?;
        let set_hidden_sel = required_selector(c"setHidden:", "setHidden:")?;
        let layer = target.unwrap_or(platform.layer);
        let patch_layer = platform.patch_layer;
        let commit_res = with_disabled_ca_actions(|| {
            ffi::send_void1_id(layer, set_contents_sel, image);
            if !patch_layer.is_null() {
                ffi::send_void1_bool(patch_layer, set_hidden_sel, true);
                ffi::send_void1_id(patch_layer, set_contents_sel, ptr::null_mut());
            }
            Ok(())
        });
        if commit_res.is_err() {
            ffi::cf_release(image);
            return commit_res;
        }
        if !platform.current_patch_image.is_null() {
            let prev_patch: *const c_void = platform.current_patch_image;
            ffi::cf_release(prev_patch);
            platform.current_patch_image = ptr::null_mut();
        }
        // The layer retained the new image; release the previous frame's
        // owning reference (the layer still holds its own if shown).
        if !platform.current_image.is_null() {
            let previous: *const c_void = platform.current_image;
            ffi::cf_release(previous);
        }
        platform.current_image = image;
        platform.last_seen_size = content_size(platform.window)?;
        Ok(())
    }

    pub(crate) fn backing_scale_factor(
        platform: &RefCell<PlatformWindow>,
    ) -> Result<f64, AppKitError> {
        let ids = window_ids(platform)?;
        Ok(ffi::send_f64_0(
            ids.window,
            required_selector(c"backingScaleFactor", "backingScaleFactor")?,
        ))
    }

    /// Sizes the window content view to `width` x `height` points.
    ///
    /// A window opened while the display is unreachable keeps a 1x1 content
    /// view, which makes every frame "outside the surface"; sizing it first is
    /// what lets a bound surface match the frames the shell produces.
    pub(crate) fn set_content_size(
        platform: &RefCell<PlatformWindow>,
        width: f64,
        height: f64,
    ) -> Result<(), AppKitError> {
        let ids = window_ids(platform)?;
        // `setContentSize:` takes an `NSSize`, which is the same two-double
        // layout `NsRect` already carries.
        ffi::send_void1_rect(
            ids.window,
            required_selector(c"setContentSize:", "setContentSize:")?,
            NsRect {
                x: 0.0,
                y: 0.0,
                width,
                height,
            },
        );
        Ok(())
    }

    /// Builds a descriptor from explicit point geometry instead of the live
    /// content view.
    ///
    /// A window opened while the display is unreachable reports a degenerate
    /// content view, so the shell states the size it is going to rasterize.
    pub(crate) fn surface_descriptor_for(
        width_pts: f64,
        height_pts: f64,
        scale: f64,
        colour_space: ColourSpace,
        visible: bool,
    ) -> Result<SurfaceDescriptor, AppKitError> {
        if !width_pts.is_finite()
            || !height_pts.is_finite()
            || width_pts <= 0.0
            || height_pts <= 0.0
        {
            return Err(AppKitError::Surface(format!(
                "no positive viewport for a {width_pts}x{height_pts} surface"
            )));
        }
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let pixel = |points: f64| (points * scale).round().max(1.0) as u32;
        Ok(SurfaceDescriptor::new(
            scale,
            ViewportPoints::new(width_pts, height_pts),
            PixelExtent::new(pixel(width_pts), pixel(height_pts)),
            colour_space,
            visible,
        ))
    }

    /// Backing scale of the main screen, for work that happens before a window.
    pub(crate) fn main_display_scale() -> Result<f64, AppKitError> {
        let screen_class = required_class(c"NSScreen")?;
        let screen = ffi::send_id0(
            screen_class,
            required_selector(c"mainScreen", "mainScreen")?,
        );
        if screen.is_null() {
            return Err(AppKitError::NullReturn("NSScreen mainScreen"));
        }
        Ok(ffi::send_f64_0(
            screen,
            required_selector(c"backingScaleFactor", "backingScaleFactor")?,
        ))
    }

    pub(crate) fn window_number(platform: &RefCell<PlatformWindow>) -> Result<usize, AppKitError> {
        let ids = window_ids(platform)?;
        Ok(ffi::send_usize0(
            ids.window,
            required_selector(c"windowNumber", "windowNumber")?,
        ))
    }

    pub(crate) fn window_appearance(
        platform: &RefCell<PlatformWindow>,
    ) -> Result<Appearance, AppKitError> {
        let ids = window_ids(platform)?;
        appearance_of(ids.window)
    }

    fn appearance_of(window: Id) -> Result<Appearance, AppKitError> {
        let appearance = ffi::send_id0(
            window,
            required_selector(c"effectiveAppearance", "effectiveAppearance")?,
        );
        if appearance.is_null() {
            return Ok(Appearance::Light);
        }
        let name_id = ffi::send_id0(appearance, required_selector(c"name", "name")?);
        let name = nsstring_to_rust(name_id)?;
        Ok(Appearance::from_name(&name))
    }

    pub(crate) fn set_window_title(
        platform: &mut PlatformWindow,
        title: &str,
    ) -> Result<(), AppKitError> {
        let _pool = AutoreleasePool::new()?;
        let ns_title = make_nsstring(title)?;
        ffi::send_void1_id(
            platform.window,
            required_selector(c"setTitle:", "setTitle:")?,
            ns_title,
        );
        ffi::release_object(ns_title);
        Ok(())
    }

    pub(crate) fn open_about_panel(platform: &RefCell<PlatformWindow>) -> Result<(), AppKitError> {
        let ids = window_ids(platform)?;
        ffi::send_void1_id(
            ids.app,
            required_selector(
                c"orderFrontStandardAboutPanel:",
                "orderFrontStandardAboutPanel:",
            )?,
            ptr::null_mut(),
        );
        Ok(())
    }

    fn visibility_of(window: Id) -> Result<Option<Visibility>, AppKitError> {
        let is_visible = ffi::send_bool0(window, required_selector(c"isVisible", "isVisible")?);
        let is_miniaturized = ffi::send_bool0(
            window,
            required_selector(c"isMiniaturized", "isMiniaturized")?,
        );
        let occlusion = ffi::send_usize0(
            window,
            required_selector(c"occlusionState", "occlusionState")?,
        );
        Ok(classify_window_visibility(
            is_visible,
            is_miniaturized,
            occlusion,
        ))
    }

    pub(crate) fn window_visibility(
        platform: &RefCell<PlatformWindow>,
    ) -> Result<Option<Visibility>, AppKitError> {
        let ids = window_ids(platform)?;
        visibility_of(ids.window)
    }

    pub(crate) fn miniaturize_window(
        platform: &RefCell<PlatformWindow>,
    ) -> Result<(), AppKitError> {
        let ids = window_ids(platform)?;
        ffi::send_void1_id(
            ids.window,
            required_selector(c"performMiniaturize:", "performMiniaturize:")?,
            ptr::null_mut(),
        );
        Ok(())
    }

    pub(crate) fn deminiaturize_window(
        platform: &RefCell<PlatformWindow>,
    ) -> Result<(), AppKitError> {
        let ids = window_ids(platform)?;
        ffi::send_void1_id(
            ids.window,
            required_selector(c"deminiaturize:", "deminiaturize:")?,
            ptr::null_mut(),
        );
        Ok(())
    }

    pub(crate) fn hide_app(platform: &RefCell<PlatformWindow>) -> Result<(), AppKitError> {
        let ids = window_ids(platform)?;
        ffi::send_void1_id(
            ids.app,
            required_selector(c"hide:", "hide:")?,
            ptr::null_mut(),
        );
        Ok(())
    }

    pub(crate) fn close_window(platform: &RefCell<PlatformWindow>) -> Result<(), AppKitError> {
        let ids = window_ids(platform)?;
        ffi::send_void0(ids.window, required_selector(c"close", "close")?);
        Ok(())
    }

    /// Extracts the `characters` text of a key-down event as a lossy UTF-16
    /// decode. A null `characters` (keys that carry no characters) yields
    /// an empty string. The extraction loop runs exactly `length` times —
    /// bounded by the live string's own length — so no event shape can
    /// make it read out of range or loop without bound.
    fn characters_text(event: Id) -> Result<String, AppKitError> {
        let characters = ffi::send_id0(event, required_selector(c"characters", "characters")?);
        nsstring_to_rust(characters)
    }

    fn extract_rich_raw_event(event: Id, event_type: usize) -> Result<RichRawEvent, AppKitError> {
        use crate::{
            EVENT_TYPE_KEY_DOWN, EVENT_TYPE_LEFT_MOUSE_DOWN, EVENT_TYPE_LEFT_MOUSE_DRAGGED,
            EVENT_TYPE_LEFT_MOUSE_UP, EVENT_TYPE_MOUSE_MOVED, EVENT_TYPE_RIGHT_MOUSE_DOWN,
            EVENT_TYPE_RIGHT_MOUSE_UP, EVENT_TYPE_SCROLL_WHEEL,
        };
        let mut raw = RichRawEvent::new(event_type);
        raw.timestamp = ffi::send_f64_0(event, required_selector(c"timestamp", "timestamp")?);
        raw.modifier_flags =
            ffi::send_usize0(event, required_selector(c"modifierFlags", "modifierFlags")?);
        match event_type {
            EVENT_TYPE_LEFT_MOUSE_DOWN
            | EVENT_TYPE_LEFT_MOUSE_UP
            | EVENT_TYPE_RIGHT_MOUSE_DOWN
            | EVENT_TYPE_RIGHT_MOUSE_UP
            | EVENT_TYPE_MOUSE_MOVED
            | EVENT_TYPE_LEFT_MOUSE_DRAGGED
            | EVENT_TYPE_SCROLL_WHEEL => {
                let point = ffi::send_point0(
                    event,
                    required_selector(c"locationInWindow", "locationInWindow")?,
                );
                raw.point = ContentPoint {
                    x: point.x,
                    y: point.y,
                };
            }
            EVENT_TYPE_KEY_DOWN => {
                raw.text = characters_text(event)?;
                let unmodified = ffi::send_id0(
                    event,
                    required_selector(
                        c"charactersIgnoringModifiers",
                        "charactersIgnoringModifiers",
                    )?,
                );
                raw.unmodified = nsstring_to_rust(unmodified)?;
            }
            _ => {}
        }
        if matches!(
            event_type,
            EVENT_TYPE_LEFT_MOUSE_DOWN | EVENT_TYPE_RIGHT_MOUSE_DOWN
        ) {
            raw.click_count =
                ffi::send_usize0(event, required_selector(c"clickCount", "clickCount")?).max(1);
        }
        if event_type == EVENT_TYPE_SCROLL_WHEEL {
            raw.delta_x = ffi::send_f64_0(
                event,
                required_selector(c"scrollingDeltaX", "scrollingDeltaX")?,
            );
            raw.delta_y = ffi::send_f64_0(
                event,
                required_selector(c"scrollingDeltaY", "scrollingDeltaY")?,
            );
        }
        Ok(raw)
    }

    /// Pulls the classification-relevant fields out of one dequeued event:
    /// `locationInWindow` for mouse/scroll events, `characters` for
    /// key-down, and the scrolling deltas for scroll-wheel.
    fn extract_raw_event(event: Id, event_type: usize) -> Result<RawEvent, AppKitError> {
        use crate::{
            EVENT_TYPE_KEY_DOWN, EVENT_TYPE_LEFT_MOUSE_DOWN, EVENT_TYPE_LEFT_MOUSE_UP,
            EVENT_TYPE_RIGHT_MOUSE_DOWN, EVENT_TYPE_RIGHT_MOUSE_UP, EVENT_TYPE_SCROLL_WHEEL,
        };
        let mut raw = RawEvent::new(event_type);
        match event_type {
            EVENT_TYPE_LEFT_MOUSE_DOWN
            | EVENT_TYPE_LEFT_MOUSE_UP
            | EVENT_TYPE_RIGHT_MOUSE_DOWN
            | EVENT_TYPE_RIGHT_MOUSE_UP
            | EVENT_TYPE_SCROLL_WHEEL => {
                let point = ffi::send_point0(
                    event,
                    required_selector(c"locationInWindow", "locationInWindow")?,
                );
                raw.point = ContentPoint {
                    x: point.x,
                    y: point.y,
                };
            }
            EVENT_TYPE_KEY_DOWN => {
                raw.text = characters_text(event)?;
            }
            _ => {}
        }
        if event_type == EVENT_TYPE_SCROLL_WHEEL {
            raw.delta_x = ffi::send_f64_0(
                event,
                required_selector(c"scrollingDeltaX", "scrollingDeltaX")?,
            );
            raw.delta_y = ffi::send_f64_0(
                event,
                required_selector(c"scrollingDeltaY", "scrollingDeltaY")?,
            );
        }
        Ok(raw)
    }

    /// Polls the content size after event dispatch. A handler that
    /// re-renders and presents at the new size updates `last_seen_size`
    /// inside `present_platform`, suppressing the stretchy fallback. When
    /// the handler did not (ignore-handler path, or a render the handler
    /// chose not to present), re-present the same texture stretched,
    /// exactly as v1 did. No platform borrow is held across the handler
    /// call.
    fn poll_resize(
        platform: &RefCell<PlatformWindow>,
        ids: &WindowIds,
        counts: &mut EventCounts,
        frames_presented: &Cell<u64>,
        handler: &mut dyn FnMut(WindowEvent),
    ) -> Result<(), AppKitError> {
        let resized_to = content_size(ids.window)?;
        let last_seen = {
            let borrowed = platform.try_borrow().map_err(|_| AppKitError::WindowBusy)?;
            borrowed.last_seen_size
        };
        if resized_to == last_seen {
            return Ok(());
        }
        let resized = WindowEvent::Resized {
            content_pts: resized_to,
        };
        counts.record(&resized);
        handler(resized);
        let (current_image, patch_layer, still_seen) = {
            let borrowed = platform.try_borrow().map_err(|_| AppKitError::WindowBusy)?;
            (
                borrowed.current_image,
                borrowed.patch_layer,
                borrowed.last_seen_size,
            )
        };
        if still_seen != resized_to && !current_image.is_null() {
            let set_contents_sel = required_selector(c"setContents:", "setContents:")?;
            let set_hidden_sel = required_selector(c"setHidden:", "setHidden:")?;
            with_disabled_ca_actions(|| {
                ffi::send_void1_id(ids.layer, set_contents_sel, current_image);
                if !patch_layer.is_null() {
                    ffi::send_void1_bool(patch_layer, set_hidden_sel, true);
                }
                Ok(())
            })?;
            {
                let mut borrowed = platform
                    .try_borrow_mut()
                    .map_err(|_| AppKitError::WindowBusy)?;
                borrowed.last_seen_size = resized_to;
            }
            frames_presented.set(frames_presented.get().saturating_add(1));
        }
        Ok(())
    }

    pub(crate) fn run_platform_with(
        platform: &RefCell<PlatformWindow>,
        timeout: Option<Duration>,
        frames_presented: &Cell<u64>,
        handler: &mut dyn FnMut(WindowEvent),
        idle: &mut dyn FnMut(),
    ) -> Result<(CloseReason, EventCounts), AppKitError> {
        let deadline = timeout.map(|span| Instant::now() + span);
        let mut counts = EventCounts::default();
        loop {
            // One pool per pump iteration, mirroring NSApplication's own
            // run-loop discipline. Everything retained across iterations
            // (window, current image) is +1 owned, never pooled.
            let _pool = AutoreleasePool::new()?;

            let ids = window_ids(platform)?;
            if !ffi::send_bool0(ids.window, required_selector(c"isVisible", "isVisible")?) {
                return Ok((CloseReason::UserClosed, counts));
            }
            let slice = match deadline {
                Some(end) => {
                    let now = Instant::now();
                    if now >= end {
                        return Ok((CloseReason::Timeout, counts));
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
                ids.app,
                required_selector(
                    c"nextEventMatchingMask:untilDate:inMode:dequeue:",
                    "nextEventMatchingMask:untilDate:inMode:dequeue:",
                )?,
                u64::MAX,
                until,
                ffi::ns_default_run_loop_mode(),
                true,
            );

            // Classify BEFORE sendEvent: handled types inside the content
            // area go to the handler and are not forwarded; everything
            // else (including title-bar mouse events, so window dragging
            // still works) is forwarded untouched. No platform borrow is
            // held across the handler call: `ids` are copies, and the
            // window handle stays alive for the whole run.
            let content = content_size(ids.window)?;
            let mut delivered = false;
            if !event.is_null() {
                let event_type = ffi::send_usize0(event, required_selector(c"type", "type")?);
                let raw = extract_raw_event(event, event_type)?;
                if let Some(classified) = classify_raw_event(&raw) {
                    let inside = match &classified {
                        WindowEvent::MouseDown { point, .. }
                        | WindowEvent::MouseUp { point, .. }
                        | WindowEvent::ScrollWheel { point, .. } => {
                            content_point_inside(*point, content)
                        }
                        WindowEvent::KeyDown { .. } | WindowEvent::Resized { .. } => true,
                    };
                    if inside {
                        counts.record(&classified);
                        handler(classified);
                        delivered = true;
                    }
                }
                if !delivered {
                    ffi::send_void1_id(
                        ids.app,
                        required_selector(c"sendEvent:", "sendEvent:")?,
                        event,
                    );
                }
            }
            ffi::send_void0(
                ids.window,
                required_selector(c"displayIfNeeded", "displayIfNeeded")?,
            );

            poll_resize(platform, &ids, &mut counts, frames_presented, handler)?;
            // The idle tick runs after every slice (event or timeout), outside
            // any platform borrow, so the shell can run timers, animation
            // frames, and coalesced repaints at a steady cadence.
            idle();
        }
    }

    fn dispatch_rich_event(
        ids: &WindowIds,
        event: Id,
        content: (f64, f64),
        composer: &mut DeadKeyComposer,
        counts: &mut EventCounts,
        handler: &mut dyn FnMut(RichEvent) -> EventDisposition,
    ) -> Result<(), AppKitError> {
        let event_type = ffi::send_usize0(event, required_selector(c"type", "type")?);
        let raw = extract_rich_raw_event(event, event_type)?;
        let mut disposition = EventDisposition::ForwardToAppKit;
        if let Some(classified) = classify_rich_raw_event(&raw) {
            let classified = composer.process(classified);
            let inside = match &classified {
                RichEvent::MouseDown { point, .. }
                | RichEvent::MouseUp { point, .. }
                | RichEvent::MouseMoved { point }
                | RichEvent::MouseDragged { point, .. }
                | RichEvent::ScrollWheel { point, .. } => content_point_inside(*point, content),
                RichEvent::KeyDown { .. }
                | RichEvent::ImePreedit { .. }
                | RichEvent::ImeCommit { .. }
                | RichEvent::ImeCancel
                | RichEvent::Resized { .. }
                | RichEvent::AppearanceChanged { .. }
                | RichEvent::VisibilityChanged { .. } => true,
            };
            if inside {
                disposition = handler(classified);
                if !matches!(disposition, EventDisposition::ForwardToAppKit) {
                    counts.events_handled = counts.events_handled.saturating_add(1);
                    match raw.event_type {
                        crate::EVENT_TYPE_LEFT_MOUSE_DOWN | crate::EVENT_TYPE_RIGHT_MOUSE_DOWN => {
                            counts.clicks = counts.clicks.saturating_add(1);
                        }
                        crate::EVENT_TYPE_KEY_DOWN => {
                            counts.keys = counts.keys.saturating_add(1);
                        }
                        _ => {}
                    }
                }
            }
        }
        match disposition {
            EventDisposition::Handled => {}
            EventDisposition::ForwardToAppKit => {
                ffi::send_void1_id(
                    ids.app,
                    required_selector(c"sendEvent:", "sendEvent:")?,
                    event,
                );
            }
            EventDisposition::StartWindowDrag => {
                ffi::send_void1_id(
                    ids.window,
                    required_selector(
                        c"performWindowDragWithEvent:",
                        "performWindowDragWithEvent:",
                    )?,
                    event,
                );
            }
            EventDisposition::PerformZoom => {
                ffi::send_void1_id(
                    ids.window,
                    required_selector(c"performZoom:", "performZoom:")?,
                    ptr::null_mut(),
                );
            }
        }
        Ok(())
    }

    fn make_wait_date(wait: Option<Duration>) -> Result<Id, AppKitError> {
        let date_class = required_class(c"NSDate")?;
        let until = match wait {
            None => ffi::send_id0(
                date_class,
                required_selector(c"distantFuture", "distantFuture")?,
            ),
            Some(dur) if dur.is_zero() => ffi::send_id0(
                date_class,
                required_selector(c"distantPast", "distantPast")?,
            ),
            Some(dur) => ffi::send_id1_f64(
                date_class,
                required_selector(
                    c"dateWithTimeIntervalSinceNow:",
                    "dateWithTimeIntervalSinceNow:",
                )?,
                dur.as_secs_f64(),
            ),
        };
        if until.is_null() {
            return Err(AppKitError::NullReturn("NSDate wait date"));
        }
        Ok(until)
    }

    #[allow(clippy::too_many_arguments)]
    fn drain_rich_event_burst(
        ids: &WindowIds,
        first_event: Id,
        next_event_sel: Sel,
        date_class: Id,
        distant_past_sel: Sel,
        composer: &mut DeadKeyComposer,
        counts: &mut EventCounts,
        handler: &mut dyn FnMut(RichEvent) -> EventDisposition,
    ) -> Result<usize, AppKitError> {
        if first_event.is_null() {
            return Ok(0);
        }
        let content = content_size(ids.window)?;
        dispatch_rich_event(ids, first_event, content, composer, counts, handler)?;
        let mut events_drained: usize = 1;
        let past = ffi::send_id0(date_class, distant_past_sel);
        if !past.is_null() {
            while events_drained < MAX_EVENT_BURST {
                let next_event = ffi::send_id_next_event(
                    ids.app,
                    next_event_sel,
                    u64::MAX,
                    past,
                    ffi::ns_default_run_loop_mode(),
                    true,
                );
                if next_event.is_null() {
                    break;
                }
                let content = content_size(ids.window)?;
                dispatch_rich_event(ids, next_event, content, composer, counts, handler)?;
                events_drained += 1;
            }
        }
        Ok(events_drained)
    }

    /// Posts one synthesized mouse button event into the application's queue,
    /// behind any already-queued event, so a burst of posted events arrives in
    /// posting order.
    pub(crate) fn post_mouse_event(
        platform: &RefCell<PlatformWindow>,
        event_type: usize,
        point: crate::ContentPoint,
        click_count: usize,
    ) -> Result<(), AppKitError> {
        let (app, _window) = {
            let borrowed = platform.try_borrow().map_err(|_| AppKitError::WindowBusy)?;
            (borrowed.app, borrowed.window)
        };
        let event_class = required_class(c"NSEvent")?;
        let build = required_selector(
            c"mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:",
            "mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:",
        )?;
        let number = isize::try_from(window_number(platform)?).unwrap_or(0);
        let timestamp = ffi::process_info_uptime().unwrap_or(0.0);
        #[allow(clippy::cast_possible_truncation)]
        let clicks = isize::try_from(click_count).unwrap_or(isize::MAX).max(1);
        let event = ffi::mouse_event(
            event_class,
            build,
            event_type,
            ffi::NsPoint {
                x: point.x,
                y: point.y,
            },
            0,
            timestamp,
            number,
            clicks,
        );
        if event.is_null() {
            return Err(AppKitError::NullReturn("NSEvent mouseEventWithType"));
        }
        ffi::post_event(
            app,
            required_selector(c"postEvent:atStart:", "postEvent:atStart:")?,
            event,
            false,
        );
        Ok(())
    }

    /// Posts one synthesized key-down event carrying `characters` (also used as
    /// `charactersIgnoringModifiers`) into the application's queue.
    pub(crate) fn post_key_down(
        platform: &RefCell<PlatformWindow>,
        characters: &str,
        key_code: u16,
    ) -> Result<(), AppKitError> {
        let app = {
            let borrowed = platform.try_borrow().map_err(|_| AppKitError::WindowBusy)?;
            borrowed.app
        };
        let event_class = required_class(c"NSEvent")?;
        let build = required_selector(
            c"keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
            "keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
        )?;
        let string_class = required_class(c"NSString")?;
        let alloc = ffi::send_id0(string_class, required_selector(c"alloc", "alloc")?);
        if alloc.is_null() {
            return Err(AppKitError::NullReturn("NSString alloc"));
        }
        let text = ffi::send_id2_ptr_usize_usize(
            alloc,
            required_selector(
                c"initWithBytes:length:encoding:",
                "initWithBytes:length:encoding:",
            )?,
            characters.as_ptr().cast(),
            characters.len(),
            NS_UTF8_STRING_ENCODING,
        );
        if text.is_null() {
            ffi::release_object(alloc);
            return Err(AppKitError::NullReturn("NSString initWithBytes"));
        }
        let number = isize::try_from(window_number(platform)?).unwrap_or(0);
        let timestamp = ffi::process_info_uptime().unwrap_or(0.0);
        let event = ffi::key_event(
            event_class,
            build,
            crate::EVENT_TYPE_KEY_DOWN,
            timestamp,
            number,
            text,
            text,
            key_code,
        );
        ffi::release_object(text);
        if event.is_null() {
            return Err(AppKitError::NullReturn("NSEvent keyEventWithType"));
        }
        ffi::post_event(
            app,
            required_selector(c"postEvent:atStart:", "postEvent:atStart:")?,
            event,
            false,
        );
        Ok(())
    }

    /// The refresh rate of the display showing the window
    /// (`NSScreen maximumFramesPerSecond`), floored at 1 Hz. A display that
    /// does not answer reports 60 Hz, the pre-`ProMotion` `AppKit` default.
    pub(crate) fn display_refresh_hz(platform: &RefCell<PlatformWindow>) -> u32 {
        let fallback = 60;
        let Ok(ids) = window_ids(platform) else {
            return fallback;
        };
        let Ok(screen_sel) = required_selector(c"screen", "screen") else {
            return fallback;
        };
        let screen = ffi::send_id0(ids.window, screen_sel);
        if screen.is_null() {
            return fallback;
        }
        let Ok(rate_sel) = required_selector(c"maximumFramesPerSecond", "maximumFramesPerSecond")
        else {
            return fallback;
        };
        u32::try_from(ffi::send_isize0(screen, rate_sel))
            .ok()
            .filter(|hz| *hz > 0)
            .unwrap_or(fallback)
    }

    pub(crate) fn run_rich_platform_with_schedule(
        platform: &RefCell<PlatformWindow>,
        timeout: Option<Duration>,
        frames_presented: &Cell<u64>,
        handler: &mut dyn FnMut(RichEvent) -> EventDisposition,
        schedule: &mut dyn FnMut(PumpWake) -> Option<Duration>,
    ) -> Result<(CloseReason, EventCounts), AppKitError> {
        let deadline = timeout.map(|span| Instant::now() + span);
        let mut counts = EventCounts::default();
        let mut composer = DeadKeyComposer::default();
        let initial_ids = window_ids(platform)?;
        let mut last_appearance = appearance_of(initial_ids.window)?;
        let mut last_visibility = visibility_of(initial_ids.window)?.unwrap_or(Visibility::Visible);
        let mut next_wake: Option<Duration> = Some(Duration::ZERO);
        let next_event_sel = required_selector(
            c"nextEventMatchingMask:untilDate:inMode:dequeue:",
            "nextEventMatchingMask:untilDate:inMode:dequeue:",
        )?;
        let display_if_needed_sel = required_selector(c"displayIfNeeded", "displayIfNeeded")?;
        let distant_past_sel = required_selector(c"distantPast", "distantPast")?;
        let date_class = required_class(c"NSDate")?;

        loop {
            let _pool = AutoreleasePool::new()?;

            let ids = window_ids(platform)?;
            let Some(current_visibility) = visibility_of(ids.window)? else {
                return Ok((CloseReason::UserClosed, counts));
            };
            if current_visibility != last_visibility {
                last_visibility = current_visibility;
                let _ = handler(RichEvent::VisibilityChanged {
                    visibility: current_visibility,
                });
            }
            let current_appearance = appearance_of(ids.window)?;
            if current_appearance != last_appearance {
                last_appearance = current_appearance;
                let _ = handler(RichEvent::AppearanceChanged {
                    appearance: current_appearance,
                });
            }
            let remaining_timeout = match deadline {
                Some(end) => {
                    let now = Instant::now();
                    if now >= end {
                        return Ok((CloseReason::Timeout, counts));
                    }
                    Some(end.saturating_duration_since(now))
                }
                None => None,
            };
            let until = make_wait_date(compute_wait_duration(next_wake, remaining_timeout))?;
            let first_event = ffi::send_id_next_event(
                ids.app,
                next_event_sel,
                u64::MAX,
                until,
                ffi::ns_default_run_loop_mode(),
                true,
            );
            let events_drained = drain_rich_event_burst(
                &ids,
                first_event,
                next_event_sel,
                date_class,
                distant_past_sel,
                &mut composer,
                &mut counts,
                handler,
            )?;

            let Some(post_event_visibility) = visibility_of(ids.window)? else {
                return Ok((CloseReason::UserClosed, counts));
            };
            if post_event_visibility != last_visibility {
                last_visibility = post_event_visibility;
                let _ = handler(RichEvent::VisibilityChanged {
                    visibility: post_event_visibility,
                });
            }

            if post_event_visibility.should_paint() {
                if events_drained > 0 {
                    ffi::send_void0(ids.window, display_if_needed_sel);
                }
                let mut resize_forward = |resized: WindowEvent| {
                    if let WindowEvent::Resized { content_pts } = resized {
                        let _ = handler(RichEvent::Resized { content_pts });
                    }
                };
                poll_resize(
                    platform,
                    &ids,
                    &mut counts,
                    frames_presented,
                    &mut resize_forward,
                )?;
            }

            next_wake = schedule(PumpWake {
                visibility: post_event_visibility,
                events_drained,
            });
            // Re-check close state after `schedule` so programmatic `request_close()`
            // exits immediately instead of blocking on `[NSDate distantFuture]`.
            if visibility_of(ids.window)?.is_none() {
                return Ok((CloseReason::UserClosed, counts));
            }
            if post_event_visibility.should_paint() {
                ffi::send_void0(ids.window, display_if_needed_sel);
            }
        }
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
mod platform_impl {
    use super::{
        AppKitError, Appearance, CloseReason, Duration, EventCounts, EventDisposition, PumpWake,
        RichEvent, Visibility, WindowEvent,
    };
    use std::cell::{Cell, RefCell};

    /// Stub state: never constructed, because `open_platform` always fails
    /// with [`AppKitError::UnsupportedPlatform`] on this platform.
    #[derive(Debug)]
    pub(crate) struct PlatformWindow;

    /// `(view, generation)` table key, re-exported for the collision test on
    /// every target so the test compiles off macOS too.
    #[cfg(test)]
    pub(crate) type SurfaceKey = (super::SurfaceView, ae_embed::host::SurfaceGeneration);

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

    pub(crate) fn present_platform_bgra_opaque(
        _platform: &mut PlatformWindow,
        _pixels: &[u8],
        _width: u32,
        _height: u32,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn present_platform_bgra_opaque_patch(
        _platform: &mut PlatformWindow,
        _pixels: &[u8],
        _rect_px: (u32, u32, u32, u32),
        _full_width: u32,
        _full_height: u32,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn backing_scale_factor(
        _platform: &RefCell<PlatformWindow>,
    ) -> Result<f64, AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn main_display_scale() -> Result<f64, AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn set_content_size(
        _platform: &RefCell<PlatformWindow>,
        _width: f64,
        _height: f64,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn surface_descriptor_for(
        _width_pts: f64,
        _height_pts: f64,
        _scale: f64,
        _colour_space: ae_embed::host::ColourSpace,
        _visible: bool,
    ) -> Result<ae_embed::host::SurfaceDescriptor, AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn window_number(_platform: &RefCell<PlatformWindow>) -> Result<usize, AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn window_appearance(
        _platform: &RefCell<PlatformWindow>,
    ) -> Result<Appearance, AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn set_window_title(
        _platform: &mut PlatformWindow,
        _title: &str,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn open_about_panel(_platform: &RefCell<PlatformWindow>) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn window_visibility(
        _platform: &RefCell<PlatformWindow>,
    ) -> Result<Option<Visibility>, AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn miniaturize_window(
        _platform: &RefCell<PlatformWindow>,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn deminiaturize_window(
        _platform: &RefCell<PlatformWindow>,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn hide_app(_platform: &RefCell<PlatformWindow>) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn close_window(_platform: &RefCell<PlatformWindow>) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn run_platform_with(
        _platform: &RefCell<PlatformWindow>,
        _timeout: Option<Duration>,
        _frames_presented: &Cell<u64>,
        _handler: &mut dyn FnMut(WindowEvent),
        _idle: &mut dyn FnMut(),
    ) -> Result<(CloseReason, EventCounts), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn post_mouse_event(
        _platform: &RefCell<PlatformWindow>,
        _event_type: usize,
        _point: crate::ContentPoint,
        _click_count: usize,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn post_key_down(
        _platform: &RefCell<PlatformWindow>,
        _characters: &str,
        _key_code: u16,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn display_refresh_hz(_platform: &RefCell<PlatformWindow>) -> u32 {
        60
    }

    pub(crate) fn run_rich_platform_with_schedule(
        _platform: &RefCell<PlatformWindow>,
        _timeout: Option<Duration>,
        _frames_presented: &Cell<u64>,
        _handler: &mut dyn FnMut(RichEvent) -> EventDisposition,
        _schedule: &mut dyn FnMut(PumpWake) -> Option<Duration>,
    ) -> Result<(CloseReason, EventCounts), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn surface_descriptor(
        _platform: &RefCell<PlatformWindow>,
        _colour_space: ae_embed::host::ColourSpace,
        _visible: bool,
    ) -> Result<ae_embed::host::SurfaceDescriptor, AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn install_surface(
        _platform: &RefCell<PlatformWindow>,
        _view: crate::SurfaceView,
        _generation: ae_embed::host::SurfaceGeneration,
        _descriptor: ae_embed::host::SurfaceDescriptor,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn rekey_surface(
        _platform: &RefCell<PlatformWindow>,
        _view: crate::SurfaceView,
        _from: ae_embed::host::SurfaceGeneration,
        _to: ae_embed::host::SurfaceGeneration,
        _descriptor: ae_embed::host::SurfaceDescriptor,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn suspend_surface(
        _platform: &RefCell<PlatformWindow>,
        _view: crate::SurfaceView,
        _generation: ae_embed::host::SurfaceGeneration,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn detach_surface(
        _platform: &RefCell<PlatformWindow>,
        _view: crate::SurfaceView,
        _generation: ae_embed::host::SurfaceGeneration,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn detach_view_surfaces(
        _platform: &RefCell<PlatformWindow>,
        _view: crate::SurfaceView,
    ) -> Result<usize, AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn surface_counters(
        _platform: &RefCell<PlatformWindow>,
    ) -> Result<(usize, u64), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn present_surface_frame(
        _platform: &mut PlatformWindow,
        _view: crate::SurfaceView,
        _generation: ae_embed::host::SurfaceGeneration,
        _pixels: &[u8],
        _width: u32,
        _height: u32,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }

    pub(crate) fn present_surface_patch(
        _platform: &mut PlatformWindow,
        _view: crate::SurfaceView,
        _generation: ae_embed::host::SurfaceGeneration,
        _pixels: &[u8],
        _rect_px: (u32, u32, u32, u32),
        _full_width: u32,
        _full_height: u32,
    ) -> Result<(), AppKitError> {
        Err(AppKitError::UnsupportedPlatform)
    }
}

pub(crate) use platform_impl::{
    PlatformWindow, backing_scale_factor, close_window, deminiaturize_window, detach_surface,
    detach_view_surfaces, display_refresh_hz, ensure_main_thread, hide_app, install_surface,
    main_display_scale, miniaturize_window, open_about_panel, open_platform, post_key_down,
    post_mouse_event, present_platform, present_platform_bgra_opaque,
    present_platform_bgra_opaque_patch, present_surface_frame, present_surface_patch,
    rekey_surface, run_platform_with, run_rich_platform_with_schedule, set_content_size,
    set_window_title, surface_counters, surface_descriptor, surface_descriptor_for,
    suspend_surface, window_appearance, window_number, window_visibility,
};

/// `(view, generation)` table key, re-exported for the collision test.
#[cfg(test)]
pub(crate) use platform_impl::SurfaceKey;
