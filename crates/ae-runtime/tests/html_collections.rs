//! HTML collection and list interfaces regression tests.
//!
//! Spec: WHATWG HTML §4.2.1 (`HTMLAllCollection`, `Document.all`), §4.10.4
//! (`RadioNodeList`, `HTMLFormControlsCollection.namedItem`), §4.10.7
//! (`HTMLOptionsCollection`), §2.7 (`DOMStringList`), and §7.2.4
//! (`Location.ancestorOrigins`, `Location.prototype.toString`).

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
fn collection_idl_surfaces_and_inheritance() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var ok = typeof HTMLOptionsCollection === 'function' \
           && typeof HTMLAllCollection === 'function' \
           && typeof RadioNodeList === 'function' \
           && typeof DOMStringList === 'function' \
           && Object.getPrototypeOf(HTMLOptionsCollection.prototype) === HTMLCollection.prototype \
           && Object.getPrototypeOf(HTMLOptionsCollection) === HTMLCollection \
           && Object.getPrototypeOf(RadioNodeList.prototype) === NodeList.prototype \
           && Object.getPrototypeOf(RadioNodeList) === NodeList \
           && Object.getPrototypeOf(HTMLAllCollection.prototype) === Object.prototype \
           && Object.getPrototypeOf(DOMStringList.prototype) === Object.prototype \
           && HTMLOptionsCollection.length === 0 \
           && HTMLAllCollection.length === 0 \
           && RadioNodeList.length === 0 \
           && DOMStringList.length === 0; \
         var checks = [ \
           [HTMLOptionsCollection, ['length','add','remove','selectedIndex'], [1,1]], \
           [HTMLAllCollection, ['length','namedItem','item'], [1,0]], \
           [RadioNodeList, ['value'], []], \
           [DOMStringList, ['length','item','contains'], [1,1]] ]; \
         ok = ok && checks.every(function (row) { \
           var proto = row[0].prototype; \
           return row[1].every(function (name) { \
             var d = Object.getOwnPropertyDescriptor(proto, name); \
             return !!d && d.enumerable === true; \
           }); \
         }); \
         ok = ok && HTMLOptionsCollection.prototype.add.length === 1 \
           && HTMLOptionsCollection.prototype.remove.length === 1 \
           && HTMLAllCollection.prototype.namedItem.length === 1 \
           && HTMLAllCollection.prototype.item.length === 0 \
           && DOMStringList.prototype.item.length === 1 \
           && DOMStringList.prototype.contains.length === 1 \
           && Object.getOwnPropertyDescriptor(Document.prototype, 'all').get instanceof Function \
           && typeof Location.prototype.toString === 'function'; \
         ok",
        "true",
    )?;
    Ok(())
}

#[test]
fn options_collection_add_remove_length_and_selected_index() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var select = document.createElement('select'); \
         document.body.appendChild(select); \
         var a = new Option('A', 'a'); var b = new Option('B', 'b'); a.id = 'a'; \
         select.appendChild(a); select.appendChild(b); \
         var opts = select.options; \
         var surface = opts instanceof HTMLOptionsCollection \
           && opts instanceof HTMLCollection && opts.length === 2 \
           && opts[0] === a && opts[1] === b \
           && opts.item(0) === a && opts.item(2) === null \
           && opts.namedItem('a') === a; \
         opts.add(new Option('C', 'c')); \
         var added = opts.length === 3 && select.options.length === 3 \
           && opts[2].value === 'c' && select.options[2].value === 'c'; \
         opts.add(new Option('X', 'x'), 1); \
         var inserted = opts.length === 4 && opts[1].value === 'x' \
           && opts[2] === b && opts[3].value === 'c'; \
         opts.remove(1); \
         var removed = opts.length === 3 && opts[1] === b \
           && opts[2].value === 'c' && opts[1].value === 'b'; \
         opts.length = 1; \
         var shrunk = opts.length === 1 && select.length === 1 && opts[0] === a; \
         opts.length = 3; \
         var grown = opts.length === 3 && select.length === 3 \
           && opts[1] instanceof HTMLOptionElement && opts[2] instanceof HTMLOptionElement; \
         opts[1].value = 'b2'; opts[2].value = 'c2'; \
         opts.selectedIndex = 2; \
         var selected = opts.selectedIndex === 2 && select.selectedIndex === 2 \
           && opts[2].selected === true; \
         opts.selectedIndex = 0; \
         var selectedZero = opts.selectedIndex === 0 && opts[0].selected === true; \
         select.selectedIndex = -1; \
         var cleared = opts.selectedIndex === -1 && select.selectedIndex === -1; \
         var missingAdd = 0, missingRemove = 0; \
         try { opts.add(); } catch (e) { if (e instanceof TypeError) missingAdd++; } \
         try { opts.remove(); } catch (e) { if (e instanceof TypeError) missingRemove++; } \
         surface && added && inserted && removed && shrunk && grown \
           && selected && selectedZero && cleared && missingAdd === 1 \
           && missingRemove === 1",
        "true",
    )?;
    Ok(())
}

