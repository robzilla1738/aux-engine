//! Default Web Storage interface exposure and host installation regression tests.
//!
//! Spec: WHATWG HTML §12.2.1–3 (`Storage`, `Window.localStorage`,
//! `Window.sessionStorage`) and Web IDL §3.7.3.

use ae_base::StoragePartitionId;
use ae_runtime::{StorageContext, WebStorageRuntime, WindowProxy};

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
fn storage_interface_exists_and_denies_without_backend() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var ok = typeof Storage === 'function' && Storage.length === 0 \
           && Storage.name === 'Storage' \
           && Object.getPrototypeOf(Storage.prototype) === Object.prototype; \
         var names = ['length','key','getItem','setItem','removeItem','clear']; \
         ok = ok && names.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(Storage.prototype, name); \
           return !!d && d.enumerable === true; \
         }); \
         var local = Object.getOwnPropertyDescriptor(window, 'localStorage'); \
         var session = Object.getOwnPropertyDescriptor(window, 'sessionStorage'); \
         ok = ok && typeof local.get === 'function' && local.enumerable === true \
           && typeof session.get === 'function' && session.enumerable === true; \
         var localError = 0, sessionError = 0; \
         try { window.localStorage; } catch (e) { if (e.name === 'SecurityError') localError++; } \
         try { window.sessionStorage; } catch (e) { if (e.name === 'SecurityError') sessionError++; } \
         ok && localError === 1 && sessionError === 1",
        "true",
    )?;
    Ok(())
}

#[test]
fn storage_backend_installs_after_dom_without_replacing_interface() -> TestResult {
    let mut window = window()?;
    let runtime = WebStorageRuntime::new(StoragePartitionId::new(1));
    let context: StorageContext = runtime.create_top_level_context("https://example.test/")?;
    window.install_web_storage(&context)?;
    assert_eval(
        &mut window,
        "var ok = typeof Storage === 'function' \
           && localStorage instanceof Storage && sessionStorage instanceof Storage \
           && localStorage === window.localStorage; \
         localStorage.setItem('k', 'v'); \
         sessionStorage.setItem('s', '1'); \
         ok = ok && localStorage.getItem('k') === 'v' \
           && localStorage.length === 1 && sessionStorage.getItem('s') === '1' \
           && sessionStorage.getItem('k') === null; \
         localStorage.removeItem('k'); localStorage.clear(); \
         ok && localStorage.length === 0",
        "true",
    )?;
    Ok(())
}
