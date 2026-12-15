//! End-to-end `Range`/`StaticRange` bridge over the real `ae-dom` document.
//!
//! Spec: WHATWG DOM §5.2 (boundary points), §5.5 (`StaticRange`), §5.6 (live
//! ranges and the `Range` algorithms), and §5.7 (`StaticRange`'s getters). Each
//! test drives the JavaScript surface and then reads the same tree through
//! [`ae_runtime::WindowProxy::document`], so a passing wrapper that mutated
//! nothing would still fail.

use ae_dom::Document;
use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn missing(what: &str) -> std::io::Error {
    std::io::Error::other(what.to_owned())
}

fn seeded_window() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window
        .set_document_html("<!DOCTYPE html><html><body><p id=host>Hello world</p></body></html>")?;
    Ok(window)
}

/// The `<p id=host>` element of a seeded window.
fn host(document: &Document) -> TestResult<ae_base::NodeSlot> {
    Ok(document
        .get_element_by_id("host")?
        .ok_or_else(|| missing("seeded document has no #host"))?)
}

fn text_of(document: &Document, node: ae_base::NodeSlot) -> TestResult<String> {
    Ok(document.text(node)?.to_owned())
}

fn child_nodes(
    document: &Document,
    parent: ae_base::NodeSlot,
) -> TestResult<Vec<ae_base::NodeSlot>> {
    let mut nodes = Vec::new();
    let mut cursor = document.first_child(parent)?;
    while let Some(node) = cursor {
        nodes.push(node);
        cursor = document.next_sibling(node)?;
    }
    Ok(nodes)
}

#[test]
fn live_range_boundaries_follow_tree_mutation() -> TestResult {
    let mut window = seeded_window()?;

    window.eval(
        "var host = document.getElementById('host');
         var text = host.firstChild;
         var range = document.createRange();
         range.setStart(text, 2);
         range.setEnd(text, 8);
         var initial = [range.toString(), range.collapsed,
                        range.startContainer === text, range.startOffset, range.endOffset,
                        range.commonAncestorContainer === text];
         var lead = document.createElement('em');
         host.insertBefore(lead, text);
         var afterInsert = [range.startContainer === text, range.startOffset,
                            range.endOffset, range.toString()];",
    )?;
    assert_eq!(
        window.eval("initial.join(',')")?.value,
        "llo wo,false,true,2,8,true"
    );
    // Inserting a sibling before the boundary node does not move a point that
    // names the text node itself.
    assert_eq!(
        window.eval("afterInsert.join(',')")?.value,
        "true,2,8,llo wo"
    );

    // Removing the boundary node runs §5.6's live range pre-remove steps.
    window.eval(
        "host.removeChild(text);
         var afterRemove = [range.startContainer === host, range.startOffset,
                            range.endOffset, range.collapsed, range.toString()];",
    )?;
    assert_eq!(
        window.eval("afterRemove.join(',')")?.value,
        "true,1,1,true,"
    );

    // Collapsing to a boundary and cloning keeps the two ranges independent.
    window.eval(
        "var other = document.createRange();
         other.selectNodeContents(host);
         var copy = other.cloneRange();
         other.collapse(true);
         var clones = [copy.startContainer === host, copy.startOffset, copy.endOffset,
                       other.startOffset, other.endOffset, copy !== other];",
    )?;
    assert_eq!(window.eval("clones.join(',')")?.value, "true,0,1,0,0,true");

    // The runtime tree agrees: the paragraph now holds only the inserted `<em>`.
    let document_ref = window.document().ok_or_else(|| missing("no document"))?;
    let document: &Document = &document_ref;
    let paragraph = host(document)?;
    let children = child_nodes(document, paragraph)?;
    assert_eq!(children.len(), 1, "the removed text node is gone");
    assert_eq!(document.node_name(children[0])?, "EM");
    Ok(())
}

