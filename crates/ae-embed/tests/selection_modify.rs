#![forbid(unsafe_code)]

//! `Selection.modify` over text, through a real document.
//!
//! Spec: Selection API, `Selection.modify()`; UAX #29 for the boundaries.

use ae_embed::Embed;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Loads `body`, then returns `script`'s result. `at(id)` is the first text
/// node of an element and `where()` names the focus as `id:offset`.
fn run(body: &str, script: &str) -> Result<String, Box<dyn std::error::Error>> {
    let mut embed = Embed::empty()?;
    embed.load_html(&format!("<!doctype html><body>{body}</body>"))?;
    Ok(embed.eval_js(&format!(
        "(function(){{var s=getSelection();\
         function at(id){{return document.getElementById(id).firstChild;}}\
         function where(){{return s.focusNode.parentNode.id+':'+s.focusOffset;}}\
         var out=[];function step(d,g,a){{s.modify(a||'move',d,g||'word');out.push(where());}}\
         {script};return out.join(' ');}})()"
    ))?)
}

#[test]
fn word_steps_stop_at_word_edges() -> TestResult {
    let seen = run(
        "<p id=p>one two, three</p>",
        "s.collapse(at('p'),0);step('forward');step('forward');step('forward');\
         step('forward');step('backward');step('backward');step('left')",
    )?;
    assert_eq!(seen, "p:3 p:7 p:14 p:14 p:9 p:4 p:0");
    Ok(())
}

#[test]
fn symbols_are_passed_with_the_word_beyond_them() -> TestResult {
    let seen = run(
        "<div id=t contenteditable>~&gt;&gt;&gt;&gt;&gt;p+++</div>",
        "s.collapse(at('t'),6);step('backward');s.collapse(at('t'),7);step('forward')",
    )?;
    assert_eq!(seen, "t:0 t:10");
    Ok(())
}

#[test]
fn a_word_spans_inline_elements_and_stops_at_blocks() -> TestResult {
    let seen = run(
        "<p id=p>hel<b id=b>lo</b> world</p><p id=q>next</p>",
        "s.collapse(at('p'),0);step('forward');step('forward');step('forward');\
         step('backward');step('backward');step('backward')",
    )?;
    assert_eq!(seen, "b:2 p:6 q:4 q:0 p:1 p:0");
    Ok(())
}

#[test]
fn extending_keeps_the_anchor() -> TestResult {
    let seen = run(
        "<p id=p>one two</p>",
        "s.collapse(at('p'),0);step('forward','word','extend');out.push(String(s))",
    )?;
    assert_eq!(seen, "p:3 one");
    Ok(())
}

#[test]
fn a_character_step_never_splits_a_grapheme() -> TestResult {
    let seen = run(
        "<p id=p>a&#x1F600;b</p>",
        "s.collapse(at('p'),1);step('forward','character');step('backward','character')",
    )?;
    assert_eq!(seen, "p:3 p:1");
    Ok(())
}
