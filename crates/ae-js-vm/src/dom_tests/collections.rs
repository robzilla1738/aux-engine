//! Cost and liveness of live `NodeList`/`HTMLCollection` reads (WHATWG DOM §4.9).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{TestDom, VmError, eval, realm};

/// A page loop reads `length`, an index, `item()` and a named member on every
/// turn. One version of the tree must be scanned once, not once per read.
#[test]
fn looping_over_live_collections_costs_one_scan_per_tree_version() -> Result<(), VmError> {
    const MEMBERS: usize = 200;
    let version = Arc::new(AtomicU64::new(1));
    let mut dom = TestDom::new();
    dom.tree_version = Some(Arc::clone(&version));
    let work = Arc::clone(&dom.collection_work);
    let mut realm = realm()?;
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var root = document.createElement('html'); document.appendChild(root);
         for (var i = 0; i < 200; i++) {
           var li = document.createElement('li');
           li.setAttribute('id', 'n' + i);
           root.appendChild(li);
         }
         var list = document.getElementsByTagName('li');
         var other = document.getElementsByTagName('html');
         function walk() {
           var seen = 0;
           for (var i = 0; i < list.length; i++) {
             if (list[i] === list.item(i) && list.namedItem('n' + i) === list['n' + i]
                 && other.length === 1) {
               seen++;
             }
           }
           return seen;
         }",
    )?;

    work.store(0, Ordering::Relaxed);
    assert_eq!(eval(&mut realm, "walk()")?, "200");
    let first = work.load(Ordering::Relaxed);
    // One scan of each collection, and one read of the `id`, the namespace and
    // the `name` of each member.
    assert!(
        first <= 3 * (MEMBERS + 1) + 2,
        "a loop over {MEMBERS} members cost {first} host reads"
    );

    work.store(0, Ordering::Relaxed);
    assert_eq!(eval(&mut realm, "walk()")?, "200");
    assert_eq!(
        work.load(Ordering::Relaxed),
        0,
        "an unchanged tree was read again"
    );

    version.store(2, Ordering::Relaxed);
    assert_eq!(
        eval(
            &mut realm,
            "root.appendChild(document.createElement('li')); list.length"
        )?,
        "201"
    );
    Ok(())
}

/// `document.images[i]` reads the property again on every turn, so the getter
/// too must cost one walk of the tree per version.
#[test]
fn looping_over_a_document_collection_walks_the_tree_once_per_version() -> Result<(), VmError> {
    let version = Arc::new(AtomicU64::new(1));
    let mut dom = TestDom::new();
    dom.tree_version = Some(Arc::clone(&version));
    let work = Arc::clone(&dom.collection_work);
    let mut realm = realm()?;
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var root = document.createElement('html'); document.appendChild(root);
         for (var i = 0; i < 100; i++) root.appendChild(document.createElement('img'));
         function walk() {
           var seen = 0;
           for (var i = 0; i < document.images.length; i++) {
             if (document.images[i].localName === 'img') seen++;
           }
           return seen;
         }",
    )?;

    work.store(0, Ordering::Relaxed);
    assert_eq!(eval(&mut realm, "walk()")?, "100");
    let first = work.load(Ordering::Relaxed);
    assert!(
        first <= 250,
        "a loop over 100 images cost {first} host reads"
    );
    assert_eq!(
        eval(&mut realm, "document.images === document.images")?,
        "true"
    );

    version.store(2, Ordering::Relaxed);
    assert_eq!(
        eval(
            &mut realm,
            "root.appendChild(document.createElement('img')); walk()"
        )?,
        "101"
    );
    Ok(())
}
