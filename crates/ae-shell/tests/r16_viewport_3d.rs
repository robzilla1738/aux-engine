//! The window's retained renderer paints 3D content the same as a cold render.
//!
//! [`ViewportRenderer`] keeps display-list chunks and sprites between animation
//! frames. CSS Transforms 2 rendering contexts span those chunks, so every frame
//! it produces must be pixel identical to painting the same document from
//! scratch.

use ae_dom::Document;
use ae_shell::ViewportRenderer;
use ae_shell_headless::render::{RenderOptions, render_live_document_view};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const TICKS_MS: [f64; 8] = [0.0, 100.0, 116.0, 300.0, 450.0, 600.0, 800.0, 950.0];

const CUBE_FACES: &str = "
  <div class=s><div class=c>
  <div class=f style='background:#f00;transform:translateZ(60px)'></div>
  <div class=f style='background:#0f0;transform:rotateY(90deg) translateZ(60px)'></div>
  <div class=f style='background:#00f;transform:rotateY(180deg) translateZ(60px)'></div>
  <div class=f style='background:#ff0;transform:rotateY(270deg) translateZ(60px)'></div>
  </div></div>";

const TWO_PLANES: &str = "
  <div class=s><div class=c>
  <div class=f style='background:#f00;transform:translateZ(60px)'></div>
  <div class=f style='background:#00f;left:30px;transform:translateZ(-60px)'></div>
  </div></div>";

fn differing_pixels(a: &ae_raster::Image, b: &ae_raster::Image) -> usize {
    if (a.width, a.height) != (b.width, b.height) {
        return usize::MAX;
    }
    a.pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.pixels.as_chunks::<4>().0)
        .filter(|(x, y)| x != y)
        .count()
}

/// Renders every tick through one retained renderer and reports each frame that
/// differs from a cold render of the same document state.
fn mismatches(name: &str, body: &str) -> Result<Vec<String>> {
    let html =
        format!("<!doctype html><html><body style='margin:0;background:#fff'>{body}</body></html>");
    let mut found = Vec::new();
    for scale in [1.0, 2.0] {
        let mut options = RenderOptions::new(420.0);
        options.viewport_height = 260.0;
        options.device_scale = scale;
        options.canvas_covers_viewport = true;
        options.system_fonts = false;
        let mut document = Document::new()?;
        document.set_document_html(&html)?;
        let mut renderer = ViewportRenderer::new();
        for time in TICKS_MS {
            document.set_transition_time_ms(time);
            let retained = renderer.render_document_view(&document, &options)?;
            let cold = render_live_document_view(&document, &options)?;
            let differs = differing_pixels(&retained.image, &cold.image);
            if differs != 0 {
                found.push(format!("{name} x{scale} at {time}ms: {differs} px"));
            }
        }
    }
    Ok(found)
}

fn assert_matches_cold(cases: &[(&str, String)]) -> Result<()> {
    let mut found = Vec::new();
    for (name, body) in cases {
        found.extend(mismatches(name, body)?);
    }
    assert!(
        found.is_empty(),
        "retained frames differ:\n{}",
        found.join("\n")
    );
    Ok(())
}

fn keyframes(steps: &str, declarations: &str) -> String {
    format!(
        "<style>@keyframes r{{{steps}}}
         .a{{position:absolute;left:100px;top:40px;width:200px;height:120px;background:#3b82f6;
             animation:r 1000ms linear infinite;{declarations}}}</style><div class=a></div>"
    )
}

