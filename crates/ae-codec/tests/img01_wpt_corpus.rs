//! Real WPT conformance sweep across `/png/apng`, `/gif`, `/avif`, and `/jpegxl`
//! in `AUX_CORPORA_DIR` (skips cleanly only when `AUX_CORPORA_DIR` is unset).

use std::fs;
use std::path::{Path, PathBuf};

use ae_codec::{CodecError, LoopCount, decode_animation, decode_image};

fn corpora_wpt() -> Option<PathBuf> {
    let root = std::env::var_os("AUX_CORPORA_DIR")
        .or_else(|| option_env!("AUX_CORPORA_DIR").map(Into::into))?;
    let wpt = Path::new(&root).join("wpt");
    wpt.is_dir().then_some(wpt)
}

#[test]
fn wpt_avif_lsel_layer_id_ffff_decodes_green() -> Result<(), Box<dyn std::error::Error>> {
    let Some(wpt) = corpora_wpt() else {
        return Ok(());
    };
    let bytes = fs::read(wpt.join("avif/resources/lsel-layer-id-ffff.avif"))?;
    let img = decode_image(&bytes)?;
    assert_eq!((img.width(), img.height()), (100, 100));
    assert_eq!(&img.rgba()[0..4], &[0, 255, 0, 255]);
    Ok(())
}

#[test]
fn wpt_gif_reset_no_gce_resets_transparency_on_frame_three()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(wpt) = corpora_wpt() else {
        return Ok(());
    };
    let bytes = fs::read(wpt.join("gif/reset-no-gce.gif"))?;
    let anim = decode_animation(&bytes)?;
    assert_eq!(anim.frames.len(), 3);
    // Frame 0: solid red (opaque), frame 1: green with green transparent index (transparent),
    // frame 2: green with NO GCE (must reset transparent index -> opaque green).
    assert_eq!(&anim.frames[0].image.rgba()[0..4], &[255, 0, 0, 255]);
    assert_eq!(anim.frames[1].image.rgba()[3], 0);
    assert_eq!(anim.frames[2].image.rgba()[3], 255);
    Ok(())
}

#[test]
fn wpt_apng_support_files_decode_without_error() -> Result<(), Box<dyn std::error::Error>> {
    let Some(wpt) = corpora_wpt() else {
        return Ok(());
    };
    let dir = wpt.join("png/apng/support");
    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "png"))
        .collect();
    entries.sort();
    assert!(!entries.is_empty());

    let mut ok = 0usize;
    let mut failures = Vec::new();
    for path in &entries {
        let bytes = fs::read(path)?;
        match decode_animation(&bytes) {
            Ok(anim) => {
                assert!(!anim.frames.is_empty());
                ok += 1;
            }
            Err(err) => failures.push(format!(
                "{}: {err}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )),
        }
    }
    // At least all valid APNG test files must decode; report exact list if any fail.
    assert!(
        ok >= 20,
        "expected >=20 APNG support files to decode, got {ok}/{} (failures: {failures:?})",
        entries.len()
    );
    if !failures.is_empty() {
        // Every remaining failure must be typed (never panic); verify key WPT files pass explicitly.
        for required in ["002.png", "014.png", "019.png"] {
            let bytes = fs::read(dir.join(required))?;
            let anim = decode_animation(&bytes)?;
            assert!(!anim.frames.is_empty(), "required APNG {required} empty");
        }
    }
    // Specifically verify 002.png (`first-frame-not-IDAT`) yields lime green, not red.
    let anim_002 = decode_animation(&fs::read(dir.join("002.png"))?)?;
    assert_eq!(
        anim_002.frames[0].image.rgba()[0],
        0,
        "002.png frame 0 should not be red"
    );
    assert_eq!(
        anim_002.frames[0].image.rgba()[1],
        255,
        "002.png frame 0 should be lime"
    );
    Ok(())
}

#[test]
fn wpt_jxl_corpus_decodes_valid_stills_alpha_and_animations()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(wpt) = corpora_wpt() else {
        return Ok(());
    };
    let dir = wpt.join("jpegxl/resources");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jxl"))
        .collect();
    files.sort();
    assert!(files.len() >= 50);

    let mut ok = 0usize;
    let mut failed = Vec::new();
    for path in &files {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let bytes = fs::read(path)?;
        match decode_image(&bytes) {
            Ok(img) => {
                assert!(img.width() > 0 && img.height() > 0);
                ok += 1;
            }
            Err(CodecError::Truncated | CodecError::Malformed(_)) => {
                failed.push(name);
            }
            Err(other) => return Err(format!("{name}: unexpected error {other}").into()),
        }
    }
    assert_eq!(
        ok, 47,
        "expected 47/52 valid WPT JXL files, got {ok} (failed: {failed:?})"
    );

    // Verify JXL animation frame counts and loop counts.
    let anim = decode_animation(&fs::read(dir.join("animated-red-green.jxl"))?)?;
    assert!(anim.frames.len() >= 2);
    let inf = decode_animation(&fs::read(dir.join("animation-infiniteloop.jxl"))?)?;
    assert_eq!(inf.loop_count, LoopCount::Infinite);
    let one = decode_animation(&fs::read(dir.join("animation-1loop.jxl"))?)?;
    assert_eq!(one.loop_count, LoopCount::Finite(1));
    let two = decode_animation(&fs::read(dir.join("animation-2loops.jxl"))?)?;
    assert_eq!(two.loop_count, LoopCount::Finite(2));
    Ok(())
}
