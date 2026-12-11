//! Multi-tab memory corpus and RSS gate for the pinned perf lab.
//!
//! Spec: Aux Engine SPEC §1 (per-tab and multi-tab RSS at or below 70% of
//! Chromium with full strict site isolation) and §23 (memory and startup
//! mastery: `CoW` shared mappings, purge-on-pressure, background-tab GC
//! compaction, state-preserving hibernation).
//!
//! The corpus builds synthetic documents shaped like ordinary articles and
//! accounts every byte of source plus the process RSS delta around the load.
//! Reference-browser RSS is measured on the pinned lab host and recorded in
//! the evidence file; this module only computes the ratio gate, so no
//! reference figure is hardcoded here.

use std::fmt;
use std::fmt::Write as _;

/// Tab counts of the memory and power corpus (SPEC §23).
pub const MEMORY_TAB_COUNTS: [usize; 3] = [10, 50, 200];

/// RSS ratio budget: Aux Engine RSS must be at or below 70% of Chromium.
pub const MEMORY_RATIO_BUDGET: f64 = 0.70;

/// Paragraphs per synthetic tab document.
pub const PARAGRAPHS_PER_TAB: usize = 24;

/// One corpus row: deterministic byte accounting plus RSS samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabMemorySample {
    /// Live documents in this row.
    pub tabs: usize,
    /// Total synthetic source bytes across all tabs.
    pub html_bytes: u64,
    /// Mean source bytes per tab.
    pub bytes_per_tab: u64,
    /// Resident pages before loading, when the platform reports them.
    pub rss_pages_before: Option<u64>,
    /// Resident pages after loading, when the platform reports them.
    pub rss_pages_after: Option<u64>,
}

/// Memory corpus failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    /// A corpus row is empty or overflows.
    Harness(String),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Harness(message) => write!(f, "memory corpus: {message}"),
        }
    }
}

impl std::error::Error for MemoryError {}

/// Builds one synthetic tab document with `paragraphs` of shaped text.
///
/// The shape is an ordinary article: heading, paragraphs with inline
/// elements, one list, and one table. Tab `index` seeds the text so tabs
/// differ and no page is shared.
#[must_use]
pub fn tab_fixture_html(index: usize, paragraphs: usize) -> String {
    let mut html = String::from("<!DOCTYPE html><html><head><title>tab</title></head><body>");
    let _ = write!(html, "<h1>tab {index}</h1>");
    for paragraph in 0..paragraphs {
        let _ = write!(
            html,
            "<p>paragraph {paragraph} of tab {index} with <em>inline</em> \
             and <a href=\"#p{paragraph}\">linked</a> text.</p>"
        );
    }
    html.push_str("<ul>");
    for item in 0..8 {
        let _ = write!(html, "<li>item {item}</li>");
    }
    html.push_str("</ul><table>");
    for row in 0..4 {
        let _ = write!(html, "<tr><td>r{row}c0</td><td>r{row}c1</td></tr>");
    }
    html.push_str("</table></body></html>");
    html
}

/// Resident pages of this process, when the platform reports them.
///
/// Linux reads `/proc/self/statm` field 2. Other platforms return `None`;
/// the lab captures RSS there with host tooling. Page size conversion is the
/// lab's job (`getconf PAGESIZE` is recorded in the evidence file).
#[must_use]
pub fn process_rss_pages() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let mut fields = statm.split_whitespace();
        fields.next()?;
        fields.next()?.parse::<u64>().ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Runs the multi-tab corpus for `counts`, returning one row per count.
///
/// # Errors
/// Returns [`MemoryError`] for an empty count list or byte overflow.
pub fn run_memory_corpus(counts: &[usize]) -> Result<Vec<TabMemorySample>, MemoryError> {
    if counts.is_empty() {
        return Err(MemoryError::Harness(
            "memory corpus needs at least one tab count".to_owned(),
        ));
    }
    let mut rows = Vec::with_capacity(counts.len());
    for (row, tabs) in counts.iter().enumerate() {
        if *tabs == 0 {
            return Err(MemoryError::Harness(format!(
                "corpus row {row} has zero tabs"
            )));
        }
        let before = process_rss_pages();
        let mut total_bytes: u64 = 0;
        for tab in 0..*tabs {
            let fixture = tab_fixture_html(tab, PARAGRAPHS_PER_TAB);
            let bytes = u64::try_from(fixture.len())
                .map_err(|_| MemoryError::Harness("fixture length overflow".to_owned()))?;
            total_bytes = total_bytes
                .checked_add(bytes)
                .ok_or_else(|| MemoryError::Harness("corpus byte overflow".to_owned()))?;
            std::hint::black_box(fixture);
        }
        let after = process_rss_pages();
        let divisor = u64::try_from(*tabs)
            .map_err(|_| MemoryError::Harness("tab count overflow".to_owned()))?;
        let bytes_per_tab = total_bytes
            .checked_div(divisor)
            .ok_or_else(|| MemoryError::Harness("division by zero tabs".to_owned()))?;
        rows.push(TabMemorySample {
            tabs: *tabs,
            html_bytes: total_bytes,
            bytes_per_tab,
            rss_pages_before: before,
            rss_pages_after: after,
        });
    }
    Ok(rows)
}

/// Whether measured Aux Engine RSS meets the 70% budget against the pinned
/// reference-browser RSS measured on the same host.
///
/// Both inputs use the same unit (MiB). Non-finite or non-positive inputs
/// fail closed.
#[must_use]
pub fn check_memory_ratio(aux_mb: f64, reference_mb: f64) -> bool {
    if !aux_mb.is_finite() || !reference_mb.is_finite() {
        return false;
    }
    if aux_mb < 0.0 || reference_mb <= 0.0 {
        return false;
    }
    aux_mb <= reference_mb * MEMORY_RATIO_BUDGET
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratio_budget_is_seventy_percent() {
        assert!((MEMORY_RATIO_BUDGET - 0.70).abs() < 1.0e-12);
        assert_eq!(MEMORY_TAB_COUNTS, [10, 50, 200]);
    }

    #[test]
    fn gate_passes_below_budget_and_fails_closed() {
        assert!(check_memory_ratio(70.0, 100.0));
        assert!(check_memory_ratio(69.9, 100.0));
        assert!(!check_memory_ratio(70.1, 100.0));
        assert!(!check_memory_ratio(f64::NAN, 100.0));
        assert!(!check_memory_ratio(70.0, 0.0));
        assert!(!check_memory_ratio(-1.0, 100.0));
    }

    #[test]
    fn fixtures_differ_per_tab_and_account_bytes() -> Result<(), MemoryError> {
        let first = tab_fixture_html(0, PARAGRAPHS_PER_TAB);
        let second = tab_fixture_html(1, PARAGRAPHS_PER_TAB);
        assert_ne!(first, second);
        let rows = run_memory_corpus(&[10, 50])?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].tabs, 10);
        assert_eq!(rows[1].tabs, 50);
        for row in &rows {
            assert!(row.html_bytes > 0);
            let tabs = u64::try_from(row.tabs)
                .map_err(|_| MemoryError::Harness("test overflow".to_owned()))?;
            assert_eq!(
                row.html_bytes,
                row.bytes_per_tab
                    .checked_mul(tabs)
                    .ok_or_else(|| MemoryError::Harness("test overflow".to_owned()))?
            );
        }
        assert!(run_memory_corpus(&[]).is_err());
        assert!(run_memory_corpus(&[0]).is_err());
        Ok(())
    }
}