#[test]
fn animated_3d_transforms_never_reuse_a_stale_sprite() -> Result<()> {
    let stepped = |functions: &str| -> String {
        ["0%:10", "20%:30", "40%:50", "60%:70", "80%:40", "100%:20"]
            .iter()
            .filter_map(|step| step.split_once(':'))
            .fold(String::new(), |frames, (at, deg)| {
                frames + at + "{transform:" + &functions.replace('$', deg) + "}"
            })
    };
    let spin = "from{transform:perspective(400px) rotateY(0deg)}
                to{transform:perspective(400px) rotateY(170deg)}";
    let flat_to_3d = "<style>@keyframes r{0%{transform:perspective(300px) rotateX(0deg)}
                        100%{transform:perspective(300px) rotateX(80deg)}}
          .p{position:absolute;left:50px;top:20px;width:300px;height:200px;background:#eee}
          .a{width:200px;height:120px;background:linear-gradient(red,blue);animation:r 1000ms linear infinite}</style>
          <div class=p><div class=a>text</div></div>";
    let child_translate_z =
        "<style>@keyframes z{from{transform:translateZ(-200px)}to{transform:translateZ(150px)}}
          .s{perspective:300px;position:absolute;left:100px;top:40px;width:120px;height:120px}
          .c{width:120px;height:120px;background:#0a0;animation:z 1000ms linear infinite}</style>
          <div class=s><div class=c></div></div>";
    let under_3d = |steps: &str| {
        format!(
            "<style>@keyframes z{{{steps}}}
             .s{{transform:perspective(300px) rotateY(50deg);position:absolute;left:100px;top:40px;
                 width:200px;height:120px;background:#ddd}}
             .c{{width:50px;height:50px;background:#0a0;animation:z 1000ms linear infinite}}</style>
             <div class=s><div class=c></div></div>"
        )
    };
    let cube = format!(
        "<style>@keyframes r{{from{{transform:rotateY(0deg)}}to{{transform:rotateY(360deg)}}}}
         .s{{perspective:500px;position:absolute;left:120px;top:40px;width:120px;height:120px}}
         .c{{width:120px;height:120px;transform-style:preserve-3d;animation:r 1000ms linear infinite}}
         .f{{position:absolute;left:0;top:0;width:120px;height:120px}}</style>{CUBE_FACES}"
    );
    assert_matches_cold(&[
        (
            "step3d",
            keyframes(&stepped("perspective(400px) rotateY($deg)"), ""),
        ),
        ("step2d_control", keyframes(&stepped("rotate($deg)"), "")),
        ("spin", keyframes(spin, "")),
        ("cube", cube),
        // A sprite cached while the box only translated must not be reused
        // once it turns out of its plane, under a perspective that has no 2D
        // form.
        (
            "translate_then_3d",
            keyframes(
                "0%{transform:translateX(0px)}50%{transform:translateX(40px)}
                 100%{transform:translateX(40px) perspective(400px) rotateY(60deg)}",
                "",
            ),
        ),
        ("flat_to_3d", flat_to_3d.to_owned()),
        ("child_translate_z", child_translate_z.to_owned()),
        (
            "nested_2d_child_in_3d_parent",
            under_3d("from{transform:translateX(0px)}to{transform:translateX(80px)}"),
        ),
        (
            "opacity_under_3d",
            under_3d("from{opacity:.1}to{opacity:1}"),
        ),
    ])
}

#[test]
fn preserve_3d_siblings_stay_depth_sorted_when_chunks_are_retained() -> Result<()> {
    let unrelated_animation = format!(
        "<style>@keyframes p{{from{{opacity:.3}}to{{opacity:1}}}}
         .dot{{position:absolute;left:380px;top:10px;width:20px;height:20px;background:#000;
               animation:p 1000ms linear infinite}}
         .s{{position:absolute;left:100px;top:40px;width:120px;height:120px}}
         .c{{width:120px;height:120px;transform-style:preserve-3d}}
         .f{{position:absolute;left:0;top:0;width:120px;height:120px}}</style>
         <div class=dot></div>{TWO_PLANES}"
    );
    let animated_plane = "<style>@keyframes r{from{transform:translateZ(-90px)}to{transform:translateZ(90px)}}
         .s{transform-style:preserve-3d;position:absolute;left:100px;top:40px;width:120px;height:120px}
         .f{position:absolute;left:0;top:0;width:120px;height:120px}</style>
         <div class=s>
         <div class=f style='background:#f00;animation:r 1000ms linear infinite'></div>
         <div class=f style='background:#00f;left:30px'></div>
         </div>";
    assert_matches_cold(&[
        ("static_scene_plus_unrelated_anim", unrelated_animation),
        ("one_animated_plane", animated_plane.to_owned()),
    ])
}

#[test]
fn animated_opacity_below_one_flattens_preserve_3d() -> Result<()> {
    let fading = format!(
        "<style>@keyframes p{{0%{{opacity:1}}50%{{opacity:1}}100%{{opacity:.4}}}}
         .s{{perspective:300px;position:absolute;left:100px;top:40px;width:120px;height:120px}}
         .c{{width:120px;height:120px;transform-style:preserve-3d;animation:p 1000ms linear infinite}}
         .f{{position:absolute;left:0;top:0;width:120px;height:120px}}</style>{TWO_PLANES}"
    );
    let returning = fading.replace(
        "0%{opacity:1}50%{opacity:1}100%{opacity:.4}",
        "0%{opacity:.4}40%{opacity:1}100%{opacity:1}",
    );
    assert_matches_cold(&[
        ("opacity_flattens_preserve3d", fading),
        ("opacity_returns_to_one", returning),
    ])
}

#[test]
fn hoisted_boxes_join_the_rendering_context_of_their_dom_parent() -> Result<()> {
    let body = "<style>div{width:100px;height:100px}
         .cb{transform-style:preserve-3d;background:red;position:relative}
         .abspos{position:absolute;top:0;left:0;transform:translateZ(20px);background:red}
         .sibling{position:absolute;top:0;left:0;transform:translateZ(10px);background:green}</style>
         <div class=cb><div class=parent><div class=abspos></div></div><div class=sibling></div></div>";
    assert_matches_cold(&[("abspos_dom_parent", body.to_owned())])?;
    // And both are right: the box is positioned against the context root, but
    // its DOM parent is flat, so it stays behind the sibling plane.
    let mut options = RenderOptions::new(200.0);
    options.viewport_height = 120.0;
    options.canvas_covers_viewport = true;
    options.system_fonts = false;
    let mut document = Document::new()?;
    document.set_document_html(&format!("<!doctype html><body style='margin:0'>{body}"))?;
    let image = render_live_document_view(&document, &options)?.image;
    assert_eq!(image.pixel(50, 50), Some([0, 128, 0, 255]));
    Ok(())
}

#[test]
fn first_line_colour_matches_the_cold_render() -> Result<()> {
    let body = "<style>p{font:40px sans-serif;width:200px;margin:0}p::first-line{color:red}</style>
         <p>one two three four five six seven</p>";
    assert_matches_cold(&[("first_line", body.to_owned())])
}

/// Spec: CSS Transforms 2 §§3–4. The window's own hit test, used when there is
/// no child frame, targets the plane that is painted under the pointer.
#[test]
fn window_hit_testing_follows_the_projection_and_depth() -> Result<()> {
    let mut document = Document::new()?;
    document.set_document_html(
        "<!doctype html><style>body{margin:0}
         .f{position:absolute;left:0;top:0;width:100px;height:100px}</style>
         <div id=tilted style='position:absolute;left:100px;top:40px;width:400px;height:100px;
             transform:perspective(400px) rotateY(80deg)'></div>
         <div style='position:absolute;left:0;top:200px;width:100px;height:100px;perspective:500px'>
           <div style='position:relative;width:100px;height:100px;transform-style:preserve-3d'>
             <div id=near class=f style='transform:translateZ(30px)'></div>
             <div id=far class=f style='transform:translateZ(-30px)'></div>
           </div></div>",
    )?;
    let mut options = RenderOptions::new(640.0);
    options.viewport_height = 320.0;
    options.canvas_covers_viewport = true;
    options.system_fonts = false;
    let mut renderer = ViewportRenderer::new();
    renderer.render_document_view(&document, &options)?;
    let hit = |x, y| -> Result<Option<String>> {
        let Some(slot) = renderer.hit_test_viewport_point(x, y)? else {
            return Ok(None);
        };
        Ok(document.attribute(slot, "id")?.map(str::to_owned))
    };
    // Inside the projected plane, then inside only its unprojected box.
    assert_eq!(hit(280.0, 90.0)?.as_deref(), Some("tilted"));
    assert_ne!(hit(110.0, 90.0)?.as_deref(), Some("tilted"));
    assert_eq!(hit(50.0, 250.0)?.as_deref(), Some("near"));
    Ok(())
}

/// Spec: CSS Transforms 2 §4. An inline element in a 3D context is flat unless
/// it says otherwise, so what it holds stays in its plane.
#[test]
fn an_inline_child_of_a_3d_context_flattens_its_descendants() -> Result<()> {
    let body =
        "<div style='transform-style:preserve-3d;position:relative;width:100px;height:100px'>
         <span style='opacity:0.99'><span style='display:inline-block;width:100px;height:100px;
             background:red;transform:translateZ(50px)'></span></span>
         <div style='position:absolute;left:0;top:0;width:100px;height:100px;background:blue;
             transform:translateZ(20px)'></div></div>";
    assert_matches_cold(&[("inline_child", body.to_owned())])?;
    let mut options = RenderOptions::new(200.0);
    options.viewport_height = 120.0;
    options.canvas_covers_viewport = true;
    options.system_fonts = false;
    let mut document = Document::new()?;
    document.set_document_html(&format!("<!doctype html><body style='margin:0'>{body}"))?;
    let image = render_live_document_view(&document, &options)?.image;
    assert_eq!(image.pixel(50, 50), Some([0, 0, 255, 255]));
    Ok(())
}
