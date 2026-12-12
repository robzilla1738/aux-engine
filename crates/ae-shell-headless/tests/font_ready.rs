//! CSS Font Loading 3 §3.4. Both success and failure must allow a paint.

use ae_codec::decode_png;
use ae_shell_headless::render::{RenderOptions, render_html};
use std::path::Path;

#[test]
fn ready_drives_paint_for_loaded_and_missing_faces() -> Result<(), Box<dyn std::error::Error>> {
    let fonts = Path::new(env!("AUX_CORPORA_DIR")).join("wpt/fonts");
    let options = RenderOptions::with_resource_dirs(96.0, Some(fonts), None);
    for (file, installed) in [("Ahem.ttf", 1), ("absent-font.ttf", 0)] {
        let html = format!(
            r"<!doctype html><html class='waiting'><style>
            @font-face {{font-family: Test; src:url('{file}')}}
            body {{margin:0; font:20px/1 Test; background:green}}
            .waiting body {{background:red}}
            </style><body><div style='width:45px'>X X X</div><script>
            let seenLoad = false;
            window.onload = () => {{seenLoad = true}};
            document.fonts.ready.then(set => {{
                if (!seenLoad || set !== document.fonts) return;
                if ({installed} && document.querySelector('div').offsetHeight !== 60) return;
                document.documentElement.classList.remove('waiting');
            }});
            </script>"
        );
        let page = render_html(&html, &options)?;
        assert_eq!(page.diagnostics.script_errors, 0);
        assert_eq!(page.diagnostics.font_faces_installed, installed);
        assert_eq!(page.diagnostics.font_faces_skipped, 1 - installed);
        let image = decode_png(&page.png)?;
        if installed == 1 {
            assert_eq!(image.height(), 60);
            assert_eq!(
                image
                    .rgba()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|&&p| p == [0, 0, 0, 255])
                    .count(),
                1200
            );
        }
        assert_eq!(&image.rgba()[92 * 4..93 * 4], &[0, 128, 0, 255], "{file}");
    }
    Ok(())
}
