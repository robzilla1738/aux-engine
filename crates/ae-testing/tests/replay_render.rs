//! End-to-end guard: the recorded 300-page corpus replays through the local
//! deterministic HTTP server and renders on the real `render_url` path with a
//! complete phase trace.

use std::path::Path;

use ae_base::phase_trace::Phase;
use ae_shell_headless::render::{RenderOptions, render_url};
use ae_testing::replay::{ReplayCorpus, ReplayServer};

type TestError = Box<dyn std::error::Error>;

#[test]
fn recorded_corpus_replays_and_renders_with_phase_trace() -> Result<(), TestError> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/perf/replay-corpus/300-pages.tsv");
    let corpus = ReplayCorpus::from_path(&path).map_err(std::io::Error::other)?;
    assert_eq!(corpus.pages.len(), 300);
    let server = ReplayServer::start(&corpus)?;
    let url = format!("{}{}", server.base_url(), corpus.pages[0]);
    let page = render_url(&url, &RenderOptions::new(320.0))?;
    assert!(server.request_count() >= 2, "document plus subresources");
    assert_ne!(page.png.len(), 0);
    assert_eq!(page.phase_trace.page_url.as_deref(), Some(url.as_str()));
    for phase in [
        Phase::Dns,
        Phase::Connect,
        Phase::Fetch,
        Phase::Parse,
        Phase::ScriptCompile,
        Phase::ScriptRun,
        Phase::Style,
        Phase::Layout,
        Phase::Paint,
        Phase::Raster,
        Phase::IdleWait,
    ] {
        assert!(
            page.phase_trace.phase_count(phase) > 0,
            "phase {} missing",
            phase.name()
        );
    }
    assert!(page.phase_trace.lcp_area_px2.unwrap_or(0) > 0);
    assert!(page.phase_trace.first_paint_ns().is_some());
    assert!(page.phase_trace.load_ns().is_some());
    assert!(
        page.phase_trace
            .to_json()
            .contains("\"schema\":\"aux-engine/phase-trace@1\"")
    );
    Ok(())
}
