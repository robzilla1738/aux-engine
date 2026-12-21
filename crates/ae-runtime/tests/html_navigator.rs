//! Navigator mixins, `UserActivation`, plugin arrays, and `External`
//! regression tests.
//!
//! Spec: WHATWG HTML §8.8.1 (`NavigatorID`, `NavigatorLanguage`,
//! `NavigatorOnLine`, `NavigatorContentUtils`, `NavigatorCookies`,
//! `NavigatorPlugins`), §8.8.2 (`PluginArray`, `Plugin`, `MimeTypeArray`,
//! `MimeType`), §8.8.3 (`External`), and §7.4.4 (`UserActivation`).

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
fn navigator_idl_surface_and_legacy_values() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var attributes = ['appCodeName','appName','appVersion','platform','product', \
           'productSub','userAgent','vendor','vendorSub','oscpu','language','languages', \
           'onLine','cookieEnabled','plugins','mimeTypes','pdfViewerEnabled', \
           'hardwareConcurrency','userActivation','webdriver','maxTouchPoints']; \
         var surface = attributes.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(Navigator.prototype, name); \
           return !!d && d.enumerable === true && typeof d.get === 'function'; \
         }); \
         var methods = [['taintEnabled',0],['registerProtocolHandler',2], \
           ['unregisterProtocolHandler',2],['javaEnabled',0]]; \
         surface = surface && methods.every(function (row) { \
           var d = Object.getOwnPropertyDescriptor(Navigator.prototype, row[0]); \
           return !!d && d.enumerable === true && typeof d.value === 'function' \
             && d.value.length === row[1]; \
         }); \
         var wrong = 0; \
         try { Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent').get.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         try { Object.getOwnPropertyDescriptor(Navigator.prototype, 'onLine').get.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         var navDesc = Object.getOwnPropertyDescriptor(window, 'navigator'); \
         surface = surface && navigator instanceof Navigator \
           && typeof navDesc.get === 'function' && navDesc.enumerable === true \
           && Object.getPrototypeOf(Navigator.prototype) === Object.prototype; \
         var values = navigator.appCodeName === 'Mozilla' \
           && navigator.appName === 'Netscape' \
           && navigator.appVersion.indexOf('AuxEngine') !== -1 \
           && navigator.userAgent.indexOf('AuxEngine') !== -1 \
           && navigator.platform === 'MacIntel' && navigator.product === 'Gecko' \
           && navigator.productSub === '20030107' && navigator.vendor === '' \
           && navigator.vendorSub === '' && navigator.oscpu === '' \
           && navigator.language === 'en-US' \
           && Array.isArray(navigator.languages) \
           && navigator.languages.length === 2 \
           && navigator.languages[0] === 'en-US' && navigator.languages[1] === 'en' \
           && navigator.languages === navigator.languages \
           && navigator.onLine === true && navigator.cookieEnabled === true \
           && navigator.hardwareConcurrency === 4 && navigator.webdriver === false \
           && navigator.maxTouchPoints === 0 && navigator.pdfViewerEnabled === false \
           && navigator.taintEnabled() === false && navigator.javaEnabled() === false; \
         surface && wrong === 2 && values",
        "true",
    )?;
    Ok(())
}

#[test]
fn user_activation_and_plugin_arrays_are_real_objects() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var ua = navigator.userActivation; \
         var uaOk = ua instanceof UserActivation && ua === navigator.userActivation \
           && ua.hasBeenActive === false && ua.isActive === false \
           && UserActivation.length === 0; \
         var uaWrong = 0; \
         try { Object.getOwnPropertyDescriptor(UserActivation.prototype, 'isActive').get.call({}); } \
         catch (e) { if (e instanceof TypeError) uaWrong++; } \
         var plugins = navigator.plugins; \
         var pluginOk = plugins instanceof PluginArray && plugins === navigator.plugins \
           && plugins.length === 0 && plugins.item(0) === null \
           && plugins.namedItem('missing') === null && plugins.refresh() === undefined \
           && PluginArray.length === 0; \
         var mimes = navigator.mimeTypes; \
         var mimeOk = mimes instanceof MimeTypeArray && mimes === navigator.mimeTypes \
           && mimes.length === 0 && mimes.item(0) === null \
           && mimes.namedItem('text/plain') === null && MimeTypeArray.length === 0; \
         var pluginProto = ['name','description','filename','length','item','namedItem']; \
         var mimeProto = ['type','description','suffixes','enabledPlugin']; \
         var protoOk = pluginProto.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(Plugin.prototype, name); \
           return !!d && d.enumerable === true; \
         }) && mimeProto.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(MimeType.prototype, name); \
           return !!d && d.enumerable === true; \
         }); \
         var wrong = 0; \
         try { PluginArray.prototype.refresh.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         try { Object.getOwnPropertyDescriptor(Plugin.prototype, 'name').get.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         uaOk && uaWrong === 1 && pluginOk && mimeOk && protoOk && wrong === 2",
        "true",
    )?;
    Ok(())
}

#[test]
fn protocol_handlers_and_external_interface_work() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var ok = true; \
         var syntax = 0; \
         try { navigator.registerProtocolHandler('bad scheme:', 'https://x/?q=%s'); } \
         catch (e) { if (e.name === 'SyntaxError') syntax++; } \
         try { navigator.registerProtocolHandler('web+foo', 'https://x/'); } \
         catch (e) { if (e.name === 'SyntaxError') syntax++; } \
         var missing = 0; \
         try { navigator.registerProtocolHandler('web+foo'); } \
         catch (e) { if (e instanceof TypeError) missing++; } \
         navigator.registerProtocolHandler('web+foo', 'https://x/?q=%s'); \
         navigator.registerProtocolHandler('web+foo', 'https://x/?q=%s'); \
         navigator.unregisterProtocolHandler('web+foo', 'https://x/?q=%s'); \
         var gone = 0; \
         try { navigator.unregisterProtocolHandler('web+foo', 'https://x/?q=%s'); } \
         catch (e) { if (e.name === 'NotFoundError') gone++; } \
         var external = window.external; \
         var externalDesc = Object.getOwnPropertyDescriptor(window, 'external'); \
         var externalOk = external instanceof External \
           && typeof externalDesc.get === 'function' && externalDesc.enumerable === true \
           && external.AddSearchProvider() === undefined \
           && external.IsSearchProviderInstalled() === undefined \
           && External.length === 0 \
           && ['AddSearchProvider','IsSearchProviderInstalled'].every(function (name) { \
             var d = Object.getOwnPropertyDescriptor(External.prototype, name); \
             return !!d && d.enumerable === true && d.value.length === 0; \
           }); \
         var wrong = 0; \
         try { External.prototype.AddSearchProvider.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         syntax === 2 && missing === 1 && gone === 1 && externalOk && wrong === 1",
        "true",
    )?;
    Ok(())
}
