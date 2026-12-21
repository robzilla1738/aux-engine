//! `DataTransfer`, `DataTransferItemList`, `DataTransferItem`, and
//! `DragEvent.dataTransfer` regression tests.
//!
//! Spec: WHATWG HTML §6.11 (`DataTransfer`, `DataTransferItemList`,
//! `DataTransferItem`) and §6.11.5 (`DragEvent.dataTransfer`).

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
fn data_transfer_idl_surface() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var dtAttrs = ['dropEffect','effectAllowed','items','types','files']; \
         var itemAttrs = ['kind','type']; \
         var listAttrs = ['length']; \
         var surface = dtAttrs.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(DataTransfer.prototype, name); \
           return !!d && d.enumerable === true; \
         }) && itemAttrs.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(DataTransferItem.prototype, name); \
           return !!d && d.enumerable === true; \
         }) && listAttrs.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(DataTransferItemList.prototype, name); \
           return !!d && d.enumerable === true; \
         }); \
         var dtMethods = [['setDragImage',3],['getData',1],['setData',2],['clearData',0]]; \
         surface = surface && dtMethods.every(function (row) { \
           var d = Object.getOwnPropertyDescriptor(DataTransfer.prototype, row[0]); \
           return !!d && d.enumerable === true && typeof d.value === 'function' \
             && d.value.length === row[1]; \
         }); \
         var listMethods = [['add',1],['remove',1],['clear',0]]; \
         surface = surface && listMethods.every(function (row) { \
           var d = Object.getOwnPropertyDescriptor(DataTransferItemList.prototype, row[0]); \
           return !!d && d.enumerable === true && typeof d.value === 'function' \
             && d.value.length === row[1]; \
         }); \
         surface = surface && typeof DataTransfer === 'function' \
           && typeof DataTransferItemList === 'function' \
           && typeof DataTransferItem === 'function' \
           && typeof DataTransferItem.prototype.getAsString === 'function' \
           && typeof DataTransferItem.prototype.getAsFile === 'function' \
           && DataTransfer.length === 0 \
           && !!Object.getOwnPropertyDescriptor(DragEvent.prototype, 'dataTransfer'); \
         surface",
        "true",
    )?;
    Ok(())
}

#[test]
fn data_transfer_store_items_and_types() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var dt = new DataTransfer(); \
         var init = dt instanceof DataTransfer && dt.dropEffect === 'none' \
           && dt.effectAllowed === 'uninitialized'; \
         dt.dropEffect = 'copy'; dt.effectAllowed = 'copyMove'; \
         init = init && dt.dropEffect === 'copy' && dt.effectAllowed === 'copyMove'; \
         dt.dropEffect = 'bogus'; dt.effectAllowed = 'bogus'; \
         init = init && dt.dropEffect === 'copy' && dt.effectAllowed === 'copyMove'; \
         var items = dt.items; \
         var listOk = items instanceof DataTransferItemList && items === dt.items \
           && items.length === 0 && dt.getData('text') === '' \
           && Array.isArray(dt.types) && dt.types.length === 0 \
           && Object.isFrozen(dt.types) === true; \
         dt.setData('text', 'hello'); \
         var store = dt.getData('text') === 'hello' \
           && dt.getData('text/plain') === 'hello' && items.length === 1; \
         var item = items[0]; \
         var itemOk = item instanceof DataTransferItem && item.kind === 'string' \
           && item.type === 'text/plain' && item.getAsFile() === null; \
         dt.setData('text/plain', 'world'); \
         store = store && dt.getData('text/plain') === 'world' && items.length === 1; \
         dt.setData('URL', 'https://example.test/'); \
         var types = dt.types; \
         var typesOk = types.length === 2 && types[0] === 'text/plain' \
           && types[1] === 'text/uri-list' && Object.isFrozen(types) === true; \
         var added = items.add('bold', 'text/html'); \
         listOk = listOk && added instanceof DataTransferItem \
           && items.length === 3 && items[2] === added; \
         var sameItem = items.add('italic', 'text/html'); \
         listOk = listOk && sameItem === added && items.length === 3 \
           && added.getAsString; \
         items.remove(2); \
         listOk = listOk && items.length === 2 && items[1].type === 'text/uri-list'; \
         dt.clearData('text/plain'); \
         listOk = listOk && items.length === 1 && dt.getData('text/plain') === ''; \
         dt.setData('text/plain', 'again'); \
         dt.clearData(); \
         listOk = listOk && items.length === 0; \
         dt.setData('text/plain', 'third'); \
         items.clear(); \
         listOk = listOk && items.length === 0; \
         var files = dt.files; \
         var filesOk = files instanceof FileList && files === dt.files \
           && files.length === 0; \
         var image = document.createElement('div'); \
         var dragOk = dt.setDragImage(image, 3, -4) === undefined; \
         init && listOk && store && itemOk && typesOk && filesOk && dragOk",
        "true",
    )?;
    Ok(())
}

#[test]
fn drag_event_data_transfer_and_errors() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var dt = new DataTransfer(); \
         var ev = new DragEvent('dragstart', { dataTransfer: dt }); \
         var dragOk = ev instanceof DragEvent && ev.dataTransfer === dt \
           && new DragEvent('drag').dataTransfer === null; \
         var wrongInit = 0; \
         try { new DragEvent('drag', { dataTransfer: {} }); } \
         catch (e) { if (e instanceof TypeError) wrongInit++; } \
         var wrongGet = 0; \
         try { Object.getOwnPropertyDescriptor(DragEvent.prototype, 'dataTransfer').get.call({}); } \
         catch (e) { if (e instanceof TypeError) wrongGet++; } \
         var missing = 0; \
         var items = dt.items; \
         var calls = [ \
           function () { dt.getData(); }, \
           function () { dt.setData('text'); }, \
           function () { items.add(); }, \
           function () { items.remove(); }, \
           function () { dt.setDragImage(document.createElement('div'), 0); } ]; \
         calls.forEach(function (fn) { \
           try { fn(); } catch (e) { if (e instanceof TypeError) missing++; } \
         }); \
         var rangeError = 0; \
         try { items.remove(5); } \
         catch (e) { if (e.name === 'IndexSizeError') rangeError++; } \
         dragOk && wrongInit === 1 && wrongGet === 1 && missing === 5 && rangeError === 1",
        "true",
    )?;
    Ok(())
}
