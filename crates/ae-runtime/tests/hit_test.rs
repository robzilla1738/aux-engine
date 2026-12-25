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

/// Runs `script` after the document and returns the string it left in
/// `window.__out`.
fn probe(body: &str, script: &str) -> Result<String, Box<dyn Error>> {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_document_html(&format!(
        "<!doctype html><style>body{{margin:0}}</style>{body}"
    ))?;
    let out = window.eval(&format!(
        "const at = (x, y) => {{
             const e = document.elementFromPoint(x, y);
             return e ? (e.id || e.tagName) : 'null';
         }};
         const all = (x, y) => document.elementsFromPoint(x, y)
             .map(e => e.id || e.tagName).join(' ');
         {script}"
    ))?;
    Ok(out.value)
}

/// Spec: CSS Transforms 2 §§3–4. A click lands where the plane is painted.
#[test]
fn element_from_point_follows_the_projection_of_a_3d_transform() -> Result<(), Box<dyn Error>> {
    let body = r#"
        <div id="tilted" style="position:absolute;left:100px;top:100px;width:400px;height:200px;
            transform:perspective(400px) rotateY(80deg)"></div>
        <div id="behind" style="position:absolute;left:600px;top:0;width:100px;height:100px;
            transform:perspective(10px) translateZ(50px)"></div>
        <div style="position:absolute;left:0;top:400px;width:100px;height:100px;perspective:100px">
          <div id="grown" style="width:100px;height:100px;transform:translateZ(50px)"></div></div>
        <div id="turned" style="position:absolute;left:200px;top:400px;width:100px;height:100px;
            backface-visibility:hidden;transform:rotateY(180deg)"></div>"#;
    assert_eq!(
        probe(
            body,
            "[at(280, 200), at(110, 200), at(650, 50), at(140, 520), at(250, 450)].join()"
        )?,
        "tilted,HTML,HTML,grown,HTML"
    );
    Ok(())
}

/// Spec: CSS Transforms 2 §4.1. The front-most plane of a rendering context is
/// the target even when an earlier sibling.
#[test]
fn element_from_point_orders_a_preserve_3d_context_by_depth() -> Result<(), Box<dyn Error>> {
    let body = r#"
        <style>.f{position:absolute;left:0;top:0;width:100px;height:100px}</style>
        <div style="perspective:500px;width:100px;height:100px">
          <div id="scene" style="position:relative;width:100px;height:100px;transform-style:preserve-3d">
            <div id="near" class="f" style="transform:translateZ(30px)"></div>
            <div id="far" class="f" style="transform:translateZ(-30px)"></div>
          </div></div>"#;
    assert_eq!(
        probe(body, "at(50, 50) + '|' + all(50, 50)")?,
        "near|near scene far DIV BODY HTML"
    );
    Ok(())
}

/// Spec: CSSOM View §5 (topmost in paint order) and CSS 2.2 Appendix E.
#[test]
fn element_from_point_answers_in_paint_order() -> Result<(), Box<dyn Error>> {
    let body = r#"
        <style>
          #gen::after{content:'';position:absolute;left:0;top:100px;width:50px;height:50px}
          .box{position:absolute;width:50px;height:50px;top:0}
        </style>
        <div id="raised" class="box" style="left:0;z-index:2"></div>
        <div id="later" class="box" style="left:0"></div>
        <div style="position:absolute;left:100px;top:0;width:20px;height:20px;overflow:hidden">
          <div id="clipped" style="width:80px;height:80px"></div></div>
        <div id="hidden" class="box" style="left:200px;visibility:hidden"></div>
        <div id="through" class="box" style="left:300px;pointer-events:none"></div>
        <div id="gen"></div>
        <p style="position:absolute;left:0;top:200px;margin:0;font:20px/20px sans-serif">
          <span id="word">word</span></p>"#;
    assert_eq!(
        probe(
            body,
            "[at(10, 10), at(150, 50), at(110, 10), at(225, 25), at(325, 25),
              at(10, 125), at(10, 210)].join()"
        )?,
        "raised,HTML,clipped,HTML,HTML,gen,word"
    );
    Ok(())
}

/// `elementFromPoint` answers with what is painted on top: `z-index`, inline
/// boxes and `visibility` all decide, as they do for a click.
///
/// Spec: CSSOM View §5; CSS 2.2 Appendix E.
#[test]
fn element_from_point_follows_paint_order() -> Result<(), Box<dyn Error>> {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_document_html(
        r#"<!doctype html>
        <style>body{margin:0;font:16px/20px monospace}
        div{position:absolute;width:100px;height:40px}</style>
        <div id="over" style="left:0;top:0;z-index:2"></div>
        <div id="under" style="left:0;top:0;z-index:1"></div>
        <div id="seen" style="left:0;top:50px"></div>
        <div id="hidden" style="left:0;top:50px;visibility:hidden"></div>
        <p style="position:absolute;left:0;top:100px;margin:0;width:200px"><span
          id="inline">words in a span</span></p>"#,
    )?;
    let result = window.eval(
        "function at(x, y) { return document.elementFromPoint(x, y).id; }
         function all(x, y) {
             return document.elementsFromPoint(x, y).map(function (e) {
                 return e.id || e.localName; }).join(' '); }
         [at(10, 10), all(10, 10), at(10, 60), at(10, 110)].join('|')",
    )?;
    assert_eq!(result.value, "over|over under html|seen|inline");
    Ok(())
}

/// `::before` and `::after` boxes hit-test as their originating element.
///
/// Spec: CSSOM View §5; CSS Pseudo-Elements 4 §4.
#[test]
fn element_from_point_hits_pseudo_element_boxes_as_their_origin() -> Result<(), Box<dyn Error>> {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_document_html(
        r#"<!doctype html><style>
        body { margin: 0; }
        #cover { position: fixed; left: 0; top: 0; width: 200px; height: 200px; z-index: 2; }
        #cover::before { content: ''; position: absolute; inset: 0; background: rgba(0,0,0,.9); }
        #under { position: fixed; left: 0; top: 0; width: 200px; height: 200px; z-index: 1; }
        #link { position: fixed; left: 300px; top: 0; width: 80px; height: 20px; display: block; z-index: 3; }
        #link::after { content: ''; position: absolute; left: 0; top: 0; width: 200px; height: 200px; }
        </style>
        <a id="under" href="/under">under</a>
        <div id="cover"></div>
        <a id="link" href="/stretched">link</a>"#,
    )?;
    let result = window.eval(
        r"
        var a = document.elementFromPoint(20, 20);
        var b = document.elementFromPoint(350, 100);
        var c = document.elementFromPoint(450, 150);
        [a && a.id, b && b.id, c && c.id].join(',')
        ",
    )?;
    assert_eq!(result.value, "cover,link,link");
    Ok(())
}
