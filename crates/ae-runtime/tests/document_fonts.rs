//! CSS Font Loading 3 §3.4 and §4 through the rendering event loop.

use ae_runtime::EventLoop;

#[test]
fn ready_preserves_identity_and_runs_after_layout() -> Result<(), Box<dyn std::error::Error>> {
    let mut events = EventLoop::for_document()?;
    let window = events.window();
    window.install_dom()?;
    window.set_document_html("<!doctype html><body><div style='width:18px'></div>")?;
    window.eval(
        r"
        var order = [], set = document.fonts, p = set.ready;
        var detached = document.implementation.createHTMLDocument('').fonts;
        detached.ready.then(f => order.push(f === detached && f !== set));
        var getter = Object.getOwnPropertyDescriptor(FontFaceSet.prototype,'ready').get;
        var refused = false;
        try { getter.call(new EventTarget()); } catch (e) { refused = e instanceof TypeError; }
        Object.freeze(set);
        p.then(f => {
            order.push(f === set && p === document.fonts.ready);
            order.push(document.querySelector('div').offsetWidth);
            requestAnimationFrame(() => order.push('next'));
        });
        Promise.resolve().then(() => order.push('script'));
        ",
    )?;
    let start = window.eval(
        " [set === document.fonts, set instanceof EventTarget, set instanceof FontFaceSet,
         p instanceof Promise, refused].join('|')
    ",
    )?;
    assert_eq!(start.value, "true|true|true|true|true");
    assert_eq!(window.eval("order.join('|')")?.value, "true|script");
    assert!(!events.pump(4)?.exhausted);
    let window = events.window();
    assert_eq!(
        window.eval("order.join('|')")?.value,
        "true|script|true|18|next"
    );
    window.eval("p.then(() => order.push('late'))")?;
    assert_eq!(
        window.eval("order.join('|')")?.value,
        "true|script|true|18|next|late"
    );
    Ok(())
}

#[test]
fn font_face_rules_are_connected_faces_of_the_set() -> Result<(), Box<dyn std::error::Error>> {
    // Spec: CSS Font Loading 3 §4.2.
    let mut events = EventLoop::for_document()?;
    let window = events.window();
    window.install_dom()?;
    window.set_document_html(
        "<!doctype html><style>
           @font-face { font-family: 'One'; src: url(one.ttf); font-weight: 700 }
           @font-face { font-family: Unsourced }
           @media print { @font-face { font-family: Printed; src: url(print.ttf) } }
           @supports (display: grid) {
             @font-face { font-family: Two; src: url(two.ttf) }
           }
         </style><body>",
    )?;
    window.eval(
        r"
        var set = document.fonts, faces = [...set];
        var script = new FontFace('Three', 'url(three.ttf)');
        set.add(script);
        var refused = '';
        try { set.add(faces[0]); } catch (e) { refused = e.name; }
        ",
    )?;
    assert_eq!(
        window
            .eval("[...set].map(f => f.family + ':' + f.weight).join()")?
            .value,
        "One:700,Two:normal,Three:normal"
    );
    assert_eq!(
        window
            .eval(
                "[set.size, faces[0] === [...set][0], set.has(faces[1]),
                  set.delete(faces[0]), set.has(faces[0]), refused].join()"
            )?
            .value,
        "3,true,true,false,true,InvalidModificationError"
    );
    window.eval("document.querySelector('style').sheet.deleteRule(0)")?;
    assert_eq!(
        window.eval("[...set].map(f => f.family).join()")?.value,
        "Two,Three"
    );
    Ok(())
}

#[test]
fn font_value_rules_survive_sheet_edits() -> Result<(), Box<dyn std::error::Error>> {
    // Spec: CSS Fonts 4 §6.9 and §9.2.
    let mut events = EventLoop::for_document()?;
    let window = events.window();
    window.install_dom()?;
    window.set_document_html(
        "<!doctype html><style>
           @font-palette-values --a { font-family: One; base-palette: 1 }
           @font-feature-values One { @styleset { fancy: 2 } }
         </style><body>",
    )?;
    window.eval(
        r"
        var sheet = document.querySelector('style').sheet;
        sheet.insertRule('@font-palette-values --b { font-family: One }', 2);
        var bad = '';
        try { sheet.insertRule('@font-palette-values nope { }'); } catch (e) { bad = e.name; }
        ",
    )?;
    assert_eq!(
        window
            .eval(
                "[sheet.cssRules.length, sheet.cssRules[0] instanceof CSSFontPaletteValuesRule,
                  sheet.cssRules[1] instanceof CSSFontFeatureValuesRule,
                  sheet.cssRules[1].type, bad].join()"
            )?
            .value,
        "3,true,true,14,SyntaxError"
    );
    let text = window
        .eval("[...sheet.cssRules].map(r => r.cssText).join('\\n')")?
        .value;
    for part in [
        "@font-palette-values --a { font-family: One; base-palette: 1 }",
        "@font-feature-values One { @styleset { fancy: 2 } }",
        "@font-palette-values --b { font-family: One }",
    ] {
        assert!(text.contains(part), "{part} missing from {text}");
    }
    Ok(())
}
