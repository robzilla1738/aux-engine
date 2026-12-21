//! End-to-end HTML constraint-validation bridge tests over the runtime DOM host.
//!
//! Spec: WHATWG HTML §4.10.21 (`ValidityState`, `willValidate`, `validity`,
//! `validationMessage`, `checkValidity`, `reportValidity`, `setCustomValidity`).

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
fn validity_state_and_control_validation_are_live() -> TestResult {
    let mut window = window()?;
    for (source, expected) in [
        (
            "typeof ValidityState === 'function' && ValidityState.length === 0 \
             && typeof Object.getOwnPropertyDescriptor(ValidityState.prototype, 'valueMissing').get === 'function' \
             && typeof Object.getOwnPropertyDescriptor(ValidityState.prototype, 'valid').get === 'function'",
            "true",
        ),
        (
            "var form = document.createElement('form'); \
             var input = document.createElement('input'); \
             input.required = true; \
             form.appendChild(input); \
             document.body.appendChild(form); \
             var events = 0; \
             var bubbles = null; \
             var cancelable = null; \
             input.addEventListener('invalid', function (event) { \
               events++; bubbles = event.bubbles; cancelable = event.cancelable; \
               event.preventDefault(); \
             }); \
             var initial = input.willValidate === true \
               && input.validity.valueMissing === true \
               && input.validity.valid === false \
               && input.validationMessage === '' \
               && input.checkValidity() === false \
               && events === 1 \
               && bubbles === false && cancelable === true \
               && input.reportValidity() === false \
               && events === 2; \
             input.value = 'ok'; \
             var afterValue = input.validity.valueMissing === false \
               && input.validity.valid === true \
               && input.checkValidity() === true \
               && input.reportValidity() === true \
               && events === 2; \
             input.setCustomValidity('bad value'); \
             var custom = input.validity.customError === true \
               && input.validity.valid === false \
               && input.validationMessage === 'bad value' \
               && input.checkValidity() === false \
               && events === 3; \
             input.setCustomValidity(''); \
             var cleared = input.validity.customError === false \
               && input.validationMessage === '' \
               && input.checkValidity() === true; \
             initial && afterValue && custom && cleared",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn constraint_flags_barred_controls_and_validation_errors() -> TestResult {
    let mut window = window()?;
    for (source, expected) in [
        (
            "var form = document.createElement('form'); \
             var email = document.createElement('input'); \
             email.type = 'email'; email.value = 'not-an-email'; \
             var pattern = document.createElement('input'); \
             pattern.pattern = '[0-9]+'; pattern.value = 'abc'; \
             var number = document.createElement('input'); \
             number.type = 'number'; number.min = '2'; number.max = '8'; number.step = '2'; number.value = '5'; \
             for (var control of [email, pattern, number]) form.appendChild(control); \
             var flags = email.validity.typeMismatch === true \
               && email.validity.valid === false \
               && pattern.validity.patternMismatch === true \
               && number.validity.stepMismatch === true \
               && number.validity.valid === false; \
             number.value = '9'; \
             var overflow = number.validity.rangeOverflow === true; \
             number.value = '1'; \
             var underflow = number.validity.rangeUnderflow === true; \
             flags && overflow && underflow",
            "true",
        ),
        (
            "var form = document.createElement('form'); \
             var input = document.createElement('input'); input.required = true; form.appendChild(input); \
             input.disabled = true; \
             var disabled = input.willValidate === false && input.checkValidity() === true; \
             input.disabled = false; input.readOnly = true; \
             var readonly = input.willValidate === false; \
             var hidden = document.createElement('input'); hidden.type = 'hidden'; \
             var barred = hidden.willValidate === false; \
             var state = input.validity; \
             var proto = input.validity; \
             disabled && readonly && barred \
               && state === proto \
               && state instanceof ValidityState \
               && Object.prototype.toString.call(state) === '[object ValidityState]'",
            "true",
        ),
        (
            "var form = document.createElement('form'); \
             var textarea = document.createElement('textarea'); textarea.required = true; \
             var select = document.createElement('select'); select.required = true; \
             var button = document.createElement('button'); \
             var fieldset = document.createElement('fieldset'); \
             var output = document.createElement('output'); \
             var object = document.createElement('object'); \
             for (var control of [textarea, select, button, fieldset, output, object]) form.appendChild(control); \
             var textareaMissing = textarea.validity.valueMissing === true \
               && textarea.checkValidity() === false; \
             var barred = fieldset.willValidate === false && fieldset.checkValidity() === true \
               && output.willValidate === false && output.checkValidity() === true \
               && object.willValidate === false && object.checkValidity() === true; \
             fieldset.setCustomValidity('x'); output.setCustomValidity('y'); object.setCustomValidity('z'); \
             textareaMissing && barred \
               && typeof button.setCustomValidity === 'function' \
               && typeof select.reportValidity === 'function'",
            "true",
        ),
        (
            "(function () { \
               var input = document.createElement('input'); \
               try { input.setCustomValidity(); return false; } \
               catch (e) { if (!(e instanceof TypeError)) return false; } \
               try { HTMLInputElement.prototype.checkValidity.call({}); return false; } \
               catch (e) { if (!(e instanceof TypeError)) return false; } \
               try { ValidityState(); return false; } \
               catch (e) { return e instanceof TypeError; } \
             })()",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}
