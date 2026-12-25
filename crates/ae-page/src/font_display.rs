//! The font display timeline of `@font-face` downloads that a page renders
//! without waiting for: invisible text in the block period, the swap when the
//! font arrives, and no swap once the swap period is over.
//!
//! Spec: CSS Fonts Level 4 §4.9 (`font-display`).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ae_text::{FontDisplay, FontDisplayState};

/// One download that a render has had to do without.
#[derive(Debug)]
struct Download {
    requested: Instant,
    arrived: Option<Instant>,
}

/// When each `@font-face` download of one document started and ended.
#[derive(Debug, Default)]
pub(crate) struct FontTimeline {
    /// Keyed by canonical resolved URL.
    downloads: HashMap<String, Download>,
    /// When the first face that is invisible now leaves its block period.
    next_change: Option<Instant>,
}

impl FontTimeline {
    /// Forgets the deadline of the previous font set, before a new one is
    /// assembled.
    pub(crate) fn begin_assembly(&mut self) {
        self.next_change = None;
    }

    /// The state of a face whose bytes at `url` are still on their way.
    pub(crate) fn pending(
        &mut self,
        url: &str,
        display: FontDisplay,
        now: Instant,
    ) -> FontDisplayState {
        let requested = self
            .downloads
            .entry(url.to_owned())
            .or_insert(Download {
                requested: now,
                arrived: None,
            })
            .requested;
        let state = display.state_at(elapsed_ms(requested, now), false, false);
        if state == FontDisplayState::Invisible {
            let end = requested + Duration::from_millis(display.block_period_ms());
            self.next_change = Some(self.next_change.map_or(end, |next| next.min(end)));
        }
        state
    }

    /// The state of a face whose bytes at `url` are here. A download that
    /// outlived the block and swap periods of `display` is not used.
    pub(crate) fn loaded(
        &mut self,
        url: &str,
        display: FontDisplay,
        now: Instant,
    ) -> FontDisplayState {
        let Some(download) = self.downloads.get_mut(url) else {
            return FontDisplayState::Loaded;
        };
        let arrived = *download.arrived.get_or_insert(now);
        display.state_at(elapsed_ms(download.requested, arrived), true, false)
    }

    /// Records that `url` has settled, and whether a render was waiting for it.
    pub(crate) fn arrived(&mut self, url: &str, now: Instant) -> bool {
        match self.downloads.get_mut(url) {
            Some(download) if download.arrived.is_none() => {
                download.arrived = Some(now);
                true
            }
            _ => false,
        }
    }

    /// When the current font set stops being right without any arrival.
    pub(crate) const fn next_change(&self) -> Option<Instant> {
        self.next_change
    }

    /// Whether a block period has ended since the font set was assembled.
    pub(crate) fn expired(&self, now: Instant) -> bool {
        self.next_change.is_some_and(|end| end <= now)
    }
}

