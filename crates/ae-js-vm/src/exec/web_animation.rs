//! Seekable two-keyframe Web Animations for background colors and list images.
//!
//! Both sequence and property-indexed keyframes accept linear easing, including
//! piecewise `linear()`. One effect per property is sampled on explicit seeks.
//! Timeline playback and composition of multiple effects are not implemented.
//! Marker image samples enter the live cascade without changing attributes.
//!
//! The interpolation string is `color-mix(in srgb, <from>, <to> <percent>%)`,
//! parsed and resolved with [`ae_css::parse_color`] and [`ae_css::CssColor::resolve`].
//! `currentcolor` resolves against the element's inline `color`, walking
//! ancestors, or black when none is set. Stylesheet `color` rules are not read.

use ae_css::color::{Rgba, parse_color};
use ae_css::parse_animation_timing_function;
use ae_css::parser::parse_component_values_str;
use ae_css::parser::{parse_declaration_list, serialize_component_values};
use ae_gc::{Gc, GcError, GcScope};

use super::exec_run::fail_gc;
use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_ORDINARY};
use crate::native::{
    DOM_CACHE_ROOT, N_COMPUTED_DISPLAY, N_COMPUTED_LIST_IMAGE, N_WAAPI_ANIMATE,
    N_WAAPI_BACKGROUND_COLOR, N_WAAPI_CANCEL, N_WAAPI_CURRENT_TIME, N_WAAPI_CURRENT_TIME_SET,
    N_WAAPI_GET_COMPUTED_STYLE, N_WAAPI_PAUSE, def_accessor_pair, def_gc, make_fn,
};

const NODE_ELEMENT: u16 = 1;
const PAUSED: u32 = 1;
const TIME_SET: u32 = 2;
const CANCELLED: u32 = 4;
const LIST_IMAGE: u32 = 8;
const FORWARDS: u32 = 16;
const DISPLAY: u32 = 256;
const BACKWARDS: u32 = 32;
const ANIMATION_PROTO: &str = "waAnimationProto";
const COMPUTED_PROTO: &str = "waComputedProto";
const BRAND_ANIMATION: &str = "Animation";
const BRAND_COMPUTED: &str = "ComputedStyle";

/// Whether `id` is one of the Web Animations natives in this slice.
pub(crate) fn owns(id: u32) -> bool {
    (N_WAAPI_ANIMATE..=N_COMPUTED_LIST_IMAGE).contains(&id)
}

/// Installs the hidden `Animation` and computed-style prototypes on the DOM cache.
///
/// # Errors
/// Returns a heap error when a prototype cell cannot be allocated.
pub(crate) fn install_prototypes<'gc>(
    scope: &mut GcScope<'gc>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let animation = ordinary(scope)?;
    set_proto(scope, animation, object_proto)?;
    let pause = make_fn(scope, "pause", 0, N_WAAPI_PAUSE, function_proto, false)?;
    def_gc(scope, animation, "pause", pause, true, false, true)?;
    let cancel = make_fn(scope, "cancel", 0, N_WAAPI_CANCEL, function_proto, false)?;
    def_gc(scope, animation, "cancel", cancel, true, false, true)?;
    let get_time = make_fn(
        scope,
        "get currentTime",
        0,
        N_WAAPI_CURRENT_TIME,
        function_proto,
        false,
    )?;
    let set_time = make_fn(
        scope,
        "set currentTime",
        1,
        N_WAAPI_CURRENT_TIME_SET,
        function_proto,
        false,
    )?;
    def_accessor_pair(
        scope,
        animation,
        "currentTime",
        Some(get_time),
        Some(set_time),
    )?;
    def_gc(scope, cache, ANIMATION_PROTO, animation, true, false, true)?;

    let computed = ordinary(scope)?;
    set_proto(scope, computed, object_proto)?;
    let background = make_fn(
        scope,
        "get backgroundColor",
        0,
        N_WAAPI_BACKGROUND_COLOR,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, computed, "backgroundColor", Some(background), None)?;
    let image = make_fn(
        scope,
        "get listStyleImage",
        0,
        N_COMPUTED_LIST_IMAGE,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, computed, "listStyleImage", Some(image), None)?;
    let display = make_fn(
        scope,
        "get display",
        0,
        N_COMPUTED_DISPLAY,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, computed, "display", Some(display), None)?;
    def_gc(scope, cache, COMPUTED_PROTO, computed, true, false, true)?;
    Ok(())
}