#[test]
fn radio_node_list_tracks_checked_radio_value() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var form = document.createElement('form'); document.body.appendChild(form); \
         function radio(value) { \
           var input = document.createElement('input'); \
           input.setAttribute('type', 'radio'); input.setAttribute('name', 'choice'); \
           input.setAttribute('value', value); form.appendChild(input); return input; \
         } \
         var r1 = radio('a'); var r2 = radio('b'); \
         var list = form.elements.namedItem('choice'); \
         var isList = list instanceof RadioNodeList && list instanceof NodeList \
           && list.length === 2 && list[0] === r1 && list[1] === r2; \
         var empty = list.value === ''; \
         list.value = 'b'; \
         var chosen = list.value === 'b' && r2.checked === true && r1.checked === false; \
         list.value = 'a'; \
         var switched = list.value === 'a' && r1.checked === true && r2.checked === false; \
         list.value = 'missing'; \
         var unselected = list.value === '' && r1.checked === false && r2.checked === false; \
         var named = document.createElement('input'); named.setAttribute('name', 'solo'); \
         form.appendChild(named); \
         var solo = form.elements.namedItem('solo'); \
         var soloOk = solo === named && !(solo instanceof RadioNodeList); \
         var t1 = document.createElement('input'); t1.setAttribute('name', 'dup'); \
         var t2 = document.createElement('input'); t2.setAttribute('name', 'dup'); \
         form.appendChild(t1); form.appendChild(t2); \
         var dup = form.elements.namedItem('dup'); \
         var dupOk = dup instanceof RadioNodeList && dup.length === 2 \
           && dup[0] === t1 && dup[1] === t2 && dup.value === ''; \
         isList && empty && chosen && switched && unselected && soloOk && dupOk",
        "true",
    )?;
    Ok(())
}

#[test]
fn all_collection_and_document_all() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var first = document.createElement('div'); first.id = 'target'; \
         var second = document.createElement('span'); second.setAttribute('name', 'shared'); \
         var third = document.createElement('i'); third.setAttribute('name', 'shared'); \
         document.body.appendChild(first); document.body.appendChild(second); \
         document.body.appendChild(third); \
         var all = document.all; \
         var starCount = document.getElementsByTagName('*').length; \
         var surface = all instanceof HTMLAllCollection && all.length === starCount \
           && all[0] === document.documentElement \
           && all.item(0) === all[0] && all.item() === null \
           && all.namedItem('target') === first && all.target === first \
           && all.item('target') === first && all.item('99999') === null; \
         var shared = all.namedItem('shared'); \
         var multiple = shared instanceof HTMLCollection && shared.length === 2 \
           && shared[0] === second && shared[1] === third; \
         surface && multiple",
        "true",
    )?;
    Ok(())
}

#[test]
fn dom_string_list_from_location_ancestor_origins() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var list = location.ancestorOrigins; \
         var surface = list instanceof DOMStringList && list.length === 0 \
           && list.item(0) === null && list.contains('https://example.test') === false \
           && Object.prototype.toString.call(list) === '[object DOMStringList]'; \
         var same = location.ancestorOrigins === list; \
         var toStr = typeof Location.prototype.toString === 'function' \
           && location.toString() === location.href \
           && String(location) === location.href; \
         surface && same && toStr",
        "true",
    )?;
    Ok(())
}
