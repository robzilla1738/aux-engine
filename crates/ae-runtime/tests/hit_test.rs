//! `elementFromPoint` and `getBoundingClientRect` through the document realm.
//!
//! The script runs on the installed window after the document is parsed.
//! `render_html` is not required: classic-script evaluation is the same path.

use std::error::Error;

use ae_runtime::EventLoop;

const DOCUMENT: &str = r#"<!doctype html>
<style>body { margin: 0; }</style>
<div id="a" style="position:absolute;left:0;top:0;width:40px;height:40px;background:red"></div>
<div id="b" style="position:absolute;left:20px;top:20px;width:40px;height:40px;background:blue"></div>
<script>
  window.__hit = document.elementFromPoint(30, 30) === document.getElementById('b');
  var r = document.getElementById('a').getBoundingClientRect();
  window.__rect = r.width + ',' + r.height + ',' + r.left + ',' + r.top;
  window.__miss = document.elementFromPoint(-1, 0) === null;
</script>"#;

#[test]
fn element_from_point_hits_the_top_border_box() -> Result<(), Box<dyn Error>> {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    event_loop.window().set_document_html(DOCUMENT)?;
    let scripts = event_loop.window().run_classic_scripts()?;
    assert!(
        scripts.errors.is_empty(),
        "classic script failed: {:?}",
        scripts.errors
    );
    let outcome = event_loop
        .window()
        .eval("window.__hit + '|' + window.__rect + '|' + window.__miss")?;
    assert_eq!(outcome.value, "true|40,40,0,0|true");
    Ok(())
}