#[test]
fn extract_clone_insert_and_surround_mutate_the_real_tree() -> TestResult {
    let mut window = seeded_window()?;

    window.eval(
        "var host = document.getElementById('host');
         var text = host.firstChild;
         var range = document.createRange();
         range.setStart(text, 5);
         range.setEnd(text, 11);
         var extracted = range.extractContents();
         var extractedState = [extracted.nodeType, extracted.textContent, host.textContent,
                               range.collapsed, range.startContainer === text, range.startOffset];
         var em = document.createElement('em');
         em.textContent = '!';
         range.insertNode(em);
         var insertedState = [host.textContent, host.childNodes.length,
                              host.childNodes[0].textContent, host.childNodes[1].nodeName,
                              host.childNodes[2].textContent, range.collapsed];",
    )?;
    assert_eq!(
        window.eval("extractedState.join(',')")?.value,
        "11, world,Hello,true,true,5"
    );
    assert_eq!(
        window.eval("insertedState.join(',')")?.value,
        "Hello!,3,Hello,EM,,false"
    );

    // `insertNode` split the start text at offset 5 and left the caret between
    // the two halves; the inserted element is the middle child.
    {
        let document_ref = window.document().ok_or_else(|| missing("no document"))?;
        let document: &Document = &document_ref;
        let paragraph = host(document)?;
        let children = child_nodes(document, paragraph)?;
        assert_eq!(children.len(), 3);
        assert_eq!(document.node_name(children[0])?, "#text");
        assert_eq!(text_of(document, children[0])?, "Hello");
        assert_eq!(document.node_name(children[1])?, "EM");
        assert_eq!(text_of(document, children[2])?, "");
    }

    // `surroundContents` wraps the selected text in a new element.
    window.eval(
        "var wrapHost = document.createElement('div');
         wrapHost.id = 'wrap-host';
         var wrapText = document.createTextNode('Hello world');
         wrapHost.appendChild(wrapText);
         document.body.appendChild(wrapHost);
         var wrappable = document.createRange();
         wrappable.selectNodeContents(wrapText);
         var bold = document.createElement('b');
         bold.id = 'wrap';
         wrappable.surroundContents(bold);
         var surrounded = [wrapHost.textContent, bold.textContent,
                           wrappable.startContainer === wrapHost,
                           wrappable.startOffset, wrappable.endOffset,
                           wrappable.toString()];",
    )?;
    assert_eq!(
        window.eval("surrounded.join(',')")?.value,
        "Hello world,Hello world,true,1,2,Hello world"
    );

    {
        let document_ref = window.document().ok_or_else(|| missing("no document"))?;
        let document: &Document = &document_ref;
        let bold = document
            .get_element_by_id("wrap")?
            .ok_or_else(|| missing("surroundContents inserted no wrapper"))?;
        assert_eq!(document.node_name(bold)?, "B");
        assert_eq!(document.text_content(bold)?, "Hello world");
        let wrap_host = document
            .get_element_by_id("wrap-host")?
            .ok_or_else(|| missing("no surround host"))?;
        assert_eq!(document.parent(bold)?, Some(wrap_host));
        assert!(child_nodes(document, wrap_host)?.contains(&bold));
    }

    // Cloned content arrives as a live fragment that accepts normal mutation.
    window.eval(
        "var source = document.getElementById('wrap-host');
         var cloneRange = document.createRange();
         cloneRange.selectNodeContents(source);
         var fragment = cloneRange.cloneContents();
         var target = document.createElement('section');
         target.appendChild(fragment);
         target.querySelector('b').textContent = 'wrapped';
         var cloned = [fragment.nodeType, fragment.childNodes.length, target.textContent,
                       target.innerHTML, target.querySelector('b').textContent];",
    )?;
    assert_eq!(
        window.eval("cloned.join(',')")?.value,
        "11,0,wrapped,<b id=\"wrap\">wrapped</b>,wrapped"
    );
    Ok(())
}

#[test]
fn static_range_keeps_the_points_it_was_built_with() -> TestResult {
    let mut window = seeded_window()?;

    window.eval(
        "var host = document.getElementById('host');
         var text = host.firstChild;
         var stat = new StaticRange({ startContainer: text, startOffset: 1,
                                      endContainer: text, endOffset: 5 });
         var before = [stat.startOffset, stat.endOffset, stat.collapsed];
         host.appendChild(document.createTextNode('tail'));
         host.removeChild(text);
         var after = [stat.startContainer === text, stat.startOffset, stat.endOffset,
                      stat.collapsed, text.parentNode === null,
                      stat instanceof StaticRange, stat instanceof Range];",
    )?;
    assert_eq!(window.eval("before.join(',')")?.value, "1,5,false");
    assert_eq!(
        window.eval("after.join(',')")?.value,
        "true,1,5,false,true,true,false"
    );

    // The live `Range` over the same points collapses out of the removed node,
    // which is exactly the difference §5.5 describes.
    window.eval(
        "var live = document.createRange();
         live.selectNodeContents(host.firstChild);
         var detached = host.firstChild;
         host.removeChild(detached);
         var moved = [live.startContainer === host, live.startOffset, live.collapsed];",
    )?;
    assert_eq!(window.eval("moved.join(',')")?.value, "true,0,true");
    Ok(())
}