fn ordinary<'gc>(scope: &mut GcScope<'gc>) -> Result<Gc<'gc, JsCell>, GcError> {
    scope.alloc(JsCell::blank(KIND_ORDINARY))
}

fn set_proto<'gc>(
    scope: &mut GcScope<'gc>,
    object: Gc<'gc, JsCell>,
    proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    scope.write_field(object, |cell| cell.proto(), Some(proto))
}

/// Dispatches the Web Animations natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_WAAPI_ANIMATE => vm.animate(this, arg(0), arg(1)),
        N_WAAPI_PAUSE => vm.animation_pause(this),
        N_WAAPI_CANCEL => vm.animation_cancel(this),
        N_WAAPI_CURRENT_TIME => vm.animation_current_time(this),
        N_WAAPI_CURRENT_TIME_SET => vm.animation_set_current_time(this, arg(0)),
        N_WAAPI_GET_COMPUTED_STYLE => vm.window_get_computed_style(args),
        N_WAAPI_BACKGROUND_COLOR => vm.computed_background_color(this),
        N_COMPUTED_LIST_IMAGE => {
            let element = vm.computed_style_element(this)?;
            let image = vm.dom_host_call(|host| host.computed_list_image(element))?;
            vm.new_string(&image)
        }
        N_COMPUTED_DISPLAY => {
            let element = vm.computed_style_element(this)?;
            let display = vm.dom_host_call(|host| host.computed_display(element))?;
            vm.new_string(&display)
        }
        _ => Err(host(format!("unknown web animation native {id}"))),
    }
}

struct Effect {
    easing: String,
    from: String,
    to: String,
    duration: f64,
    current_time: f64,
    flags: u32,
}

impl Effect {
    fn progress(&self) -> f64 {
        let raw = effect_progress(self.current_time, self.duration);
        eased_progress(&self.easing, raw).unwrap_or(raw)
    }

    /// Whether this explicit seek is inside the effect's fill window.
    fn applies(&self) -> bool {
        self.flags & (CANCELLED | TIME_SET) == TIME_SET
            && (self.current_time >= 0.0 || self.flags & BACKWARDS != 0)
            && (self.current_time < self.duration || self.flags & FORWARDS != 0)
    }

    fn seeked_progress(&self) -> f64 {
        if self.duration == 0.0 && self.current_time >= 0.0 {
            eased_progress(&self.easing, 1.0).unwrap_or(1.0)
        } else {
            self.progress()
        }
    }

    /// Spec: CSS Display 3 §2.7. Display interpolates discretely, except that
    /// a `none` endpoint yields the non-`none` value throughout the interior.
    fn display_value(self) -> Option<String> {
        if !self.applies() {
            return None;
        }
        Some(ae_css::interpolate_display(
            &self.from,
            &self.to,
            self.seeked_progress(),
        ))
    }

    /// Spec: CSS Lists 3 §3.3. Marker images switch discretely at 50%.
    fn marker_value(self) -> Option<String> {
        if self.flags & (CANCELLED | TIME_SET) != TIME_SET
            || (self.current_time < 0.0 && self.flags & BACKWARDS == 0)
            || (self.current_time >= self.duration && self.flags & FORWARDS == 0)
        {
            return None;
        }
        let progress = if self.duration == 0.0 && self.current_time >= 0.0 {
            eased_progress(&self.easing, 1.0)?
        } else {
            self.progress()
        };
        Some(if progress < 0.5 { self.from } else { self.to })
    }
}

/// Spec: CSS Easing 2 §2.1.2. At a jump, use the last coincident point.
fn eased_progress(easing: &str, input: f64) -> Option<f64> {
    let parsed = parse_animation_timing_function(&parse_component_values_str(easing)).ok()?;
    match parsed.as_slice() {
        [easing] => Some(easing.evaluate(input)),
        _ => None,
    }
}

