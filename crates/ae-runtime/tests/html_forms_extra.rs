//! HTML form-associated and element-member regression tests over the runtime host.
//!
//! Spec: WHATWG HTML §4.10 (form controls, labels, selection, choices, meter,
//! progress, output, fieldset), §4.11 (`details`, `style`), §4.8.4 (`Image`),
//! and §4.8.8 (`Audio`).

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
fn forms_extra_idl_surface_and_named_constructors() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var checks = [ \
           [HTMLInputElement, ['labels','selectionStart','selectionEnd','selectionDirection','colorSpace','list','popoverTargetElement']], \
           [HTMLInputElement, ['select','setRangeText','setSelectionRange','showPicker']], \
           [HTMLTextAreaElement, ['labels','selectionStart','selectionEnd','selectionDirection','select','setRangeText','setSelectionRange']], \
           [HTMLSelectElement, ['length','selectedOptions','labels','showPicker']], \
           [HTMLButtonElement, ['labels','popoverTargetElement','commandForElement']], \
           [HTMLMeterElement, ['value','min','max','low','high','optimum','labels']], \
           [HTMLProgressElement, ['position','labels']], \
           [HTMLDataListElement, ['options']], \
           [HTMLDetailsElement, ['name']], \
           [HTMLOptGroupElement, ['disabled','label']], \
           [HTMLOptionElement, ['form']], \
           [HTMLLabelElement, ['form','control']], \
           [HTMLObjectElement, ['form','getSVGDocument']], \
           [HTMLFieldSetElement, ['elements']], \
           [HTMLMapElement, ['name','areas']], \
           [HTMLStyleElement, ['disabled']], \
           [HTMLOutputElement, ['form','labels']] ]; \
         checks.every(function (pair) { \
           var proto = pair[0].prototype; \
           return pair[1].every(function (name) { \
             var d = Object.getOwnPropertyDescriptor(proto, name); \
             return !!d && d.enumerable === true; \
           }); \
         }) \
         && typeof Audio === 'function' && Audio.name === 'Audio' && Audio.length === 0 \
         && Object.getPrototypeOf(Audio) === Function.prototype \
         && Object.getOwnPropertyDescriptor(Audio, 'prototype').value === HTMLAudioElement.prototype \
         && Object.getPrototypeOf(Image) === Function.prototype \
         && Object.getPrototypeOf(Option) === Function.prototype \
         && (function () { try { Audio(); return false; } catch (e) { return e instanceof TypeError; } })() \
         && (function () { try { return new Audio() instanceof HTMLAudioElement; } \
              catch (e) { return false; } })()",
        "true",
    )?;
    Ok(())
}

#[test]
fn labels_and_label_control_form_associate_live_tree_nodes() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var form = document.createElement('form'); document.body.appendChild(form); \
         var input = document.createElement('input'); input.id = 'field'; \
         var labelFor = document.createElement('label'); labelFor.htmlFor = 'field'; labelFor.textContent = 'For'; \
         var labelWrap = document.createElement('label'); labelWrap.appendChild(document.createTextNode('Wrap')); \
         labelWrap.appendChild(input); \
         form.appendChild(labelFor); form.appendChild(labelWrap); \
         var labels = input.labels; \
         var links = labels instanceof NodeList && labels.length === 2 \
           && labels[0] === labelFor && labels[1] === labelWrap; \
         var control = labelFor.control === input && labelWrap.control === input; \
         var formLinks = labelFor.form === form && labelWrap.form === form \
           && input.form === form; \
         var hidden = document.createElement('input'); hidden.type = 'hidden'; \
         var hiddenNull = hidden.labels === null; \
         var textarea = document.createElement('textarea'); \
         var taLabel = document.createElement('label'); taLabel.htmlFor = 'ta'; \
         textarea.id = 'ta'; document.body.appendChild(textarea); document.body.appendChild(taLabel); \
         var textareaLinks = textarea.labels.length === 1 && textarea.labels[0] === taLabel \
           && taLabel.control === textarea; \
         var meter = document.createElement('meter'); \
         var meterLabel = document.createElement('label'); meterLabel.appendChild(meter); \
         document.body.appendChild(meterLabel); \
         var progress = document.createElement('progress'); \
         var progressLabel = document.createElement('label'); progressLabel.htmlFor = 'p'; \
         progress.id = 'p'; document.body.appendChild(progress); document.body.appendChild(progressLabel); \
         var output = document.createElement('output'); var outLabel = document.createElement('label'); \
         outLabel.appendChild(output); document.body.appendChild(outLabel); \
         var others = meter.labels[0] === meterLabel && progress.labels[0] === progressLabel \
           && output.labels[0] === outLabel; \
         links && control && formLinks && hiddenNull && textareaLinks && others",
        "true",
    )?;
    Ok(())
}

