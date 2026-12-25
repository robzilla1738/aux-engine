//! A live collection keeps its members only until its tree changes.
//!
//! Spec: WHATWG DOM §4.8 (`NodeList`) and §4.9 (`HTMLCollection`).

use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn window() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.set_document_html(
        "<body><ul id=list><li class=a name=first>1</li><li>2</li></ul>\
         <table id=t><tbody><tr><td>x</td></tr></tbody></table><iframe></iframe></body>",
    )?;
    Ok(window)
}

fn check(window: &mut WindowProxy, source: &str, expected: &str) -> TestResult {
    let actual = window.eval(source)?.value;
    assert_eq!(actual, expected, "{source}");
    Ok(())
}

#[test]
fn every_way_of_changing_the_tree_is_seen_by_collections_already_read() -> TestResult {
    let mut window = window()?;
    check(
        &mut window,
        "var list = document.getElementById('list'), items = list.children, \
             tags = document.getElementsByTagName('li'), \
             classed = document.getElementsByClassName('a'), \
             nodes = list.childNodes, rows = document.getElementById('t').rows; \
         function sizes() { return [items.length, tags.length, classed.length, nodes.length, \
             rows.length].join(); } \
         sizes()",
        "2,2,1,2,1",
    )?;
    check(
        &mut window,
        "list.appendChild(document.createElement('li')); sizes()",
        "3,3,1,3,1",
    )?;
    check(
        &mut window,
        "items[1].className = 'a'; sizes()",
        "3,3,2,3,1",
    )?;
    check(
        &mut window,
        "items[1].removeAttribute('class'); sizes()",
        "3,3,1,3,1",
    )?;
    check(&mut window, "items[2].remove(); sizes()", "2,2,1,2,1")?;
    check(
        &mut window,
        "list.insertAdjacentHTML('beforeend', '<li class=a>4</li>'); sizes()",
        "3,3,2,3,1",
    )?;
    check(
        &mut window,
        "rows[0].parentNode.insertRow(); sizes()",
        "3,3,2,3,2",
    )?;
    check(&mut window, "list.innerHTML = ''; sizes()", "0,0,0,0,2")?;
    check(
        &mut window,
        "[items[0], items.item(0), tags[0]].join()",
        ",,",
    )?;
    Ok(())
}

#[test]
fn named_members_follow_the_attributes_that_name_them() -> TestResult {
    let mut window = window()?;
    check(
        &mut window,
        "var items = document.getElementsByTagName('li'); \
         items.first.textContent + items.namedItem('first').textContent",
        "11",
    )?;
    check(
        &mut window,
        "items[0].setAttribute('name', 'renamed'); \
         [items.first, items.namedItem('first'), items.renamed.textContent].join()",
        ",,1",
    )?;
    check(
        &mut window,
        "items[1].id = 'renamed'; items.renamed.textContent + Object.keys(items).join()",
        "20,1",
    )?;
    check(
        &mut window,
        "Object.getOwnPropertyNames(items).join()",
        "0,1,renamed",
    )?;
    Ok(())
}

#[test]
fn a_detached_tree_and_a_second_document_stay_live() -> TestResult {
    let mut window = window()?;
    check(
        &mut window,
        "var box = document.createElement('div'), inside = box.getElementsByTagName('b'); \
         var before = inside.length; box.appendChild(document.createElement('b')); \
         before + ',' + inside.length",
        "0,1",
    )?;
    check(
        &mut window,
        "var other = document.implementation.createHTMLDocument(''), \
             marks = other.getElementsByTagName('b'); \
         var was = marks.length; other.body.appendChild(other.createElement('b')); \
         was + ',' + marks.length",
        "0,1",
    )?;
    Ok(())
}

/// The loop a page writes over a table: reading `rows[i]` must not count as a
/// change, or every turn scans the table again.
#[test]
fn reading_a_table_does_not_change_its_tree_version() -> TestResult {
    let mut window = window()?;
    check(&mut window, "document.getElementById('t').rows.length", "1")?;
    let before = window.dom_mutation_epoch();
    check(
        &mut window,
        "var t = document.getElementById('t'); \
         [t.rows[0].cells.length, t.tBodies.length, t.rows[0].rowIndex].join()",
        "1,1,0",
    )?;
    assert_eq!(window.dom_mutation_epoch(), before);
    Ok(())
}