impl<'gc> Interp<'gc> {
    fn dom_cache(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    fn proto_named(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self.dom_cache()?;
        let value = self.get_str(cache, key)?;
        value
            .cell
            .ok_or_else(|| host("web animation prototype is missing"))
    }

    fn animation_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let name = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
        if name != BRAND_ANIMATION {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn read_effect(&mut self, value: Val<'gc>) -> Result<Option<Effect>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(None);
        };
        let view = self.scope.get(cell).map_err(fail_gc)?;
        if view.name() != BRAND_ANIMATION {
            return Ok(None);
        }
        Ok(Some(Effect {
            easing: view.keys_slice().get(2).cloned().unwrap_or_default(),
            from: view.keys_slice().first().cloned().unwrap_or_default(),
            to: view.keys_slice().get(1).cloned().unwrap_or_default(),
            duration: view.number(),
            current_time: view.length(),
            flags: view.primitive_id(),
        }))
    }

    fn animate(
        &mut self,
        this: Val<'gc>,
        keyframes: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.is_object(keyframes)? {
            return Err(self.type_error("parameter 1 is not an object"));
        }
        let (from, to, property) = self.keyframe_pair(keyframes)?;
        let duration = self.animation_duration(options)?;
        if !duration.is_finite() || duration < 0.0 {
            return Err(self.type_error("invalid animation duration"));
        }
        let easing = self.animation_option(options, "easing", "linear")?;
        if eased_progress(&easing, 0.0).is_none() {
            return Err(self.type_error("expected a linear easing function"));
        }
        let fill = match self.animation_option(options, "fill", "auto")?.as_str() {
            "auto" | "none" => 0,
            "forwards" => FORWARDS,
            "backwards" => BACKWARDS,
            "both" => FORWARDS | BACKWARDS,
            _ => return Err(self.type_error("invalid animation fill")),
        };
        let proto = self.proto_named(ANIMATION_PROTO)?;
        let animation = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(proto));
            cell.assign_name(BRAND_ANIMATION);
            cell.set_text(element.to_string());
            cell.extra_mut().set_keys(vec![from, to, easing]);
            cell.set_primitive_id(property | fill);
            cell.set_number(duration);
            cell
        })?;
        let cache = self.dom_cache()?;
        self.set_str(
            cache,
            &animation_key(element, property),
            Val::from_cell(animation),
            true,
        )?;
        self.sync_samples(Val::from_cell(animation))?;
        Ok(Val::from_cell(animation))
    }

    /// Spec: Web Animations 1 §5.10.2. Process two endpoints from a sequence
    /// of keyframes or a property-indexed pair.
    fn keyframe_pair(&mut self, frames: Val<'gc>) -> Result<(String, String, u32), Fail<'gc>> {
        let pair = if self.is_array(frames)? {
            Some(self.frame_array(frames)?)
        } else {
            None
        };
        for (name, property) in [
            ("listStyleImage", LIST_IMAGE),
            ("list-style-image", LIST_IMAGE),
            ("display", DISPLAY),
            ("backgroundColor", 0),
            ("background-color", 0),
        ] {
            let (first, last) = if let Some((a, b)) = pair {
                if !self.is_object(a)? || !self.is_object(b)? {
                    return Err(self.type_error("keyframes must be objects"));
                }
                let start = self.get_str(a, name)?;
                if self.is_undefined(start) {
                    continue;
                }
                (start, self.get_str(b, name)?)
            } else {
                let entry = self.get_str(frames, name)?;
                if self.is_undefined(entry) {
                    continue;
                }
                self.frame_array(entry)?
            };
            if self.is_undefined(first) || self.is_undefined(last) {
                break;
            }
            let from = self.to_string(first)?;
            let to = self.to_string(last)?;
            if property == LIST_IMAGE
                && [&from, &to].iter().any(|value| {
                    ae_css::property::list_style_image(&parse_component_values_str(value), false)
                        .is_none()
                })
            {
                return Err(self.type_error("invalid list-style-image endpoint"));
            }
            if property == DISPLAY {
                let mut canonical = Vec::new();
                for value in [&from, &to] {
                    let Some(display) =
                        ae_css::canonical_display_value(&parse_component_values_str(value))
                    else {
                        return Err(self.type_error("invalid display endpoint"));
                    };
                    canonical.push(display);
                }
                let to = canonical.pop().unwrap_or_default();
                let from = canonical.pop().unwrap_or_default();
                return Ok((from, to, property));
            }
            return Ok((from, to, property));
        }
        Err(self.type_error("expected two endpoints for a supported property"))
    }

    fn frame_array(&mut self, value: Val<'gc>) -> Result<(Val<'gc>, Val<'gc>), Fail<'gc>> {
        if self.is_array(value)? {
            let length = self.get_str(value, "length")?;
            if self.to_length(length)? == 2.0 {
                return Ok((self.get_str(value, "0")?, self.get_str(value, "1")?));
            }
        }
        Err(self.type_error("expected a two-keyframe array"))
    }

    fn animation_option(
        &mut self,
        options: Val<'gc>,
        name: &str,
        default: &str,
    ) -> Result<String, Fail<'gc>> {
        if self.is_object(options)? {
            let value = self.get_str(options, name)?;
            if !self.is_undefined(value) {
                return self.to_string(value);
            }
        }
        Ok(default.to_owned())
    }

    /// Spec: Web Animations 1 §4.7.3 and §5.4, CSS Lists 3 §3.3.
    /// A later animation on the same property owns the current sample.
    fn sync_marker_sample(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let cell = self.animation_cell(this)?;
        let view = self.scope.get(cell).map_err(fail_gc)?;
        if view.primitive_id() & LIST_IMAGE == 0 {
            return Ok(());
        }
        let element = view
            .text()
            .parse::<u64>()
            .map_err(|_| host("invalid animation target"))?;
        let cache = self.dom_cache()?;
        let current = self.get_str(cache, &animation_key(element, LIST_IMAGE))?;
        if !self.strict_eq(current, this)? {
            return Ok(());
        }
        let sample = self.read_effect(this)?.and_then(Effect::marker_value);
        self.dom_host_call(|dom| dom.set_animated_list_image(element, sample))
    }

    /// The latest seeked display animation owns the element's sampled display.
    fn sync_display_sample(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let cell = self.animation_cell(this)?;
        let view = self.scope.get(cell).map_err(fail_gc)?;
        if view.primitive_id() & DISPLAY == 0 {
            return Ok(());
        }
        let element = view
            .text()
            .parse::<u64>()
            .map_err(|_| host("invalid animation target"))?;
        let cache = self.dom_cache()?;
        let current = self.get_str(cache, &animation_key(element, DISPLAY))?;
        if !self.strict_eq(current, this)? {
            return Ok(());
        }
        let sample = self.read_effect(this)?.and_then(Effect::display_value);
        self.dom_host_call(|dom| dom.set_animated_display(element, sample))
    }

    fn sync_samples(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.sync_marker_sample(this)?;
        self.sync_display_sample(this)
    }

    fn animation_duration(&mut self, options: Val<'gc>) -> Result<f64, Fail<'gc>> {
        if self.is_nullish(options) {
            return Ok(0.0);
        }
        if !self.is_object(options)? {
            return self.to_number(options);
        }
        let duration = self.get_str(options, "duration")?;
        if self.is_undefined(duration) {
            Ok(0.0)
        } else {
            self.to_number(duration)
        }
    }

    fn animation_pause(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.animation_cell(this)?;
        self.scope
            .mutate_cell(cell, |object, _| {
                object.set_primitive_id(object.primitive_id() | PAUSED);
            })
            .map_err(fail_gc)?;
        self.sync_samples(this)?;
        Ok(Val::undef())
    }

    fn animation_cancel(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.animation_cell(this)?;
        self.scope
            .mutate_cell(cell, |object, _| {
                object.set_primitive_id(object.primitive_id() | CANCELLED);
            })
            .map_err(fail_gc)?;
        self.sync_samples(this)?;
        Ok(Val::undef())
    }

    fn animation_current_time(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.animation_cell(this)?;
        let (flags, time) = {
            let view = self.scope.get(cell).map_err(fail_gc)?;
            (view.primitive_id(), view.length())
        };
        if flags & TIME_SET == 0 {
            Ok(Val::null())
        } else {
            Ok(Val::number(time))
        }
    }

    fn animation_set_current_time(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.animation_cell(this)?;
        if self.is_nullish(value) {
            self.scope
                .mutate_cell(cell, |object, _| {
                    object.set_primitive_id(object.primitive_id() & !TIME_SET);
                    object.set_length(0.0);
                })
                .map_err(fail_gc)?;
            self.sync_marker_sample(this)?;
            return Ok(Val::undef());
        }
        let time = self.to_number(value)?;
        if !time.is_finite() {
            return Err(self.type_error("currentTime must be finite"));
        }
        self.scope
            .mutate_cell(cell, |object, _| {
                object.set_length(time);
                object.set_primitive_id(object.primitive_id() | TIME_SET);
            })
            .map_err(fail_gc)?;
        self.sync_samples(this)?;
        Ok(Val::undef())
    }

    fn computed_style_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let (name, text) = {
            let view = self.scope.get(cell).map_err(fail_gc)?;
            (view.name().to_owned(), view.text().to_owned())
        };
        if name != BRAND_COMPUTED {
            return Err(self.type_error("Illegal invocation"));
        }
        text.parse::<u64>()
            .map_err(|_| host("computed style holds a corrupt element handle"))
    }

    fn computed_background_color(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.computed_style_element(this)?;
        let color = self.used_background(handle)?;
        self.new_string(&color)
    }

    /// Returns the active paused seeked Web Animations `background-color` sample
    /// on `element`, if any.
    pub(crate) fn waapi_active_background(
        &mut self,
        element: u64,
    ) -> Result<Option<String>, Fail<'gc>> {
        let cache = self.dom_cache()?;
        let stored = self.get_str(cache, &animation_key(element, 0))?;
        if let Some(effect) = self.read_effect(stored)?
            && effect.flags & CANCELLED == 0
            && effect.flags & PAUSED != 0
            && effect.flags & TIME_SET != 0
        {
            let (current, current_spec) = self.current_color(element)?;
            return Ok(interpolate(
                &effect.from,
                &effect.to,
                effect.progress(),
                current,
                &current_spec,
            ));
        }
        Ok(None)
    }

    fn used_background(&mut self, element: u64) -> Result<String, Fail<'gc>> {
        if let Some(color) = self.waapi_active_background(element)? {
            return Ok(color);
        }
        let style = self
            .dom_host_call(|host| host.get_attribute(element, "style"))?
            .unwrap_or_default();
        Ok(inline_property(&style, "background-color")
            .unwrap_or_else(|| "rgba(0, 0, 0, 0)".to_owned()))
    }

    /// Inline `color` on `element` or an ancestor, else opaque black.
    fn current_color(&mut self, element: u64) -> Result<(Rgba, String), Fail<'gc>> {
        let mut handle = Some(element);
        let mut steps = 0u32;
        while let Some(current) = handle {
            if steps == 64 {
                break;
            }
            steps += 1;
            let kind = self.dom_host_call(|host| host.node_type(current))?;
            if kind != NODE_ELEMENT {
                break;
            }
            let style = self
                .dom_host_call(|host| host.get_attribute(current, "style"))?
                .unwrap_or_default();
            if let Some(spec) = inline_property(&style, "color")
                && let Some(resolved) = concrete_color(&spec)
            {
                return Ok(resolved);
            }
            handle = self.dom_host_call(|host| host.parent(current))?;
        }
        Ok((Rgba::BLACK, "black".to_owned()))
    }
}

