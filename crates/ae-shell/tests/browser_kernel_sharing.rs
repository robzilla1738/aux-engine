#![forbid(unsafe_code)]
//! Integration test for HOST-06: one browser-wide `BrowserKernel` shared across
//! 20 tabs on 5 distinct sites, using 5 sandboxed `ae-renderer` processes, an
//! async spare pool bounded by memory pressure, and zero synchronous spawns.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ae_base::StoragePartitionId;
use ae_embed::sdk::HostSurface;
use ae_kernel::{BrowserKernel, MemoryPressure, SparePolicy};
use ae_shell::{InteractiveBrowser, ProcessLauncher, locate_renderer_binary};

fn launcher() -> Result<ProcessLauncher, Box<dyn std::error::Error>> {
    let bin = locate_renderer_binary()?;
    Ok(ProcessLauncher::SandboxedRenderer(bin))
}

fn total_rss_kb(pids: &BTreeSet<u32>) -> u64 {
    if pids.is_empty() {
        return 0;
    }
    let arg = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let Ok(output) = Command::new("ps").args(["-o", "rss=", "-p", &arg]).output() else {
        return 0;
    };
    if !output.status.success() {
        return 0;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u64>().ok())
        .sum()
}

fn open_twenty_tabs(
    launch: &ProcessLauncher,
    kernel: &Arc<Mutex<BrowserKernel>>,
    partition: StoragePartitionId,
    sites: &[&str],
) -> Result<(Vec<InteractiveBrowser>, BTreeSet<u32>), Box<dyn std::error::Error>> {
    let mut tabs = Vec::with_capacity(20);
    let mut site_pids: BTreeMap<usize, ae_base::ProcessId> = BTreeMap::new();
    let mut tab_ids = BTreeSet::new();
    let mut frame_ids = BTreeSet::new();
    let mut os_pids = BTreeSet::new();

    for idx in 0..20_usize {
        let site_idx = idx % sites.len();
        if idx < sites.len() {
            // Allow the background worker to replenish the single spare between distinct sites.
            let warmed = kernel
                .lock()
                .map_err(|_| "kernel lock poisoned")?
                .wait_for_spare(Duration::from_secs(10));
            assert!(
                warmed,
                "spare pool failed to replenish before site {site_idx}"
            );
        }
        let url = format!("{}tab-{idx}", sites[site_idx]);
        let html = format!(
            "<!doctype html><html><head><title>Tab {idx}</title></head>\
             <body><h1>Tab {idx}</h1><script>window.__tabId = {idx};</script></body></html>"
        );
        let browser = InteractiveBrowser::open_with_kernel(
            HostSurface::MacOS {
                layer_id: u64::try_from(idx + 1).unwrap_or(1),
            },
            launch.clone(),
            Arc::clone(kernel),
            partition,
            &url,
            &html,
            None,
        )?;
        let tab_id = browser
            .browser_tab_id()
            .ok_or("shared browser missing tab id")?;
        assert!(tab_ids.insert(tab_id), "duplicate browser tab id");
        let root_frame = browser.root_frame();
        assert!(frame_ids.insert(root_frame), "duplicate root frame id");
        let pid = browser.frame_process(root_frame)?;
        if let Some(&expected) = site_pids.get(&site_idx) {
            assert_eq!(pid, expected, "same-site tabs must share one renderer");
        } else {
            site_pids.insert(site_idx, pid);
        }
        if let Some(os_pid) = browser.renderer_os_pid(root_frame) {
            os_pids.insert(os_pid);
        }
        tabs.push(browser);
    }

    assert_eq!(site_pids.len(), 5);
    assert_eq!(
        site_pids.values().collect::<BTreeSet<_>>().len(),
        5,
        "five distinct sites must map to five distinct renderer processes"
    );
    Ok((tabs, os_pids))
}

