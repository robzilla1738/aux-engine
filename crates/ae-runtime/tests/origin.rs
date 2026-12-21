//! `Origin` Web IDL surface and real origin comparison/factory behavior.
//!
//! Spec: WHATWG HTML §7.5 (`Origin` interface) and WHATWG URL §4.5.

use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn window() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    Ok(window)
}

fn assert_eval(window: &mut WindowProxy, source: &str, expected: &str) -> TestResult {
    let actual = window.eval(source)?.value;
    assert_eq!(actual, expected, "{source}");
    Ok(())
}

#[test]
fn origin_idl_surface_matches_webidl() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "typeof Origin === 'function' && Origin.length === 0 \
         && Origin.name === 'Origin' \
         && Object.getOwnPropertyDescriptor(Origin, 'prototype').writable === false \
         && typeof Origin.from === 'function' && Origin.from.length === 1 \
         && Object.getOwnPropertyDescriptor(Origin, 'from').enumerable === true \
         && Object.getOwnPropertyDescriptor(Origin.prototype, 'opaque').enumerable === true \
         && typeof Object.getOwnPropertyDescriptor(Origin.prototype, 'opaque').get === 'function' \
         && typeof Object.getOwnPropertyDescriptor(Origin.prototype, 'opaque').set === 'undefined' \
         && typeof Origin.prototype.isSameOrigin === 'function' \
         && Origin.prototype.isSameOrigin.length === 1 \
         && typeof Origin.prototype.isSameSite === 'function' \
         && Origin.prototype.isSameSite.length === 1 \
         && Object.getPrototypeOf(new Origin()) === Origin.prototype \
         && (function () { try { Origin(); return false; } catch (e) { return e instanceof TypeError; } })() \
         && (function () { try { Origin.from(); return false; } catch (e) { return e instanceof TypeError; } })() \
         && (function () { try { new Origin().isSameOrigin(); return false; } catch (e) { return e instanceof TypeError; } })() \
         && (function () { try { new Origin().isSameSite(); return false; } catch (e) { return e instanceof TypeError; } })()",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var o = new Origin(); \
         var bad = 0; \
         try { o.isSameOrigin({}); } catch (e) { if (e instanceof TypeError) bad++; } \
         try { o.isSameSite({}); } catch (e) { if (e instanceof TypeError) bad++; } \
         try { Origin.prototype.opaque.call({}); } catch (e) { if (e instanceof TypeError) bad++; } \
         bad === 3",
        "true",
    )?;
    Ok(())
}

#[test]
fn opaque_origins_are_unique_but_self_equal() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var a = new Origin(); var b = new Origin(); \
         a.opaque === true && b.opaque === true \
           && a.isSameOrigin(a) === true && a.isSameSite(a) === true \
           && a.isSameOrigin(b) === false && a.isSameSite(b) === false",
        "true",
    )?;
    Ok(())
}

#[test]
fn tuple_origins_compare_schemefully_same_origin_and_same_site() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var a = Origin.from('https://a.example'); \
         var aSub = Origin.from('https://a.a.example'); \
         var bSub = Origin.from('https://b.a.example'); \
         var b = Origin.from('https://b.example'); \
         var http = Origin.from('http://a.example'); \
         var aPort = Origin.from('https://a.example:443'); \
         var httpsPort = Origin.from('https://a.example:123'); \
         a.opaque === false \
           && a.isSameOrigin(a) === true \
           && a.isSameOrigin(aSub) === false \
           && a.isSameOrigin(http) === false \
           && a.isSameOrigin(aPort) === true \
           && a.isSameOrigin(httpsPort) === false \
           && a.isSameSite(aSub) === true \
           && aSub.isSameSite(bSub) === true \
           && a.isSameSite(b) === false \
           && a.isSameSite(http) === false \
           && http.isSameOrigin(httpsPort) === false",
        "true",
    )?;
    Ok(())
}

#[test]
fn origin_from_urls_objects_globals_and_anchors() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var opaqueA = Origin.from('data:text/plain,opaque'); \
         var opaqueB = Origin.from('data:text/plain,opaque'); \
         opaqueA.opaque === true && opaqueB.opaque === true \
           && opaqueA.isSameOrigin(opaqueB) === false \
           && opaqueA.isSameOrigin(Origin.from(opaqueA)) === true \
           && Origin.from(Origin.from('https://site.example')).isSameOrigin(Origin.from('https://site.example')) === true",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var fromUrl = Origin.from(new URL('https://url.example:443/path')); \
         fromUrl.opaque === false && fromUrl.isSameOrigin(Origin.from('https://url.example')) === true \
           && (function () { try { Origin.from(new URL('not-valid')); return false; } \
                catch (e) { return e instanceof TypeError; } })()",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var globalOrigin = Origin.from(window); \
         globalOrigin instanceof Origin \
           && Origin.from(window) instanceof Origin \
           && (function () { try { Origin.from(''); return false; } catch (e) { return e instanceof TypeError; } })() \
           && (function () { try { Origin.from('not-valid'); return false; } catch (e) { return e instanceof TypeError; } })() \
           && (function () { try { Origin.from(1); return false; } catch (e) { return e instanceof TypeError; } })() \
           && (function () { try { Origin.from({}); return false; } catch (e) { return e instanceof TypeError; } })() \
           && (function () { try { Origin.from(null); return false; } catch (e) { return e instanceof TypeError; } })() \
           && (function () { try { Origin.from(undefined); return false; } catch (e) { return e instanceof TypeError; } })()",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var a = document.createElement('a'); \
         var invalidNoHref = (function () { try { Origin.from(a); return false; } \
           catch (e) { return e instanceof TypeError; } })(); \
         a.setAttribute('href', 'https://anchor.example/path'); \
         var fromAnchor = Origin.from(a); \
         a.setAttribute('href', 'data:text/plain,opaque'); \
         var opaque1 = Origin.from(a); var opaque2 = Origin.from(a); \
         var area = document.createElement('area'); \
         area.setAttribute('href', 'https://anchor.example/other'); \
         var div = document.createElement('div'); \
         div.setAttribute('href', 'https://anchor.example/'); \
         invalidNoHref && fromAnchor.isSameOrigin(Origin.from('https://anchor.example')) \
           && opaque1.opaque === true && opaque1.isSameOrigin(opaque2) === false \
           && Origin.from(area).isSameOrigin(fromAnchor) === true \
           && (function () { try { Origin.from(div); return false; } \
                catch (e) { return e instanceof TypeError; } })()",
        "true",
    )?;
    Ok(())
}