fn animation_key(element: u64, property: u32) -> String {
    format!("wa{property}:{element}")
}

fn inline_property(style: &str, property: &str) -> Option<String> {
    let mut found = None;
    for decl in parse_declaration_list(style) {
        if decl.name.eq_ignore_ascii_case(property) {
            let value = serialize_component_values(&decl.value);
            let value = value.trim();
            if !value.is_empty() {
                found = Some(value.to_owned());
            }
        }
    }
    found
}

/// A specified color that does not itself reference `currentcolor`.
fn concrete_color(spec: &str) -> Option<(Rgba, String)> {
    let color = parse_color(spec).ok()?;
    if color.uses_currentcolor() {
        None
    } else {
        Some((color.resolve(Rgba::BLACK, false), spec.to_owned()))
    }
}

/// Progress `0` at a missing, non-finite, or non-positive duration.
fn effect_progress(current_time: f64, duration: f64) -> f64 {
    if !duration.is_finite() || duration <= 0.0 || !current_time.is_finite() {
        0.0
    } else {
        (current_time / duration).clamp(0.0, 1.0)
    }
}

fn format_percent(progress: f64) -> String {
    let percent = (progress * 100.0).clamp(0.0, 100.0);
    let nearest = percent.round();
    if (percent - nearest).abs() < 1e-6 {
        format!("{nearest:.0}")
    } else {
        let mut text = format!("{percent:.6}");
        while text.contains('.') && (text.ends_with('0') || text.ends_with('.')) {
            text.pop();
        }
        text
    }
}

