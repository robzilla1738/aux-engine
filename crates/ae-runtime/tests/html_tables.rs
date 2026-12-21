//! HTML table DOM construction and collection regression tests over the runtime host.
//!
//! Spec: WHATWG HTML §4.9.1 (`HTMLTableElement`), §4.9.5–§4.9.7
//! (`HTMLTableSectionElement`), §4.8.8 (`HTMLTableRowElement`), and §4.9.9
//! (`HTMLTableCellElement` / `HTMLTableCellElement.cellIndex`).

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
fn table_idl_surface_has_webidl_members_and_lengths() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var names = ['caption','tHead','tFoot','tBodies','rows','createCaption','deleteCaption', \
                      'createTHead','deleteTHead','createTFoot','deleteTFoot','createTBody', \
                      'insertRow','deleteRow']; \
         names.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(HTMLTableElement.prototype, name); \
           return !!d && d.enumerable === true && d.configurable === true; \
         }) \
         && typeof Object.getOwnPropertyDescriptor(HTMLTableElement.prototype, 'caption').set === 'function' \
         && typeof Object.getOwnPropertyDescriptor(HTMLTableElement.prototype, 'tHead').set === 'function' \
         && typeof Object.getOwnPropertyDescriptor(HTMLTableElement.prototype, 'tFoot').set === 'function' \
         && typeof Object.getOwnPropertyDescriptor(HTMLTableElement.prototype, 'tBodies').set === 'undefined' \
         && HTMLTableElement.prototype.insertRow.length === 0 \
         && HTMLTableElement.prototype.deleteRow.length === 1 \
         && HTMLTableElement.prototype.createTBody.length === 0 \
         && HTMLTableSectionElement.prototype.insertRow.length === 0 \
         && HTMLTableSectionElement.prototype.deleteRow.length === 1 \
         && HTMLTableRowElement.prototype.insertCell.length === 0 \
         && HTMLTableRowElement.prototype.deleteCell.length === 1",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var td = document.createElement('td'); \
         var th = document.createElement('th'); \
         var tr = document.createElement('tr'); \
         var table = document.createElement('table'); \
         td.cellIndex === -1 && th.cellIndex === -1 \
           && tr.rowIndex === -1 && tr.sectionRowIndex === -1 \
           && table.rows instanceof HTMLCollection \
           && table.rows === table.rows \
           && table.tBodies instanceof HTMLCollection \
           && table.tBodies === table.tBodies \
           && table.caption === null && table.tHead === null && table.tFoot === null",
        "true",
    )?;
    Ok(())
}

#[test]
fn table_caption_and_sections_create_replace_and_remove() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var table = document.createElement('table'); \
         var text = document.createTextNode('  '); \
         table.appendChild(text); \
         var foreign = document.createElementNS('x', 'caption'); \
         table.appendChild(foreign); \
         var caption = table.createCaption(); \
         var createdFirst = table.firstChild === caption; \
         var captionIsHtml = caption instanceof HTMLTableCaptionElement; \
         var stable = table.createCaption() === caption; \
         table.deleteCaption(); \
         var keptForeign = foreign.parentNode === table && table.caption === null; \
         var replacement = document.createElement('caption'); \
         table.caption = replacement; \
         var assigned = table.caption === replacement && table.firstChild === replacement; \
         table.caption = null; \
         var removed = replacement.parentNode === null && table.caption === null; \
         var typeErrors = 0; \
         try { table.caption = document.createElement('div'); } catch (e) { if (e instanceof TypeError) typeErrors++; } \
         try { table.caption = document.createElementNS('x', 'caption'); } catch (e) { if (e instanceof TypeError) typeErrors++; } \
         var other = document.createElementNS('http://www.w3.org/1999/xhtml', 'foo:table'); \
         var prefixed = other.createCaption(); \
         createdFirst && captionIsHtml && stable && keptForeign && assigned && removed \
           && typeErrors === 2 && prefixed.prefix === null && other.firstChild === prefixed",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var outer = document.createElement('table'); \
         var caption = document.createElement('caption'); \
         var inner = document.createElement('table'); \
         caption.appendChild(inner); \
         var name = ''; \
         try { inner.caption = caption; } catch (e) { name = e.name; } \
         name === 'HierarchyRequestError' && inner.caption === null",
        "true",
    )?;
    Ok(())
}

#[test]
fn table_sections_and_bodies_follow_spec_ordering() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var table = document.createElement('table'); \
         var caption = document.createElement('caption'); \
         table.appendChild(caption); \
         var head = table.createTHead(); \
         var body = document.createElement('tbody'); \
         table.appendChild(body); \
         var headAfterCaption = head.previousSibling === caption && head.nextSibling === body; \
         table.deleteTHead(); \
         var recreated = table.createTHead(); \
         var placed = recreated.previousSibling === caption && recreated.nextSibling === body; \
         var bodyCount = table.tBodies.length; \
         var body2 = table.createTBody(); \
         var ordered = table.childNodes.length === 4 \
           && table.childNodes[2] === body && table.childNodes[3] === body2; \
         var foot = table.createTFoot(); \
         var appended = foot.parentNode === table && foot.previousSibling === body2; \
         table.tFoot = null; \
         var footGone = table.tFoot === null; \
         table.tFoot = foot; \
         var footBack = table.tFoot === foot && table.lastChild === foot; \
         var errors = []; \
         try { table.tHead = document.createElement('div'); } catch (e) { errors.push('T:' + e.name); } \
         try { table.tHead = document.createElement('tbody'); } catch (e) { errors.push('H:' + e.name); } \
         try { table.tFoot = document.createElement('thead'); } catch (e) { errors.push('F:' + e.name); } \
         headAfterCaption && placed && bodyCount === 1 && ordered && appended && footGone && footBack \
           && errors.join(',') === 'T:TypeError,H:HierarchyRequestError,F:HierarchyRequestError'",
        "true",
    )?;
    Ok(())
}

