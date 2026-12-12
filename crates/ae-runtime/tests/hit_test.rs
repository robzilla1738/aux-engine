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

#[test]
fn offset_metrics_use_the_first_box_and_the_parent_padding_edge() -> Result<(), Box<dyn Error>> {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_document_html(
        r#"<!doctype html>
        <style>body{margin:13px} section{position:relative;border:3px solid;padding:7px}
        #child {width:21px;height:9px;border:1px solid;padding:2px}</style>
        <section><div id="child"></div></section>"#,
    )?;
    let result = window.eval(
        r"
        const el = document.getElementById('child');
        const live = getComputedStyle(el);
        const container = el.parentNode;
        function metrics() {
            return [live.display, el.offsetParent === container, el.offsetLeft,
                    el.offsetTop, el.offsetWidth, el.offsetHeight].join(',');
        }
        metrics()
     ",
    )?;
    assert_eq!(result.value, "block,true,7,7,27,15");
    for display in ["contents", "none"] {
        let result = window.eval(&format!("el.style.display = '{display}'; metrics()"))?;
        assert_eq!(result.value, format!("{display},false,0,0,0,0"));
    }
    assert_eq!(
        window.eval("el.style.display = ''; metrics()")?.value,
        "block,true,7,7,27,15"
    );
    assert_eq!(
        window.eval("el.remove(); metrics()")?.value,
        ",false,0,0,0,0"
    );
    Ok(())
}

#[test]
fn slotted_offsets_respect_closed_shadow_boundaries() -> Result<(), Box<dyn Error>> {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_document_html("<!doctype html><body style='margin:0'></body>")?;
    let result = window.eval(
        r#"
        function parentIsVisible(mode) {
            const host = document.createElement("div");
            document.body.appendChild(host);
            host.innerHTML = "<div style='height:10px'></div>";
            const root = host.attachShadow({mode});
            root.innerHTML = "<section style='position:relative'><slot></slot></section>";
            const parent = host.firstChild.offsetParent;
            return [parent === root.firstChild, parent === document.body].join(',');
        }
        parentIsVisible("open") + "|" + parentIsVisible("closed")
    "#,
    )?;
    assert_eq!(result.value, "true,false|false,true");
    Ok(())
}

#[test]
fn only_the_root_blockifies_shared_contents_styles() -> Result<(), Box<dyn Error>> {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_document_html("<!doctype html><style>*{display:contents} span{display:flow-root inline}</style><span>X</span>")?;
    let result = window.eval(
        "getComputedStyle(document.documentElement).display + ',' + getComputedStyle(document.body).display + ',' + getComputedStyle(document.querySelector('span')).display"
    )?;
    assert_eq!(result.value, "block,contents,inline-block");
    Ok(())
}