/// Whole milliseconds from `from` to `to`, saturating.
fn elapsed_ms(from: Instant, to: Instant) -> u64 {
    u64::try_from(to.saturating_duration_since(from).as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ae_dom::Document;

    use super::{Duration, FontDisplay, FontDisplayState, FontTimeline, Instant};
    use crate::load::net_loader::SharedSubresourceCache;
    use crate::load::progressive::ResourceInvalidation;
    use crate::render::{LiveRenderCache, RenderOptions, render_live_document_view_cached};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const URL: &str = "http://fonts.test/a.ttf";
    /// The dark pixels of Ahem's `X` at 40px: its whole em square.
    const WEBFONT_INK: usize = 1600;

    /// One live document whose webfont the test delivers by hand.
    struct Page {
        document: Document,
        options: RenderOptions,
        downloads: SharedSubresourceCache,
        cache: LiveRenderCache,
    }

    impl Page {
        fn open(display: &str) -> Result<Self, Box<dyn std::error::Error>> {
            let mut document = Document::new()?;
            document.set_document_html(&format!(
                "<!doctype html><style>@font-face {{ font-family: W; src: url(a.ttf); \
                 font-display: {display} }} body {{ margin: 0; font: 40px/1 W }}</style>X"
            ))?;
            let downloads = SharedSubresourceCache::new();
            let mut options = RenderOptions::new(80.0);
            options.viewport_height = 40.0;
            options.document_url = Some("http://fonts.test/".to_owned());
            options.subresource_cache = Some(downloads.clone());
            options.non_blocking_subresources = true;
            Ok(Self {
                document,
                options,
                downloads,
                cache: LiveRenderCache::new(),
            })
        }

        fn ink(&mut self) -> Result<usize, Box<dyn std::error::Error>> {
            let frame =
                render_live_document_view_cached(&self.document, &self.options, &mut self.cache)?;
            let (pixels, _) = frame.image.pixels.as_chunks::<4>();
            Ok(pixels.iter().filter(|pixel| pixel[0] < 128).count())
        }

        fn deliver(&mut self) -> TestResult {
            let ahem = PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt/fonts/Ahem.ttf");
            self.downloads.insert_ready(
                URL.to_owned(),
                Some("font/ttf".to_owned()),
                std::fs::read(ahem)?.into(),
                URL.to_owned(),
            );
            self.cache.invalidate_for_resource_arrival(
                ResourceInvalidation::ImagesOnly,
                &[URL.to_owned()],
            );
            Ok(())
        }

        /// Waits out a 100ms block period.
        fn outlast_short_block_period(&mut self) {
            std::thread::sleep(Duration::from_millis(150));
            assert!(self.cache.end_font_periods());
        }
    }

    fn assert_fallback_ink(ink: usize) {
        assert!(
            ink > 50 && ink < WEBFONT_INK * 3 / 4,
            "not the fallback: {ink}"
        );
    }

    /// Spec: CSS Fonts 4 §4.9 — `block` paints nothing while it waits, and
    /// swaps the font in when it arrives.
    #[test]
    fn block_hides_text_until_the_font_arrives() -> TestResult {
        let mut page = Page::open("block")?;
        assert_eq!(page.ink()?, 0);
        let wait = page.cache.font_period_ends_in().ok_or("no block period")?;
        assert!(wait > Duration::from_secs(2) && wait <= Duration::from_secs(3));
        assert!(!page.cache.end_font_periods());
        page.deliver()?;
        assert_eq!(page.ink()?, WEBFONT_INK);
        assert_eq!(page.cache.font_period_ends_in(), None);
        Ok(())
    }

    /// Spec: CSS Fonts 4 §4.9 — `swap` shows the fallback at once.
    #[test]
    fn swap_shows_the_fallback_and_then_the_font() -> TestResult {
        let mut page = Page::open("swap")?;
        assert_fallback_ink(page.ink()?);
        assert_eq!(page.cache.font_period_ends_in(), None);
        page.deliver()?;
        assert_eq!(page.ink()?, WEBFONT_INK);
        Ok(())
    }

    /// Spec: CSS Fonts 4 §4.9 — `fallback` hides text for 100ms and still
    /// swaps within the following 3s.
    #[test]
    fn fallback_hides_text_briefly_and_still_swaps() -> TestResult {
        let mut page = Page::open("fallback")?;
        assert_eq!(page.ink()?, 0);
        page.outlast_short_block_period();
        assert_fallback_ink(page.ink()?);
        page.deliver()?;
        assert_eq!(page.ink()?, WEBFONT_INK);
        Ok(())
    }

    /// Spec: CSS Fonts 4 §4.9 — `optional` has no swap period, so a font that
    /// misses the block period is not used by this document.
    #[test]
    fn optional_keeps_the_fallback_when_the_font_is_late() -> TestResult {
        let mut page = Page::open("optional")?;
        assert_eq!(page.ink()?, 0);
        page.outlast_short_block_period();
        page.deliver()?;
        assert_fallback_ink(page.ink()?);
        Ok(())
    }

    /// Spec: CSS Fonts 4 §4.9 — a failed download shows the fallback without
    /// waiting out the block period.
    #[test]
    fn a_failed_download_ends_the_wait() -> TestResult {
        let mut page = Page::open("block")?;
        assert_eq!(page.ink()?, 0);
        page.downloads.insert_failed(
            URL.to_owned(),
            crate::load::page_loader::ResourceFailure::new(
                URL,
                Some(URL.to_owned()),
                crate::load::page_loader::ResourceFailureReason::HttpStatus(404),
            ),
        );
        page.cache.invalidate_for_resource_arrival(
            ResourceInvalidation::FontsAndLayout,
            &[URL.to_owned()],
        );
        assert_fallback_ink(page.ink()?);
        assert_eq!(page.cache.font_period_ends_in(), None);
        Ok(())
    }

    #[test]
    fn a_download_past_its_swap_period_is_never_used() {
        let mut timeline = FontTimeline::default();
        let start = Instant::now();
        let late = start + Duration::from_millis(3_200);
        assert_eq!(
            timeline.pending("u", FontDisplay::Fallback, start),
            FontDisplayState::Invisible
        );
        assert_eq!(
            timeline.next_change(),
            Some(start + Duration::from_millis(100))
        );
        assert!(timeline.arrived("u", late));
        assert_eq!(
            timeline.loaded("u", FontDisplay::Fallback, late),
            FontDisplayState::Fallback
        );
        // The same bytes are in time for a face that waits without limit.
        assert_eq!(
            timeline.loaded("u", FontDisplay::Swap, late),
            FontDisplayState::Loaded
        );
    }
}
