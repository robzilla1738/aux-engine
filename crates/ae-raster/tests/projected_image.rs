//! Images on planes seen in perspective: the tiled rasterizer skips pixels an
//! opaque image above overwrites, and must not change the picture by it.
//!
//! Spec: CSS Transforms 2 §10.

use std::sync::Arc;

use ae_raster::{
    CpuRasterizer, DisplayCommand, DisplayScene, FastCpuRasterizer, Image, LinearColor, Projection,
    Rect,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SIZE: u32 = 200;

/// A 16×16 checker whose every second square has `alpha`.
fn checker(alpha: u8, hue: u8) -> Result<Arc<Image>, Box<dyn std::error::Error>> {
    let mut pixels = Vec::new();
    for y in 0..16_u8 {
        for x in 0..16_u8 {
            let odd = (x / 4 + y / 4) % 2 == 1;
            pixels.extend_from_slice(&[x * 16, y * 16, hue, if odd { alpha } else { u8::MAX }]);
        }
    }
    Ok(Arc::new(Image::new(16, 16, pixels)?))
}

/// An image over a 120×90 plane, moved to `(left, top)` and receding to the
/// right by `lean` per pixel.
fn plane(
    image: &Arc<Image>,
    (left, top): (f32, f32),
    lean: f32,
    opacity: f32,
    clip: Option<Rect>,
    repeating: bool,
) -> Result<DisplayCommand, Box<dyn std::error::Error>> {
    let area = Rect::new(0.0, 0.0, 120.0, 90.0)?;
    let tile = if repeating {
        Rect::new(3.0, 5.0, 33.0, 29.0)?
    } else {
        area
    };
    // Device `(X, Y)` shows the plane point `((X - left), (Y - top)) / (1 - lean (X - left))`.
    let to_plane = [
        1.0,
        0.0,
        -left,
        0.0,
        1.0,
        -top,
        -lean,
        0.0,
        1.0 + lean * left,
    ];
    Ok(DisplayCommand::ProjectedImage {
        rect: Rect::new(0.0, 0.0, 200.0, 200.0)?,
        image: Arc::clone(image),
        projection: Projection {
            to_plane,
            depth: [0.0, 0.0, 1.0],
            area,
            tile,
            repeating,
        },
        opacity,
        clip,
    })
}

fn scene(commands: Vec<DisplayCommand>) -> Result<DisplayScene, Box<dyn std::error::Error>> {
    Ok(DisplayScene::new(SIZE, SIZE, LinearColor::WHITE, commands)?)
}

#[test]
fn skipping_hidden_pixels_leaves_the_picture_unchanged() -> TestResult {
    let opaque = checker(u8::MAX, 40)?;
    let glassy = checker(90, 220)?;
    let narrow = Rect::new(30.5, 20.25, 150.75, 160.5)?;
    let mut commands = Vec::new();
    for step in 0..24_u8 {
        let at = f32::from(step);
        let image = if step % 3 == 0 { &glassy } else { &opaque };
        commands.push(plane(
            image,
            ((at * 13.0) % 90.0, (at * 29.0) % 110.0),
            (f32::from(step % 5) - 2.0) * 0.002,
            if step % 7 == 2 { 0.5 } else { 1.0 },
            (step % 4 == 1).then_some(narrow),
            step % 6 == 5,
        )?);
    }
    // An image with transparent pixels is not opaque even at opacity 1.
    let hollow = checker(0, 60)?;
    commands.push(plane(&hollow, (20.0, 30.0), 0.004, 1.0, None, false)?);
    // Opaque planes on top that hide whole tiles and cut others.
    commands.push(plane(&opaque, (10.0, 10.0), 0.001, 1.0, None, false)?);
    commands.push(plane(&opaque, (50.5, 70.25), -0.003, 1.0, None, false)?);
    let scene = scene(commands)?;
    assert_eq!(
        FastCpuRasterizer::new().rasterize(&scene)?,
        CpuRasterizer::new().rasterize(&scene)?
    );
    Ok(())
}

#[test]
fn the_plane_behind_the_viewer_is_not_painted() -> TestResult {
    let image = checker(u8::MAX, 40)?;
    let mut command = plane(&image, (20.0, 20.0), 0.0, 1.0, None, false)?;
    if let DisplayCommand::ProjectedImage { projection, .. } = &mut command {
        // In front only left of plane x = 60.
        projection.depth = [-1.0, 0.0, 60.0];
    }
    let drawn = CpuRasterizer::new().rasterize(&scene(vec![command])?)?;
    assert_ne!(drawn.pixel(79, 40), Some([255, 255, 255, 255]));
    // Pixel 80 shows plane x = 60.5, behind the viewer: its centre is negative.
    assert_eq!(drawn.pixel(80, 40), Some([255, 255, 255, 255]));
    assert_eq!(drawn.pixel(90, 40), Some([255, 255, 255, 255]));
    Ok(())
}

#[test]
fn an_opaque_plane_hides_nothing_outside_its_visible_part() -> TestResult {
    let lower = checker(u8::MAX, 20)?;
    let upper = checker(u8::MAX, 200)?;
    let mut bottom = plane(&lower, (10.0, 10.0), 0.0, 1.0, None, false)?;
    let mut top = plane(&upper, (20.0, 20.0), 0.0, 1.0, None, false)?;
    for command in [&mut bottom, &mut top] {
        if let DisplayCommand::ProjectedImage { projection, .. } = command {
            projection.area = Rect::new(0.0, 0.0, 120.0, 90.0)?;
            projection.tile = projection.area;
        }
    }
    if let DisplayCommand::ProjectedImage { projection, .. } = &mut top {
        // Only the left half of the top plane is in front of the viewer.
        projection.depth = [-1.0, 0.0, 60.0];
    }
    let scene = scene(vec![bottom, top])?;
    assert_eq!(
        FastCpuRasterizer::new().rasterize(&scene)?,
        CpuRasterizer::new().rasterize(&scene)?
    );
    Ok(())
}

#[test]
fn a_moved_projection_paints_the_same_pixels_moved() -> TestResult {
    let image = checker(u8::MAX, 40)?;
    let DisplayCommand::ProjectedImage { projection, .. } =
        plane(&image, (20.0, 30.0), 0.002, 1.0, None, false)?
    else {
        return Err("not a projected image".into());
    };
    let DisplayCommand::ProjectedImage {
        projection: there, ..
    } = plane(&image, (55.0, 41.0), 0.002, 1.0, None, false)?
    else {
        return Err("not a projected image".into());
    };
    for (moved, placed) in projection
        .translated(35.0, 11.0)
        .to_plane
        .iter()
        .zip(there.to_plane)
    {
        assert!((moved - placed).abs() < 1.0e-4, "{moved} != {placed}");
    }
    Ok(())
}
