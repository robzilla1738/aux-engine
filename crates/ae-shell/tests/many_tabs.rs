#![forbid(unsafe_code)]
//! Hundreds of tabs on one site, which all share its one renderer process.
//!
//! The only test in this binary: it counts the descriptors of the whole process.

use std::sync::{Arc, Mutex};

use ae_base::StoragePartitionId;
use ae_embed::sdk::HostSurface;
use ae_kernel::BrowserKernel;
use ae_shell::{InteractiveBrowser, ProcessLauncher, locate_renderer_binary};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TABS: usize = 120;

fn open_descriptors() -> Result<usize, std::io::Error> {
    Ok(std::fs::read_dir("/dev/fd")?.count())
}

#[test]
fn a_hundred_and_twenty_tabs_open_on_one_site() -> TestResult {
    let launch = ProcessLauncher::SandboxedRenderer(locate_renderer_binary()?);
    let ProcessLauncher::SandboxedRenderer(bin) = &launch;
    let kernel = Arc::new(Mutex::new(BrowserKernel::new(bin.clone())));
    let mut tabs = Vec::new();
    let mut descriptors_after_first = 0;
    for index in 0..TABS {
        let tab = InteractiveBrowser::open_with_kernel(
            HostSurface::Headless {
                width: 320,
                height: 240,
            },
            launch.clone(),
            Arc::clone(&kernel),
            StoragePartitionId::new(1),
            &format!("https://many.test/tab-{index}"),
            &format!("<!doctype html><p id=mark>tab {index}</p>"),
            None,
        )
        .map_err(|err| format!("tab {index}: {err}"))?;
        tabs.push(tab);
        if index == 0 {
            descriptors_after_first = open_descriptors()?;
        }
    }
    // Every tab is still its own live document, the first one included.
    for (index, tab) in tabs.iter_mut().enumerate() {
        let root = tab.root_frame();
        assert_eq!(
            tab.evaluate_in_frame(root, "document.getElementById('mark').textContent")?,
            format!("tab {index}")
        );
    }
    // A tab costs its frame ring and no more, so hundreds fit under the usual
    // per-process descriptor limits.
    let added = open_descriptors()?.saturating_sub(descriptors_after_first);
    assert!(
        added < TABS + TABS / 4,
        "{added} descriptors for {} more tabs",
        TABS - 1
    );
    // Closing a tab frees its ring, also after the tab has gone elsewhere.
    for (index, tab) in tabs.iter_mut().enumerate() {
        tab.navigate_root(
            &format!("https://many.test/tab-{index}/next"),
            &format!("<!doctype html><p id=mark>next {index}</p>"),
        )?;
    }
    for tab in tabs.drain(1..) {
        tab.shutdown()?;
    }
    let left = open_descriptors()?.saturating_sub(descriptors_after_first);
    assert!(left < TABS / 10, "{left} descriptors left by closed tabs");
    let root = tabs[0].root_frame();
    assert_eq!(
        tabs[0].evaluate_in_frame(root, "document.getElementById('mark').textContent")?,
        "next 0"
    );
    Ok(())
}