#[test]
fn text_selection_and_set_range_text_work() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var ta = document.createElement('textarea'); \
         ta.value = 'abcdef'; \
         var initial = ta.selectionStart === 6 && ta.selectionEnd === 6 \
           && ta.selectionDirection === 'none'; \
         ta.setSelectionRange(1, 3, 'forward'); \
         var range = ta.selectionStart === 1 && ta.selectionEnd === 3 \
           && ta.selectionDirection === 'forward'; \
         ta.setSelectionRange(3, 1, 'backward'); \
         var swapped = ta.selectionStart === 1 && ta.selectionEnd === 3 \
           && ta.selectionDirection === 'backward'; \
         ta.selectionStart = 2; ta.selectionEnd = 5; ta.selectionDirection = 'forward'; \
         var bounds = ta.selectionStart === 2 && ta.selectionEnd === 5 \
           && ta.selectionDirection === 'forward'; \
         ta.select(); \
         var selected = ta.selectionStart === 0 && ta.selectionEnd === 6; \
         ta.setSelectionRange(1, 4); \
         ta.setRangeText('XY'); \
         var replaced = ta.value === 'aXYef' && ta.selectionStart === 3 && ta.selectionEnd === 3; \
         ta.setRangeText('Q', 0, 1, 'select'); \
         var selectMode = ta.value === 'QXYef' && ta.selectionStart === 0 && ta.selectionEnd === 1; \
         ta.setRangeText('Z', 0, 1, 'end'); \
         var endMode = ta.value === 'ZXYef' && ta.selectionStart === 1 && ta.selectionEnd === 1; \
         var input = document.createElement('input'); input.value = 'hello'; \
         input.setSelectionRange(2, 4, 'backward'); \
         var inputOk = input.selectionStart === 2 && input.selectionEnd === 4 \
           && input.selectionDirection === 'backward'; \
         input.setRangeText('LL', 2, 4, 'preserve'); \
         var inputText = input.value === 'heLLo'; \
         var checkbox = document.createElement('input'); checkbox.type = 'checkbox'; \
         var checkboxNull = checkbox.selectionStart === null; \
         var checkboxThrow = 0; \
         try { checkbox.setSelectionRange(0, 0); } catch (e) { if (e.name === 'InvalidStateError') checkboxThrow++; } \
         var indexError = 0; \
         try { ta.setRangeText('x', 5, 2); } catch (e) { if (e.name === 'IndexSizeError') indexError++; } \
         initial && range && swapped && bounds && selected && replaced && selectMode \
           && endMode && inputOk && inputText && checkboxNull && checkboxThrow === 1 \
           && indexError === 1",
        "true",
    )?;
    Ok(())
}

#[test]
fn select_options_collection_and_meter_progress_surfaces_work() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var select = document.createElement('select'); document.body.appendChild(select); \
         select.length = 3; \
         var added = select.options.length === 3 && select.length === 3; \
         select.options[0].value = 'a'; select.options[1].value = 'b'; select.options[2].value = 'c'; \
         select.options[1].selected = true; \
         var selected = select.selectedOptions.length === 1 \
           && select.selectedOptions[0] === select.options[1]; \
         select.length = 1; \
         var shrunk = select.options.length === 1; \
         select.length = 2; \
         var grown = select.options.length === 2; \
         var opt = new Option('Label', 'value', true, true); \
         var optionOk = opt instanceof HTMLOptionElement && opt.text === 'Label' \
           && opt.value === 'value' && opt.defaultSelected === true; \
         select.appendChild(opt); \
         opt.selected = false; \
         var optForm = opt.form === null; \
         var form = document.createElement('form'); document.body.appendChild(form); \
         form.appendChild(select); \
         var optForm2 = opt.form === form && select.form === form; \
         var pickerError = 0; \
         try { select.showPicker(); } catch (e) { if (e.name === 'NotAllowedError') pickerError++; } \
         var inputPicker = document.createElement('input'); \
         var inputPickerError = 0; \
         try { inputPicker.showPicker(); } catch (e) { if (e.name === 'NotAllowedError') inputPickerError++; } \
         var meter = document.createElement('meter'); \
         var meterDefaults = meter.min === 0 && meter.max === 1 && meter.value === 0 \
           && meter.low === 0 && meter.high === 1 && meter.optimum === 0; \
         meter.min = 2; meter.max = 10; meter.value = 5; meter.low = 3; meter.high = 8; meter.optimum = 4; \
         var meterSet = meter.min === 2 && meter.max === 10 && meter.value === 5 \
           && meter.low === 3 && meter.high === 8 && meter.optimum === 4 \
           && meter.getAttribute('value') === '5'; \
         var progress = document.createElement('progress'); \
         var noValue = progress.position === -1; \
         progress.max = 10; progress.value = 5; \
         var half = Math.abs(progress.position - 0.5) < 1e-9; \
         var datalist = document.createElement('datalist'); \
         var optionA = document.createElement('option'); var div = document.createElement('div'); \
         div.appendChild(document.createElement('option')); datalist.appendChild(optionA); datalist.appendChild(div); \
         var datalistOptions = datalist.options instanceof HTMLCollection \
           && datalist.options.length === 2 && datalist.options[0] === optionA; \
         added && selected && shrunk && grown && optionOk && optForm && optForm2 \
           && pickerError === 1 && inputPickerError === 1 && meterDefaults && meterSet \
           && noValue && half && datalistOptions",
        "true",
    )?;
    Ok(())
}

