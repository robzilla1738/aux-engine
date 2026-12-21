//! Child-authoritative accessibility over typed IPC.
//!
//! The host's shadow document is deliberately left stale (mutations run only
//! in the sandboxed child) so these assertions fail if the host answers from
//! the shadow instead of the child's `Accessibility` reply.

use ae_embed::sdk::HostSurface;
use ae_shell::{InteractiveBrowser, ProcessLauncher};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PAGE: &str = "\
<!doctype html><html><head><style>\
html, body { margin: 0; padding: 0; font-size: 16px; }\
#go { display: block; width: 120px; height: 32px; }\
#title { margin: 8px; font-size: 20px; }\
</style></head><body>\
<h1 id=\"title\">Authored Heading</h1>\
<button id=\"go\" aria-label=\"Shadow Button\">Go</button>\
</body></html>";

fn launcher() -> ProcessLauncher {
    let renderer = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.parent()
                .and_then(std::path::Path::parent)
                .map(|debug| debug.join("ae-renderer"))
        })
        .unwrap_or_else(|| std::path::PathBuf::from("target/debug/ae-renderer"));
    ProcessLauncher::SandboxedRenderer(renderer)
}

#[test]
fn accessibility_tree_and_bounds_come_from_the_child_not_the_shadow() -> TestResult {
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 400,
            height: 300,
        },
        launcher(),
        "https://a11y.test/page",
        PAGE,
    )?;
    let root = browser.root_frame();

    // Mutate only the child's document: rename the button, resize it, add a
    // new accessible landmark, and focus the renamed button.
    browser.evaluate_in_frame(
        root,
        "(function(){\
         var g=document.getElementById('go');\
         g.setAttribute('aria-label','Child Renamed');\
         g.style.width='123px';\
         var b=document.createElement('button');\
         b.id='added';b.setAttribute('aria-label','Child Added');\
         b.textContent='Added';document.body.appendChild(b);\
         g.focus();return 'ok';})()",
    )?;

    // The shadow document never saw those mutations.
    let shadow_added = browser.with_root_document(|doc| {
        doc.get_element_by_id("added")
            .map_err(|err| err.to_string())
    })??;
    assert!(
        shadow_added.is_none(),
        "shadow must not contain the child-created node"
    );

    let (submitted_before, settled_before, _) = browser.request_totals();
    let stitched = browser.stitched_accessibility_tree()?;
    let (submitted_after, settled_after, _) = browser.request_totals();
    assert!(
        submitted_after > submitted_before && settled_after > settled_before,
        "accessibility must issue a child request and settle its reply"
    );
    assert_eq!(browser.pending_requests(), 0);

    let renamed = stitched
        .iter()
        .find(|node| node.name == "Child Renamed")
        .ok_or("child-renamed button missing from stitched tree")?;
    assert_eq!(renamed.frame_id, root);
    assert_eq!(renamed.role, ae_a11y::Role::Button);
    assert!(renamed.focused, "child focus was on the renamed button");
    assert!(
        (renamed.bounds_in_root.width - 123.0).abs() <= 1.0,
        "bounds must be child layout: {:?}",
        renamed.bounds_in_root
    );
    assert!(
        stitched.iter().any(|node| node.name == "Child Added"),
        "child-created button missing from stitched tree"
    );
    assert!(
        !stitched.iter().any(|node| node.name == "Shadow Button"),
        "stale shadow name leaked into stitched tree"
    );

    // Second path resolves the same child-computed node and bounds.
    let target = browser
        .slot_a11y_target(root, "Child Renamed")?
        .ok_or("child-renamed node unresolved by id")?;
    let (_, target_bounds) = target;
    assert!(
        (target_bounds.width - renamed.bounds_in_root.width).abs() <= 0.5
            && (target_bounds.height - renamed.bounds_in_root.height).abs() <= 0.5,
        "slot path bounds {target_bounds:?} must match stitched {:?}",
        renamed.bounds_in_root
    );
    assert!(
        browser.slot_a11y_target(root, "Shadow Button")?.is_none(),
        "stale shadow name must not resolve"
    );

    // Focused id/bounds also answer from the child.
    assert_eq!(browser.focused_dom_id()?.as_deref(), Some("go"));
    assert_eq!(browser.focused_element_id().as_deref(), Some("go"));
    assert_eq!(browser.focused_control_value()?.as_deref(), Some("Go"));
    let (frame, focused) = browser
        .focused_local_bounds()?
        .ok_or("child focus produced no bounds")?;
    assert_eq!(frame, root);
    assert!((focused.width - 123.0).abs() <= 1.0, "{focused:?}");
    assert!(focused.height > 0.0, "{focused:?}");

    let (root_frame, root_bounds) = browser
        .focused_element_bounds()?
        .ok_or("root focused bounds missing")?;
    assert_eq!(root_frame, root);
    assert!((root_bounds.width - focused.width).abs() <= 0.5);
    assert!((root_bounds.height - focused.height).abs() <= 0.5);

    browser.shutdown()?;
    Ok(())
}
