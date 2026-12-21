//! HTML `<dialog>` IDL method and state regression tests over the runtime host.
//!
//! Spec: WHATWG HTML §4.11 (the `dialog` element): `show()`, `showModal()`,
//! `close()`, `requestClose()`, `returnValue`, and `closedBy`.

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
fn dialog_idl_surface_has_expected_members() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var names = ['open','returnValue','closedBy','show','showModal','close','requestClose']; \
         names.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(HTMLDialogElement.prototype, name); \
           return !!d && d.enumerable === true && d.configurable === true; \
         }) \
         && HTMLDialogElement.prototype.show.length === 0 \
         && HTMLDialogElement.prototype.showModal.length === 0 \
         && HTMLDialogElement.prototype.close.length === 0 \
         && HTMLDialogElement.prototype.requestClose.length === 0 \
         && typeof Object.getOwnPropertyDescriptor(HTMLDialogElement.prototype, 'returnValue').set === 'function' \
         && typeof Object.getOwnPropertyDescriptor(HTMLDialogElement.prototype, 'closedBy').set === 'function'",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var dialog = document.createElement('dialog'); \
         var div = document.createElement('div'); \
         var errors = 0; \
         ['show','showModal','close','requestClose'].forEach(function (name) { \
           try { HTMLDialogElement.prototype[name].call(div); } catch (e) { if (e instanceof TypeError) errors++; } \
         }); \
         try { Object.getOwnPropertyDescriptor(HTMLDialogElement.prototype, 'returnValue').get.call(div); } \
         catch (e) { if (e instanceof TypeError) errors++; } \
         errors === 5",
        "true",
    )?;
    Ok(())
}

#[test]
fn dialog_return_value_and_close_semantics() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var dialog = document.createElement('dialog'); \
         var initial = dialog.returnValue === ''; \
         dialog.returnValue = 'direct'; \
         var set = dialog.returnValue === 'direct'; \
         dialog.returnValue = null; \
         var nullText = dialog.returnValue === 'null'; \
         dialog.returnValue = 7; \
         var numberText = dialog.returnValue === '7'; \
         dialog.show(); \
         var opened = dialog.open === true && dialog.hasAttribute('open'); \
         dialog.close('from close'); \
         var closedOk = dialog.open === false && !dialog.hasAttribute('open') \
           && dialog.returnValue === 'from close'; \
         dialog.returnValue = 'keep no arg'; \
         dialog.show(); \
         dialog.close(); \
         var noArg = dialog.returnValue === 'keep no arg'; \
         dialog.returnValue = 'keep undefined'; \
         dialog.show(); \
         dialog.close(undefined); \
         var undefinedArg = dialog.returnValue === 'keep undefined'; \
         dialog.returnValue = 'keep no-op'; \
         dialog.close('ignored'); \
         var closedNoop = dialog.returnValue === 'keep no-op'; \
         dialog.show(); \
         dialog.close(null); \
         var nullArg = dialog.returnValue === 'null'; \
         initial && set && nullText && numberText && opened && closedOk && noArg \
           && undefinedArg && closedNoop && nullArg",
        "true",
    )?;
    Ok(())
}

#[test]
fn dialog_modal_request_close_and_closed_by_state() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var disconnected = document.createElement('dialog'); \
         var disconnectedError = ''; \
         try { disconnected.showModal(); } catch (e) { disconnectedError = e.name; } \
         var dialog = document.createElement('dialog'); \
         document.body.appendChild(dialog); \
         var defaultClosedBy = dialog.closedBy === 'none'; \
         dialog.closedBy = 'bogus'; \
         var bogus = dialog.closedBy === 'none' && dialog.getAttribute('closedby') === 'bogus'; \
         dialog.closedBy = 'any'; \
         var explicit = dialog.closedBy === 'any' && dialog.getAttribute('closedby') === 'any'; \
         dialog.closedBy = 'closerequest'; \
         var requestOnly = dialog.closedBy === 'closerequest'; \
         dialog.show(); \
         var nonModal = dialog.open === true && dialog.closedBy === 'closerequest'; \
         var alreadyNonModal = false; \
         try { dialog.showModal(); } catch (e) { alreadyNonModal = e.name === 'InvalidStateError'; } \
         dialog.close(); \
         dialog.showModal(); \
         var modal = dialog.open === true && dialog.getAttribute('open') === ''; \
         dialog.showModal(); \
         var repeatedModal = dialog.open === true; \
         dialog.requestClose('requested'); \
         var requested = dialog.open === false && dialog.returnValue === 'requested'; \
         disconnectedError === 'InvalidStateError' && defaultClosedBy && bogus && explicit \
           && requestOnly && nonModal && alreadyNonModal && modal && repeatedModal && requested",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var dialog = document.createElement('dialog'); \
         document.body.appendChild(dialog); \
         dialog.setAttribute('closedby', 'any'); \
         dialog.showModal(); \
         var any = dialog.closedBy === 'any'; \
         dialog.removeAttribute('closedby'); \
         var autoModal = dialog.closedBy === 'closerequest'; \
         dialog.close(); \
         dialog.show(); \
         var autoNonModal = dialog.closedBy === 'none'; \
         any && autoModal && autoNonModal",
        "true",
    )?;
    Ok(())
}