/// Bakes `currentcolor` into `current_spec` so the copy does not re-resolve it.
fn bake_keyframe(specified: &str, current_spec: &str, current: Rgba) -> String {
    let Ok(color) = parse_color(specified) else {
        return specified.to_owned();
    };
    if !color.uses_currentcolor() {
        return specified.to_owned();
    }
    if specified.trim().eq_ignore_ascii_case("currentcolor") {
        return current_spec.to_owned();
    }
    serialize_rgba(color.resolve(current, false))
}

fn serialize_rgba(color: Rgba) -> String {
    let [red, green, blue, alpha] = color.to_u8_rgba();
    if alpha == 255 {
        format!("rgb({red}, {green}, {blue})")
    } else {
        format!("rgb({red}, {green}, {blue}, {})", f64::from(color.a))
    }
}

/// Builds `color-mix(in srgb, from, to percent%)`, resolves it, and returns the
/// string that paints that used color. Endpoints return the keyframe itself so
/// progress 0 and 1 stay the pure endpoint colors.
fn interpolate(
    from: &str,
    to: &str,
    progress: f64,
    current: Rgba,
    current_spec: &str,
) -> Option<String> {
    let from_baked = bake_keyframe(from, current_spec, current);
    let to_baked = bake_keyframe(to, current_spec, current);
    if progress <= 0.0 {
        return Some(from_baked);
    }
    if progress >= 1.0 {
        return Some(to_baked);
    }
    let percent = format_percent(progress);
    let mix = format!("color-mix(in srgb, {from_baked}, {to_baked} {percent}%)");
    let parsed = parse_color(&mix).ok()?;
    let resolved = parsed.resolve(current, false);
    if !resolved.r.is_finite()
        || !resolved.g.is_finite()
        || !resolved.b.is_finite()
        || !resolved.a.is_finite()
    {
        return None;
    }
    Some(mix)
}