#[test]
fn twenty_tabs_on_five_sites_share_five_sandboxed_renderers()
-> Result<(), Box<dyn std::error::Error>> {
    let launch = launcher()?;
    let ProcessLauncher::SandboxedRenderer(bin) = &launch;
    let mut raw_kernel = BrowserKernel::new(bin.clone());
    let _ = raw_kernel.set_spare_policy(SparePolicy {
        normal_spares: 1,
        moderate_spares: 0,
        critical_spares: 0,
    });
    assert!(
        raw_kernel.wait_for_spare(Duration::from_secs(10)),
        "async spare pool must warm initial sandboxed renderer"
    );
    let kernel = Arc::new(Mutex::new(raw_kernel));
    let sites = [
        "https://alpha.example/",
        "https://beta.example/",
        "https://gamma.example/",
        "https://delta.example/",
        "https://epsilon.example/",
    ];
    let (mut tabs, os_pids) =
        open_twenty_tabs(&launch, &kernel, StoragePartitionId::new(1), &sites)?;

    let stats = kernel.lock().map_err(|_| "kernel lock poisoned")?.stats();
    assert_eq!(stats.tabs, 20);
    assert_eq!(stats.live_renderers, 5);
    assert_eq!(stats.site_reuses, 15);
    assert_eq!(
        stats.sync_spawns, 0,
        "20 tabs across 5 sites must do zero synchronous spawns"
    );
    assert!(stats.idle_spares <= 1);
    assert_eq!(os_pids.len(), 5, "expected 5 unique OS renderer PIDs");

    let rss_kb = total_rss_kb(&os_pids);
    let _ = writeln!(
        std::io::stderr(),
        "HOST06_RSS_REPORT tabs=20 sites=5 renderers={} os_pids={} total_renderer_rss_kb={} \
         rss_per_tab_kb={} sync_spawns={} spare_hits={} site_reuses={} idle_spares={}",
        stats.live_renderers,
        os_pids.len(),
        rss_kb,
        rss_kb / 20,
        stats.sync_spawns,
        stats.spare_hits,
        stats.site_reuses,
        stats.idle_spares,
    );

    // Memory pressure trims the idle spare pool immediately.
    let warmed = kernel
        .lock()
        .map_err(|_| "kernel lock poisoned")?
        .wait_for_spare(Duration::from_secs(10));
    assert!(warmed);
    let trimmed = kernel
        .lock()
        .map_err(|_| "kernel lock poisoned")?
        .set_memory_pressure(MemoryPressure::Moderate);
    assert_eq!(trimmed, 1);
    assert_eq!(
        kernel
            .lock()
            .map_err(|_| "kernel lock poisoned")?
            .stats()
            .idle_spares,
        0
    );

    // Two tabs sharing alpha.example stay isolated in JS realm state.
    let alpha0_root = tabs[0].root_frame();
    let alpha5_root = tabs[5].root_frame();
    let first_alpha = tabs[0].evaluate_in_frame(alpha0_root, "String(window.__tabId)")?;
    let second_alpha = tabs[5].evaluate_in_frame(alpha5_root, "String(window.__tabId)")?;
    assert_eq!(first_alpha, "0");
    assert_eq!(second_alpha, "5");

    // Closing tab 0 (alpha.example) keeps tab 5 (alpha.example) alive on the same renderer.
    let first = tabs.remove(0);
    first.shutdown()?;
    let stats_after_close_one = kernel.lock().map_err(|_| "kernel lock poisoned")?.stats();
    assert_eq!(stats_after_close_one.tabs, 19);
    assert_eq!(stats_after_close_one.live_renderers, 5);
    let peer_root = tabs[4].root_frame();
    let still_alive = tabs[4].evaluate_in_frame(peer_root, "String(window.__tabId)")?;
    assert_eq!(still_alive, "5");

    // Shutting down all remaining tabs drops all 5 renderers.
    for tab in tabs {
        tab.shutdown()?;
    }
    let stats_end = kernel.lock().map_err(|_| "kernel lock poisoned")?.stats();
    assert_eq!(stats_end.tabs, 0);
    assert_eq!(stats_end.live_renderers, 0);
    let raw = Arc::try_unwrap(kernel)
        .map_err(|_| "kernel Arc still held")?
        .into_inner()
        .map_err(|_| "kernel lock poisoned")?;
    raw.shutdown();
    Ok(())
}
