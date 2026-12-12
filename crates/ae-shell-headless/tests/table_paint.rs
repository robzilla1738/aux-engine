//! Adjacent table backgrounds tile the grid without showing the layer below.
//! Spec: CSS 2.2 §17.5.1 and §17.6.1.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn fractional_rows_and_columns_cover_each_pixel_once() -> TestResult {
    for color in ["black", "rgba(0,0,0,0.5)"] {
        let render = |body: &str| {
            render_html(
                &format!(
                    "<!doctype html><style>
                    body, table, td {{ margin:0; padding:0; border:0 }}
                    table {{ table-layout:fixed; border-spacing:0; width:31px }}
                    td {{ height:8.5px; background:{color} }}
                    div {{ height:17px; width:31px; background:{color} }}
                    </style>{body}"
                ),
                &RenderOptions::new(40.0),
            )
        };
        let page = render("<table><tr><td></td><td></td></tr><tr><td></td><td></td></tr></table>")?;
        let reference = render("<div></div>")?;
        assert!(page.diagnostics.display_items >= 4);
        assert_eq!(page.height, 17);
        assert!(
            page.png == reference.png,
            "shared grid line visible for {color}"
        );
    }
    Ok(())
}