#[cfg(test)]
mod tests {
    use super::super::dom_traversal_test_host::TraversalDom;
    use crate::{Realm, VmError, test_config};

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    #[test]
    fn animate_pause_and_current_time_drive_background() -> Result<(), VmError> {
        let mut realm = Realm::with_config(test_config())?;
        realm.install_dom(Box::new(TraversalDom::new()))?;
        let source = r"
            const el = document.createElement('div');
            if (typeof el.animate !== 'function') throw new Error('animate missing');
            if (typeof getComputedStyle !== 'function') throw new Error('getComputedStyle missing');
            const anim = el.animate({ backgroundColor: ['blue', 'red'] }, { duration: 1000 });
            if (typeof anim.pause !== 'function') throw new Error('pause missing');
            if (anim.currentTime !== null) throw new Error('currentTime should start unset');
            anim.currentTime = 500;
            if (getComputedStyle(el).backgroundColor !== 'rgba(0, 0, 0, 0)') {
              throw new Error('unpaused ' + getComputedStyle(el).backgroundColor);
            }
            anim.pause();
            if (anim.currentTime !== 500) throw new Error('currentTime ' + anim.currentTime);
            const half = getComputedStyle(el).backgroundColor;
            if (half !== 'color-mix(in srgb, blue, red 50%)') throw new Error('half ' + half);
            anim.currentTime = 0;
            const start = getComputedStyle(el).backgroundColor;
            if (start !== 'blue') throw new Error('start ' + start);
            anim.currentTime = 1000;
            const end = getComputedStyle(el).backgroundColor;
            if (end !== 'red') throw new Error('end ' + end);
            const zero = el.animate({ backgroundColor: ['blue', 'red'] }, { duration: 0 });
            zero.pause();
            zero.currentTime = 1000;
            const stayed = getComputedStyle(el).backgroundColor;
            if (stayed !== 'blue') throw new Error('duration 0 ' + stayed);
            zero.cancel();
            const cleared = getComputedStyle(el).backgroundColor;
            if (cleared !== 'rgba(0, 0, 0, 0)') throw new Error('cancel ' + cleared);
            const tinted = document.createElement('div');
            const mix = tinted.animate(
              { backgroundColor: ['currentColor', 'white'] },
              { duration: 1000 }
            );
            mix.pause();
            mix.currentTime = 500;
            const baked = getComputedStyle(tinted).backgroundColor;
            if (baked !== 'color-mix(in srgb, black, white 50%)') throw new Error('current ' + baked);
            'ok'
        ";
        assert_eq!(eval(&mut realm, source)?, "ok");
        Ok(())
    }
}
