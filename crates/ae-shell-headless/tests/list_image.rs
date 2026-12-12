//! CSS Lists 3 §3.3, CSS Color 5 §7 and CSS Easing 2 §2.1.2.
//! Check marker ink independently of any reference rendered by this engine.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn ink(style: &str, js: &str) -> TestResult<Vec<[u8; 3]>> {
    let page = render_html(
        &format!(
            r#"<!doctype html>
      <style>body,ul {{ margin:0; }}
      li {{height:24px;font-size:16px;color:green;{style}}}</style>
      <ul><li id="target"></li></ul>
      <script>{js}</script>"#
        ),
        &RenderOptions::new(96.0),
    )?;
    assert_eq!(page.diagnostics.script_errors, 0, "{js}");
    assert_eq!(page.diagnostics.paint.unresolved_images, 0);
    let image = ae_codec::decode_png(&page.png)?;
    Ok(image
        .rgba()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[..3] != [255; 3])
        .map(|px| [px[0], px[1], px[2]])
        .collect())
}

#[test]
fn transparent_image_displaces_the_marker_but_bare_none_does_not() -> TestResult {
    let disc = ink("list-style-image:none", "")?;
    assert!(disc.contains(&[0, 128, 0]));
    assert!(disc.len() < 64);
    for image in [
        "linear-gradient(transparent)",
        "image(transparent)",
        "light-dark(none, image(red))",
    ] {
        assert_eq!(
            ink(&format!("list-style-image:{image}"), "")?,
            Vec::<[u8; 3]>::new()
        );
    }
    let dark = ink(
        "list-style-type:none;color-scheme:dark;list-style-image:light-dark(none, linear-gradient(red))",
        "",
    )?;
    assert_eq!(dark, vec![[255, 0, 0]; 256]);
    Ok(())
}

#[test]
fn explicit_seek_samples_the_jump_and_forwards_fill_without_attribute_mutation() -> TestResult {
    let animation = r"
      const effect = target.animate([{listStyleImage:'none'}, {listStyleImage:'light-dark(none, none)'}],
        {duration:1000, fill:'forwards', easing:'linear(0 0% 30%, 1 30% 100%)'});
      effect.pause();
      const style = getComputedStyle(target);
      effect.currentTime = 299;
      if (style.listStyleImage !== 'none') throw new Error('early change');
    ";
    assert!(ink("", animation)?.contains(&[0, 128, 0]));
    for time in [300, 450, 1250] {
        let script = format!(
            r"{animation}
            effect.currentTime = {time};
            if (style.listStyleImage !== 'image(rgba(0, 0, 0, 0))') throw new Error(style.listStyleImage);
            if (target.hasAttribute('style')) throw new Error('mutated inline style');"
        );
        assert_eq!(ink("", &script)?, Vec::<[u8; 3]>::new());
    }
    Ok(())
}

#[test]
fn cancellation_and_important_preserve_the_cascade() -> TestResult {
    let animation = r"
      const anim = target.animate({listStyleImage:['none','image(blue)']}, {duration:100});
      anim.pause();
      anim.currentTime = 50;";
    assert_eq!(ink("", animation)?, vec![[0, 0, 255]; 256]);
    for end in ["anim.cancel();", "anim.currentTime=101;"] {
        assert!(ink("", &format!("{animation} {end}"))?.contains(&[0, 128, 0]));
    }
    assert_eq!(
        ink("list-style-image:image(red)!important", animation)?,
        vec![[255, 0, 0]; 256]
    );
    Ok(())
}
