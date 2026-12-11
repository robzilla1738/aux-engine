//! Smallest Web Animations slice that the `color-mix` reftest reference needs.
//!
//! `Element.animate({ backgroundColor: [from, to] }, { duration })` returns an
//! `Animation` with `pause()`, `cancel()`, and a `currentTime` accessor in
//! milliseconds. There is no playback and no other animated property.
//! `getComputedStyle(element).backgroundColor` is the used background: when a
//! paused animation has `currentTime` set, that is the interpolation at
//! `currentTime / duration`. Progress `0` is the first keyframe and `1` is the
//! second. A zero duration stays at progress `0`.
//!
//! The interpolation string is `color-mix(in srgb, <from>, <to> <percent>%)`,
//! parsed and resolved with [`ae_css::parse_color`] and [`ae_css::CssColor::resolve`].
//! `currentcolor` resolves against the element's inline `color`, walking
//! ancestors, or black when none is set. Stylesheet `color` rules are not read.

use ae_css::color::{Rgba, parse_color};
use ae_css::parser::{parse_declaration_list, serialize_component_values};
use ae_gc::{Gc, GcError, GcScope};

use super::exec_run::fail_gc;
use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_ORDINARY};
use crate::native::{
    DOM_CACHE_ROOT, N_WAAPI_ANIMATE, N_WAAPI_BACKGROUND_COLOR, N_WAAPI_CANCEL,
    N_WAAPI_CURRENT_TIME, N_WAAPI_CURRENT_TIME_SET, N_WAAPI_GET_COMPUTED_STYLE, N_WAAPI_PAUSE,
    def_accessor_pair, def_gc, make_fn,
};

const NODE_ELEMENT: u16 = 1;
const PAUSED: u32 = 1;
const TIME_SET: u32 = 2;
const CANCELLED: u32 = 4;
const ANIMATION_PROTO: &str = "waAnimationProto";
const COMPUTED_PROTO: &str = "waComputedProto";
const BRAND_ANIMATION: &str = "Animation";
const BRAND_COMPUTED: &str = "ComputedStyle";

/// Whether `id` is one of the Web Animations natives in this slice.
pub(crate) fn owns(id: u32) -> bool {
    (N_WAAPI_ANIMATE..=N_WAAPI_BACKGROUND_COLOR).contains(&id)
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
    scope.write_field(object, |cell| &cell.proto, Some(proto))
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
        N_WAAPI_GET_COMPUTED_STYLE => vm.get_computed_style(arg(0), args.len()),
        N_WAAPI_BACKGROUND_COLOR => vm.computed_background_color(this),
        _ => Err(host(format!("unknown web animation native {id}"))),
    }
}

struct Effect {
    from: String,
    to: String,
    duration: f64,
    current_time: f64,
    flags: u32,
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
        let name = self.scope.get(cell).map_err(fail_gc)?.name.clone();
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
        if view.name != BRAND_ANIMATION {
            return Ok(None);
        }
        Ok(Some(Effect {
            from: view.keys.first().cloned().unwrap_or_default(),
            to: view.keys.get(1).cloned().unwrap_or_default(),
            duration: view.number,
            current_time: view.length,
            flags: view.primitive_id,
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
        let mut colors = self.get_str(keyframes, "backgroundColor")?;
        if self.is_undefined(colors) {
            colors = self.get_str(keyframes, "background-color")?;
        }
        if !self.is_object(colors)? {
            return Err(self.type_error("backgroundColor keyframes must be an array of two colors"));
        }
        let from_value = self.get_str(colors, "0")?;
        let to_value = self.get_str(colors, "1")?;
        if self.is_undefined(from_value) || self.is_undefined(to_value) {
            return Err(self.type_error("backgroundColor keyframes must be an array of two colors"));
        }
        let from = self.to_string(from_value)?;
        let to = self.to_string(to_value)?;
        let duration = self.animation_duration(options)?;
        let proto = self.proto_named(ANIMATION_PROTO)?;
        let animation = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            BRAND_ANIMATION.clone_into(&mut cell.name);
            cell.text = element.to_string();
            cell.keys = vec![from, to];
            cell.number = duration;
            cell
        })?;
        let cache = self.dom_cache()?;
        self.set_str(
            cache,
            &animation_key(element),
            Val::from_cell(animation),
            true,
        )?;
        Ok(Val::from_cell(animation))
    }

    fn animation_duration(&mut self, options: Val<'gc>) -> Result<f64, Fail<'gc>> {
        if self.is_nullish(options) || !self.is_object(options)? {
            return Ok(0.0);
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
                object.primitive_id |= PAUSED;
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    fn animation_cancel(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.animation_cell(this)?;
        self.scope
            .mutate_cell(cell, |object, _| {
                object.primitive_id |= CANCELLED;
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    fn animation_current_time(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.animation_cell(this)?;
        let (flags, time) = {
            let view = self.scope.get(cell).map_err(fail_gc)?;
            (view.primitive_id, view.length)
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
                    object.primitive_id &= !TIME_SET;
                    object.length = 0.0;
                })
                .map_err(fail_gc)?;
            return Ok(Val::undef());
        }
        let time = self.to_number(value)?;
        self.scope
            .mutate_cell(cell, |object, _| {
                object.length = time;
                object.primitive_id |= TIME_SET;
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    fn get_computed_style(
        &mut self,
        element: Val<'gc>,
        argc: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if argc == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let handle = self.dom_node_argument(element)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_ELEMENT {
            return Err(self.type_error("parameter 1 is not of type 'Element'"));
        }
        let proto = self.proto_named(COMPUTED_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            BRAND_COMPUTED.clone_into(&mut cell.name);
            cell.text = handle.to_string();
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    fn computed_background_color(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let (name, text) = {
            let view = self.scope.get(cell).map_err(fail_gc)?;
            (view.name.clone(), view.text.clone())
        };
        if name != BRAND_COMPUTED {
            return Err(self.type_error("Illegal invocation"));
        }
        let handle = text
            .parse::<u64>()
            .map_err(|_| host("computed style holds a corrupt element handle"))?;
        let color = self.used_background(handle)?;
        self.new_string(&color)
    }

    fn used_background(&mut self, element: u64) -> Result<String, Fail<'gc>> {
        let cache = self.dom_cache()?;
        let stored = self.get_str(cache, &animation_key(element))?;
        if let Some(effect) = self.read_effect(stored)?
            && effect.flags & CANCELLED == 0
            && effect.flags & PAUSED != 0
            && effect.flags & TIME_SET != 0
        {
            let (current, current_spec) = self.current_color(element)?;
            if let Some(color) = interpolate(
                &effect.from,
                &effect.to,
                effect.current_time,
                effect.duration,
                current,
                &current_spec,
            ) {
                return Ok(color);
            }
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

fn animation_key(element: u64) -> String {
    format!("wa{element}")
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
    current_time: f64,
    duration: f64,
    current: Rgba,
    current_spec: &str,
) -> Option<String> {
    let from_baked = bake_keyframe(from, current_spec, current);
    let to_baked = bake_keyframe(to, current_spec, current);
    let progress = effect_progress(current_time, duration);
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
