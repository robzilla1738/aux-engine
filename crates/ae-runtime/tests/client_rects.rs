//! CSSOM View §6 and Geometry Interfaces §4 through the document realm.

use std::error::Error;

use ae_runtime::EventLoop;

fn evaluate(script: &str) -> Result<String, Box<dyn Error>> {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    event_loop.window().set_document_html(
        "<!doctype html><style>body { margin:0 }</style><div id='box' style='width:32px;height:16px'></div>",
    )?;
    Ok(event_loop.window().eval(script)?.value)
}

#[test]
fn rectangles_are_ordered_indexed_snapshots() -> Result<(), Box<dyn Error>> {
    let result = evaluate(
        r"
        var el = document.getElementById('box');
        var list = el.getClientRects(), rect = list[0];
        var keys = Object.keys(list);
        var descriptor = Object.getOwnPropertyDescriptor(list, '0');
        el.style.width = '64px';
        var fresh = el.getClientRects();
        [list.length, list.item(0) === rect, list.item(4294967296) === rect,
         list.item(-1) === null, list[1] === undefined, Array.from(list)[0] === rect,
         list[Symbol.iterator] === Array.prototype.values,
         keys.join(','), descriptor.enumerable, descriptor.writable, descriptor.configurable,
         delete list[0], Reflect.defineProperty(list, '0', {value:42}), list[0] === rect,
         rect.width, rect.height, rect.left, rect.top, rect.right, rect.bottom,
         fresh !== list, fresh[0].width].join('|')
    ",
    )?;
    assert_eq!(
        result,
        "1|true|true|true|true|true|true|0|true|false|true|false|false|true|32|16|0|0|32|16|true|64"
    );
    Ok(())
}

#[test]
fn rect_list_brand_and_required_arguments() -> Result<(), Box<dyn Error>> {
    let result = evaluate(
        r"
        var list = document.getElementById('box').getClientRects();
        var proto = DOMRectList.prototype;
        function rejects(fn) {
            try { fn(); return false; } catch(e) { return e instanceof TypeError; }
        }
        [list instanceof DOMRectList, Object.getPrototypeOf(list) === proto,
         Object.prototype.toString.call(list), list.constructor === DOMRectList,
         rejects(() => new DOMRectList()), rejects(() => list.item()),
         rejects(() => proto.item.call(Object.create(proto), 0)),
         rejects(() => Object.getOwnPropertyDescriptor(proto, 'length').get.call({})),
         rejects(() => Element.prototype.getClientRects.call(document))].join('|')
    ",
    )?;
    assert_eq!(
        result,
        "true|true|[object DOMRectList]|true|true|true|true|true|true"
    );
    Ok(())
}

#[test]
fn hidden_and_detached_elements_have_empty_lists() -> Result<(), Box<dyn Error>> {
    let result = evaluate(
        r"
        var box = document.getElementById('box');
        box.style.display = 'none';
        var hidden = box.getClientRects();
        var detached = document.createElement('div').getClientRects();
        [hidden.length, hidden.item(0) === null, hidden[0] === undefined,
         detached.length, Array.from(detached).length, hidden !== detached].join('|')
    ",
    )?;
    assert_eq!(result, "0|true|true|0|0|true");
    Ok(())
}

#[test]
fn anonymous_items_do_not_add_container_rectangles() -> Result<(), Box<dyn Error>> {
    let result = evaluate(
        r"
        var box = document.getElementById('box');
        box.style.display = 'flex';
        box.innerHTML = 'A<div>B</div>C';
        var flex = box.getClientRects();
        box.style.display = 'grid';
        var grid = box.getClientRects();
        box.style.display = 'table';
        var table = box.getClientRects();
        [flex.length, grid.length, table.length].join('|')
    ",
    )?;
    assert_eq!(result, "1|1|1");
    Ok(())
}