#[test]
fn reflected_members_element_references_and_audio_work() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var details = document.createElement('details'); details.name = 'group'; \
         var detailsOk = details.getAttribute('name') === 'group' && details.name === 'group'; \
         var group = document.createElement('optgroup'); group.disabled = true; group.label = 'g'; \
         var groupOk = group.hasAttribute('disabled') && group.label === 'g'; \
         var map = document.createElement('map'); map.name = 'm'; \
         var area = document.createElement('area'); map.appendChild(area); \
         var mapOk = map.name === 'm' && map.areas.length === 1 && map.areas[0] === area; \
         var fieldset = document.createElement('fieldset'); \
         var fInput = document.createElement('input'); var fText = document.createElement('textarea'); \
         var fDiv = document.createElement('div'); fDiv.appendChild(document.createElement('select')); \
         fieldset.appendChild(fInput); fieldset.appendChild(fText); fieldset.appendChild(fDiv); \
         var fieldsetOk = fieldset.elements instanceof HTMLCollection \
           && fieldset.elements.length === 3; \
         var object = document.createElement('object'); \
         var objectOk = object.form === null && object.getSVGDocument() === null; \
         var button = document.createElement('button'); \
         var target = document.createElement('div'); target.id = 't'; document.body.appendChild(target); \
         button.setAttribute('popovertarget', 't'); \
         var popoverOk = button.popoverTargetElement === target; \
         button.popoverTargetElement = null; \
         var popoverCleared = button.popoverTargetElement === null && !button.hasAttribute('popovertarget'); \
         button.commandForElement = target; \
         var commandOk = button.commandForElement === target \
           && button.getAttribute('commandfor') === 't'; \
         var input = document.createElement('input'); input.type = 'color'; \
         var colorDefault = input.colorSpace === 'limited-srgb'; \
         input.setAttribute('colorspace', 'blah'); \
         var colorBlah = input.colorSpace === 'limited-srgb'; \
         input.colorSpace = 'DISPLAY-P3'; \
         var colorP3 = input.colorSpace === 'display-p3' \
           && input.getAttribute('colorspace') === 'DISPLAY-P3'; \
         input.colorSpace = 'D\\u0131SPLAY-P3'; \
         var colorDotless = input.colorSpace === 'limited-srgb'; \
         var list = document.createElement('datalist'); list.id = 'list'; document.body.appendChild(list); \
         input.setAttribute('list', 'list'); \
         var listOk = input.list === list; \
         var audio = new Audio('clip.mp3'); \
         var audioOk = audio instanceof HTMLAudioElement \
           && audio.getAttribute('src') === 'clip.mp3'; \
         var image = new Image(12, 7); \
         var imageOk = image instanceof HTMLImageElement \
           && image.getAttribute('width') === '12' && image.getAttribute('height') === '7'; \
         detailsOk && groupOk && mapOk && fieldsetOk && objectOk && popoverOk \
           && popoverCleared && commandOk && colorDefault && colorBlah && colorP3 \
           && colorDotless && listOk && audioOk && imageOk",
        "true",
    )?;
    Ok(())
}