#[test]
fn range_predicates_clone_and_compare_match_the_real_tree() -> TestResult {
    let mut window = seeded_window()?;

    window.eval(
        "var host = document.getElementById('host');
         var text = host.firstChild;
         var inner = document.createRange();
         inner.setStart(text, 2);
         inner.setEnd(text, 4);
         var points = [inner.comparePoint(text, 0), inner.comparePoint(text, 3),
                       inner.comparePoint(text, 11), inner.isPointInRange(text, 2),
                       inner.isPointInRange(text, 4), inner.isPointInRange(text, 5),
                       inner.intersectsNode(text), inner.toString()];",
    )?;
    // The last call must throw IndexSizeError, so it cannot be in the array.
    assert_eq!(
        window.eval("points.join(',')")?.value,
        "-1,0,1,true,true,false,true,ll"
    );
    assert_eq!(
        window
            .eval(
                "(function () { try { inner.comparePoint(text, 12); return 'no throw'; }
                  catch (error) { return error.name; } })()"
            )?
            .value,
        "IndexSizeError"
    );

    window.eval(
        "var outer = document.createRange();
         outer.selectNodeContents(text);
         var clone = outer.cloneRange();
         var compare = [outer.compareBoundaryPoints(Range.START_TO_START, clone),
                        outer.compareBoundaryPoints(Range.END_TO_END, clone),
                        outer.compareBoundaryPoints(Range.START_TO_END, clone),
                        outer.compareBoundaryPoints(Range.END_TO_START, clone)];
         var notSupported = (function () {
           try { outer.compareBoundaryPoints(7, clone); return 'no throw'; }
           catch (error) { return error.name; }
         })();",
    )?;
    assert_eq!(window.eval("compare.join(',')")?.value, "0,0,1,-1");
    assert_eq!(window.eval("notSupported")?.value, "NotSupportedError");

    // `deleteContents` trims both boundary text nodes in the real tree.
    window.eval(
        "var block = document.createElement('div');
         var first = document.createTextNode('ab');
         var bold = document.createElement('b');
         bold.textContent = 'cd';
         var last = document.createTextNode('ef');
         block.appendChild(first); block.appendChild(bold); block.appendChild(last);
         document.body.appendChild(block);
         block.id = 'block';
         var removable = document.createRange();
         removable.setStart(first, 1);
         removable.setEnd(last, 1);
         removable.deleteContents();
         var deleted = [block.textContent, block.childNodes.length, removable.collapsed];",
    )?;
    assert_eq!(window.eval("deleted.join(',')")?.value, "af,2,true");

    let document_ref = window.document().ok_or_else(|| missing("no document"))?;
    let document: &Document = &document_ref;
    let block = document
        .get_element_by_id("block")?
        .ok_or_else(|| missing("no trimmed div"))?;
    let children = child_nodes(document, block)?;
    assert_eq!(children.len(), 2);
    assert_eq!(text_of(document, children[0])?, "a");
    assert_eq!(text_of(document, children[1])?, "f");
    Ok(())
}

/// Spec: DOM Parsing & Serialization §6 / WHATWG HTML §13.5
/// (`Range.prototype.createContextualFragment`).
#[test]
fn create_contextual_fragment_respects_start_context_and_secondary_documents() -> TestResult {
    let mut window = seeded_window()?;
    assert_eq!(
        window
            .eval(
                "(function () {
                   // Default Document-rooted range uses HTML <body> context.
                   var r1 = document.createRange();
                   var f1 = r1.createContextualFragment('<span id=\"a\">hi</span><b>!</b>');
                   var bodyOk = f1.nodeType === 11
                     && f1.childNodes.length === 2
                     && f1.firstChild.tagName === 'SPAN'
                     && f1.firstChild.getAttribute('id') === 'a'
                     && f1.textContent === 'hi!';

                   // Table context parses <tr> inside <tbody> per HTML fragment parsing.
                   var table = document.createElement('table');
                   var r2 = document.createRange();
                   r2.selectNodeContents(table);
                   var f2 = r2.createContextualFragment('<tr><td>cell</td></tr>');
                   var tableOk = f2.firstChild && f2.firstChild.tagName === 'TBODY'
                     && f2.firstChild.firstChild.tagName === 'TR';

                   // Text-node start container uses its parent element as context.
                   var tr = document.createElement('tr');
                   var txt = document.createTextNode('');
                   tr.appendChild(txt);
                   var r3 = document.createRange();
                   r3.setStart(txt, 0);
                   var f3 = r3.createContextualFragment('<td>ok</td>');
                   var textParentOk = f3.firstChild && f3.firstChild.tagName === 'TD'
                     && f3.firstChild.textContent === 'ok';

                   // Secondary document range (createHTMLDocument) produces fragment owned by it.
                   var doc2 = document.implementation.createHTMLDocument('sub');
                   var r4 = doc2.createRange();
                   r4.selectNode(doc2.body);
                   var f4 = r4.createContextualFragment('<p>secondary</p>');
                   var secOk = f4.ownerDocument === doc2
                     && f4.firstChild.tagName === 'P'
                     && f4.firstChild.textContent === 'secondary';

                   // Missing argument throws TypeError.
                   var argErr = '';
                   try { r1.createContextualFragment(); } catch (e) { argErr = e.name; }

                   return [bodyOk, tableOk, textParentOk, secOk, argErr].join(',');
                 })()"
            )?
            .value,
        "true,true,true,true,TypeError"
    );
    Ok(())
}