#[test]
fn table_rows_collection_is_live_in_spec_order() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var table = document.createElement('table'); \
         var head = table.appendChild(document.createElement('thead')); \
         var foot = table.appendChild(document.createElement('tfoot')); \
         var body = table.appendChild(document.createElement('tbody')); \
         var headRow = head.appendChild(document.createElement('tr')); headRow.id = 'head'; \
         var footRow = foot.appendChild(document.createElement('tr')); footRow.id = 'foot'; \
         var orphan = table.insertBefore(document.createElement('tr'), body); orphan.id = 'orphan'; \
         var bodyRow = body.appendChild(document.createElement('tr')); bodyRow.id = 'body'; \
         var ignoredDiv = table.appendChild(document.createElement('div')); \
         ignoredDiv.appendChild(document.createElement('tr')); \
         body.appendChild(document.createElementNS('x', 'tr')); \
         var rows = table.rows; \
         var same = table.rows === rows; \
         var order = rows.length === 4 && rows[0] === headRow && rows[1] === orphan \
           && rows[2] === bodyRow && rows[3] === footRow; \
         var named = rows.head === headRow && rows.namedItem('foot') === footRow; \
         body.removeChild(bodyRow); \
         var shrunk = rows.length === 3 && rows[2] === footRow; \
         body.appendChild(bodyRow); \
         var grown = rows.length === 4 && rows[2] === bodyRow; \
         table.removeChild(body); \
         var live = rows.length === 3 && rows[0] === headRow && rows[1] === orphan \
           && rows[2] === footRow; \
         same && order && named && shrunk && grown && live",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var tbody = document.createElement('tbody'); \
         var row1 = tbody.insertRow(); \
         var row2 = tbody.insertRow(); \
         var inserted = tbody.insertRow(0); \
         var rows = tbody.rows; \
         var order = rows.length === 3 && rows[0] === inserted && rows[1] === row1 && rows[2] === row2; \
         var bad = 0; \
         try { tbody.insertRow(4); } catch (e) { if (e.name === 'IndexSizeError') bad++; } \
         try { tbody.insertRow(-2); } catch (e) { if (e.name === 'IndexSizeError') bad++; } \
         try { tbody.deleteRow(3); } catch (e) { if (e.name === 'IndexSizeError') bad++; } \
         tbody.deleteRow(-1); \
         tbody.deleteRow(-1); \
         tbody.deleteRow(-1); \
         var emptyNoop = tbody.deleteRow(-1); \
         var emptyThrow = 0; \
         try { tbody.deleteRow(0); } catch (e) { if (e.name === 'IndexSizeError') emptyThrow++; } \
         order && bad === 3 && emptyNoop === undefined && emptyThrow === 1 && rows.length === 0",
        "true",
    )?;
    Ok(())
}

#[test]
fn table_row_cell_indices_and_errors_match_spec() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var table = document.createElement('table'); \
         var row = table.insertRow(); \
         var tbody = row.parentNode; \
         var cellA = row.insertCell(); \
         var cellB = row.insertCell(0); \
         var cellC = row.insertCell(1); \
         var ordered = row.cells.length === 3 && row.cells[0] === cellB \
           && row.cells[1] === cellC && row.cells[2] === cellA; \
         var indices = cellB.cellIndex === 0 && cellC.cellIndex === 1 && cellA.cellIndex === 2 \
           && row.rowIndex === 0 && row.sectionRowIndex === 0; \
         var text = document.createTextNode('x'); \
         row.appendChild(text); \
         var row2 = tbody.insertRow(0); \
         var shifted = row.rowIndex === 1 && row2.rowIndex === 0 \
           && row2.sectionRowIndex === 0 && row.sectionRowIndex === 1; \
         var bad = 0; \
         try { row.insertCell(4); } catch (e) { if (e.name === 'IndexSizeError') bad++; } \
         try { row.insertCell(-2); } catch (e) { if (e.name === 'IndexSizeError') bad++; } \
         try { row.deleteCell(3); } catch (e) { if (e.name === 'IndexSizeError') bad++; } \
         try { table.deleteRow(2); } catch (e) { if (e.name === 'IndexSizeError') bad++; } \
         row.deleteCell(-1); \
         var deleted = row.cells.length === 2 && cellA.parentNode === null; \
         var detached = document.createElement('tr'); \
         var detachedTd = document.createElement('td'); \
         var minusOne = detached.rowIndex === -1 && detached.sectionRowIndex === -1 \
           && detachedTd.cellIndex === -1; \
         var div = document.createElement('div'); \
         var divRow = div.appendChild(document.createElement('tr')); \
         var badParent = divRow.rowIndex === -1 && divRow.sectionRowIndex === -1; \
         ordered && indices && shifted && bad === 4 && deleted && minusOne && badParent",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var table = document.createElementNS('http://www.w3.org/1999/xhtml', 'foo:table'); \
         var row = table.insertRow(0); \
         var cell = row.insertCell(0); \
         var noPrefix = row.prefix === null && cell.prefix === null \
           && row.namespaceURI === 'http://www.w3.org/1999/xhtml' \
           && cell.namespaceURI === 'http://www.w3.org/1999/xhtml'; \
         var invalid = 0; \
         try { HTMLTableElement.prototype.caption.call(document.createElement('div')); } \
         catch (e) { if (e instanceof TypeError) invalid++; } \
         try { HTMLTableRowElement.prototype.insertCell.call(cell); } \
         catch (e) { if (e instanceof TypeError) invalid++; } \
         noPrefix && invalid === 2",
        "true",
    )?;
    Ok(())
}
