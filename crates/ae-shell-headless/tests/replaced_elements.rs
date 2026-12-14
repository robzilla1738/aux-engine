//! CSS Display 3 §§2.4–2.5, Appendix B.1 and CSS Content 3 §1.
use ae_codec::decode_png;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn pixels(body: &str) -> TestResult<Vec<u8>> {
    let options = RenderOptions {
        document_dir: Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")),
        viewport_height: 32.0,
        canvas_covers_viewport: true,
        ..RenderOptions::new(40.0)
    };
    let page = render_html(
        &format!("<!doctype html><body style='margin:0'>{body}"),
        &options,
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    assert_eq!(page.diagnostics.paint.unresolved_images, 0);
    Ok(decode_png(&page.png)?.rgba().to_vec())
}

#[test]
fn single_image_replaces_the_box_before_table_fixup() -> TestResult {
    let original = decode_png(include_bytes!("golden/network-page.png"))?;
    assert!(
        original
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|&p| p != [255; 4])
    );
    for body in [
        "<div style='content:url(network-page.png)'>hidden</div>",
        r#"<div id="a" style="display:table-cell;vertical-align:top">hidden</div>
        <script>document.querySelector('#a').style.content = "url('network-page.png')"</script>"#,
        "<img src='block.png' style='content:url(network-page.png);vertical-align:top'>",
    ] {
        assert_eq!(pixels(body)?.as_slice(), original.rgba(), "{body}");
    }
    // CSS Generated Content 3 §2: a replacement that cannot decode, and a
    // `content` list mixing an image with another component, do not refuse the
    // document. The element keeps the presentation its own box gives it.
    pixels("<img src='block.png' style='content:url(missing.png)'>")?;
    let mixed = pixels("<div style='content:url(network-page.png) \"extra\"'></div>")?;
    assert!(
        mixed.as_chunks::<4>().0.iter().all(|&p| p == [255; 4]),
        "an unsupported content list generates no boxes"
    );
    Ok(())
}

#[test]
fn boxless_controls_suppress_fallback_but_ordinary_contents_survive() -> TestResult {
    let actual = pixels("<style>object,textarea,button,div,details,summary,details::details-content{display:contents}</style>
        <object>hidden</object><textarea>hidden</textarea><button>A</button><details open><summary>B</summary><div style='content:url(network-page.png)'>C</div></details>
        <script>document.querySelector('textarea').appendChild(document.createTextNode('hidden'))</script>")?;
    let expected = pixels("ABC")?;
    assert!(expected.as_chunks::<4>().0.iter().any(|&p| p != [255; 4]));
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn widgets_keep_atomic_dimensions_for_internal_display_roles() -> TestResult {
    for tag in ["button", "textarea", "img"] {
        for role in ["inline", "table-cell", "ruby-base"] {
            let ink = pixels(&format!(
                "<{tag} style='display:{role};vertical-align:top;background:green;border:none;padding:0;width:11px;height:7px'></{tag}>"
            ))?;
            assert_eq!(
                ink.as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|&&p| p == [0, 128, 0, 255])
                    .count(),
                77,
                "{tag} {role}"
            );
        }
    }
    Ok(())
}

#[test]
fn closed_details_without_direct_summary_matches_explicit_default_summary_control() -> TestResult {
    let options = RenderOptions {
        viewport_height: 40.0,
        canvas_covers_viewport: true,
        ..RenderOptions::new(120.0)
    };
    let closed = render_html(
        "<!doctype html><body style='margin:0'><details><div style='display:contents'><summary>summary</summary>details</div></details>",
        &options,
    )?;
    let explicit_control = render_html(
        "<!doctype html><body style='margin:0'><details><summary>Details</summary></details>",
        &options,
    )?;
    let open_control = render_html(
        "<!doctype html><body style='margin:0'><details open><div style='display:contents'><summary>summary</summary>details</div></details>",
        &options,
    )?;
    let closed_rgba = decode_png(&closed.png)?;
    let explicit_rgba = decode_png(&explicit_control.png)?;
    let open_rgba = decode_png(&open_control.png)?;
    let ink = closed_rgba
        .rgba()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|&&p| p != [255, 255, 255, 255])
        .count();
    assert!(ink > 0, "default summary legend must draw visible text ink");
    assert_eq!(
        closed_rgba.rgba(),
        explicit_rgba.rgba(),
        "closed details without direct summary must match explicit <summary>Details</summary>"
    );
    assert_ne!(
        closed_rgba.rgba(),
        open_rgba.rgba(),
        "closed details must suppress unlabelled disclosure content"
    );
    Ok(())
}

#[test]
fn nested_iframe_and_object_preserve_child_dom_across_display_change() -> TestResult {
    let dir = std::env::temp_dir().join(format!("ae-frame-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let child_path = dir.join("child.html");
    std::fs::write(
        &child_path,
        "<!doctype html><style>body{margin:0}</style><div id='sq' style='width:20px;height:20px;background:red'></div>",
    )?;
    let options = RenderOptions {
        document_dir: Some(dir.clone()),
        viewport_height: 30.0,
        canvas_covers_viewport: true,
        ..RenderOptions::new(30.0)
    };
    for markup in [
        "<iframe id='f' src='child.html' style='width:20px;height:20px;border:none'></iframe>",
        "<object id='f' data='child.html' style='width:20px;height:20px'></object>",
        "<iframe id='f' srcdoc=\"<!doctype html><body style='margin:0'><div id='sq' style='width:20px;height:20px;background:red'></div>\" style='width:20px;height:20px;border:none'></iframe>",
    ] {
        let html = format!(
            "<!doctype html><body style='margin:0'>{markup}<script>\
             var loads = 0;\
             f.onload = function () {{\
               loads += 1;\
               if (loads > 1) return;\
               f.contentWindow.document.getElementById('sq').style.background = 'green';\
               f.style.display = 'block';\
             }};\
             </script>"
        );
        let page = render_html(&html, &options)?;
        assert_eq!(page.diagnostics.script_errors, 0);
        let rgba = decode_png(&page.png)?;
        let green = rgba
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|&&p| p == [0, 128, 0, 255])
            .count();
        let red = rgba
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|&&p| p == [255, 0, 0, 255])
            .count();
        assert_eq!(green, 400, "{markup}");
        assert_eq!(red, 0, "{markup}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
