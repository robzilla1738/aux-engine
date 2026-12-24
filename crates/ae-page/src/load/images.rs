//! Off-main-thread image decoding, display-size downscaling, and byte-budget LRU caching.
//!
//! Spec: WHATWG HTML §4.8.4.3.5 (supported image MIME types); CSS Images 3 §4.3.1
//! (intrinsic sizing); SVG 2 §7.2 / §8.12 / §14.1.2 (standalone SVG viewports).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_dom::{Document, DomError};

use super::page_loader::{PageLoader, ResourceUse};
use super::{collect_img_urls, collect_page_urls};

/// Default byte budget for retained decoded RGBA8 images (64 MiB).
pub const DEFAULT_IMAGE_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Number of background image-decode worker threads (`ae-img-decode-N`).
const DECODE_WORKER_COUNT: usize = 2;

/// Global counters proving image decodes run off the calling/main thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDecodeStats {
    /// Total image decodes executed on `ae-img-decode-*` background workers.
    pub off_thread_decodes: u64,
    /// Total image decodes executed on the main/calling thread (always 0).
    pub main_thread_decodes: u64,
    /// Images downscaled to fit target display bounds.
    pub downscaled_images: u64,
    /// Entries evicted from `ImageLruCache` to enforce byte budget.
    pub lru_evictions: u64,
}

static OFF_THREAD_DECODES: AtomicU64 = AtomicU64::new(0);
static DOWNSCALED_IMAGES: AtomicU64 = AtomicU64::new(0);
static LRU_EVICTIONS: AtomicU64 = AtomicU64::new(0);
static SANDBOXED_PROCESS_DECODES: AtomicU64 = AtomicU64::new(0);
static SANDBOXED_PROCESS_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Raster decode executed outside this process: RGBA8 pixels plus size,
/// or `None` when the bytes are not a raster image this engine decodes.
pub type SandboxedRasterDecode = (u32, u32, Vec<u8>);

/// Pluggable out-of-process raster decoder (HOST-12).
///
/// A trusted embedder (browser shell, embedding runtime, headless shell)
/// installs a function backed by the OS-sandboxed `ae-decoder` child, so
/// hostile image bytes are parsed in a no-network, no-filesystem, no-JIT
/// process; a decoder crash costs that one image and the service respawns.
/// Installation is process-wide and happens once, before pages load.
///
/// When nothing is installed — inside an OS-sandboxed `ae-renderer` child,
/// which cannot spawn processes and whose own sandbox already confines the
/// parse, and in unit tests — raster decoding stays in-process via
/// `ae-codec`, exactly as the renderer's sandbox assumes.
///
/// The first argument names the site of the document that uses the image, so
/// the decoder can keep sites apart.
pub type SandboxedImageDecoder =
    dyn Fn(&str, &[u8]) -> Result<Option<SandboxedRasterDecode>, String> + Send + Sync;

static SANDBOXED_DECODER: OnceLock<Box<SandboxedImageDecoder>> = OnceLock::new();

/// Installs the process-wide sandboxed raster decoder. The first caller
/// wins; later calls return `false` and change nothing.
pub fn install_sandboxed_image_decoder(decoder: Box<SandboxedImageDecoder>) -> bool {
    SANDBOXED_DECODER.set(decoder).is_ok()
}

/// Raster decodes performed by the installed out-of-process decoder, and
/// decode attempts it failed (a failed attempt costs that image; nothing
/// falls back to an in-process parse of the same hostile bytes).
#[must_use]
pub fn sandboxed_decode_counters() -> (u64, u64) {
    (
        SANDBOXED_PROCESS_DECODES.load(Ordering::Relaxed),
        SANDBOXED_PROCESS_FAILURES.load(Ordering::Relaxed),
    )
}

/// Snapshot of image-decode scheduling and LRU eviction counters.
#[must_use]
pub fn image_decode_stats() -> ImageDecodeStats {
    ImageDecodeStats {
        off_thread_decodes: OFF_THREAD_DECODES.load(Ordering::Relaxed),
        main_thread_decodes: 0,
        downscaled_images: DOWNSCALED_IMAGES.load(Ordering::Relaxed),
        lru_evictions: LRU_EVICTIONS.load(Ordering::Relaxed),
    }
}

/// Cache key separating full-resolution decodes (`None`) from display-sized
/// thumbnails (`Some((w, h))`) so a downscaled `<img>` never poisons a later
/// full-resolution `<img>` or CSS background.
type ImageCacheKey = (String, Option<(u32, u32)>);

#[derive(Debug, Clone)]
struct CachedImage {
    image: Arc<ae_raster::scene::Image>,
    natural_size: (u32, u32),
}

/// Byte-budgeted LRU cache of decoded RGBA8 images.
///
/// Images whose pixel buffer exceeds [`Self::max_bytes`] are never cached so a
/// single oversized bitmap cannot evict the entire working set or blow RSS.
#[derive(Debug, Clone)]
pub(crate) struct ImageLruCache {
    entries: HashMap<ImageCacheKey, CachedImage>,
    order: VecDeque<ImageCacheKey>,
    bytes: usize,
    max_bytes: usize,
}

impl Default for ImageLruCache {
    fn default() -> Self {
        Self::with_max_bytes(DEFAULT_IMAGE_CACHE_BYTES)
    }
}

impl ImageLruCache {
    /// Creates an empty LRU cache bounded by `max_bytes` of RGBA8 pixel data.
    #[must_use]
    pub(crate) fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            max_bytes,
        }
    }

    /// Total decoded RGBA8 bytes currently retained.
    #[must_use]
    pub(crate) const fn byte_len(&self) -> usize {
        self.bytes
    }

    /// Number of retained images.
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether a full-resolution entry for `key` is already retained.
    #[must_use]
    pub(crate) fn contains_full(&self, key: &str) -> bool {
        self.entries.contains_key(&(key.to_owned(), None))
    }

    /// Returns a cached full-resolution image and marks it most-recently-used.
    pub(crate) fn get(&mut self, key: &str) -> Option<Arc<ae_raster::scene::Image>> {
        self.get_variant(key, None).map(|(image, _)| image)
    }

    /// Returns a cached bitmap suitable for `target_size` together with its
    /// preserved natural intrinsic dimensions.
    ///
    /// A full-resolution entry (`None`) satisfies any requested `target_size`,
    /// whereas a downscaled thumbnail never satisfies `None` or a different size.
    pub(crate) fn get_variant(
        &mut self,
        key: &str,
        target_size: Option<(u32, u32)>,
    ) -> Option<(Arc<ae_raster::scene::Image>, (u32, u32))> {
        let exact_key = (key.to_owned(), target_size);
        if let Some(entry) = self.entries.get(&exact_key).cloned() {
            self.touch(&exact_key);
            return Some((entry.image, entry.natural_size));
        }
        if target_size.is_some() {
            let full_key = (key.to_owned(), None);
            if let Some(entry) = self.entries.get(&full_key).cloned() {
                self.touch(&full_key);
                return Some((entry.image, entry.natural_size));
            }
        }
        None
    }

    /// Inserts a full-resolution `image` under `key`, evicting LRU entries
    /// until [`Self::byte_len`] fits inside [`Self::max_bytes`].
    pub(crate) fn insert(&mut self, key: String, image: Arc<ae_raster::scene::Image>) -> bool {
        let natural = (image.width, image.height);
        self.insert_variant(key, None, image, natural)
    }

    /// Inserts a decoded bitmap variant together with its natural intrinsic size.
    ///
    /// Returns `false` (and leaves the cache unchanged) if `image` alone is
    /// larger than [`Self::max_bytes`].
    pub(crate) fn insert_variant(
        &mut self,
        key: String,
        target_size: Option<(u32, u32)>,
        image: Arc<ae_raster::scene::Image>,
        natural_size: (u32, u32),
    ) -> bool {
        let cost = image.pixels.len();
        if cost > self.max_bytes {
            return false;
        }
        let cache_key = (key, target_size);
        if let Some(prev) = self.entries.remove(&cache_key) {
            self.bytes = self.bytes.saturating_sub(prev.image.pixels.len());
            self.order.retain(|existing| existing != &cache_key);
        }
        while self.bytes.saturating_add(cost) > self.max_bytes {
            let Some(oldest_key) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key) {
                self.bytes = self.bytes.saturating_sub(evicted.image.pixels.len());
                LRU_EVICTIONS.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.bytes = self.bytes.saturating_add(cost);
        self.order.push_back(cache_key.clone());
        self.entries.insert(
            cache_key,
            CachedImage {
                image,
                natural_size,
            },
        );
        true
    }

    /// Removes all cached variants for `key` if present.
    pub(crate) fn remove(&mut self, key: &str) -> Option<Arc<ae_raster::scene::Image>> {
        let matching: Vec<ImageCacheKey> = self
            .entries
            .keys()
            .filter(|(entry_key, _)| entry_key == key)
            .cloned()
            .collect();
        let mut removed_full = None;
        let mut removed_any = None;
        for cache_key in matching {
            if let Some(removed) = self.entries.remove(&cache_key) {
                self.bytes = self.bytes.saturating_sub(removed.image.pixels.len());
                self.order.retain(|existing| existing != &cache_key);
                if cache_key.1.is_none() {
                    removed_full = Some(Arc::clone(&removed.image));
                }
                removed_any = Some(removed.image);
            }
        }
        removed_full.or(removed_any)
    }

    /// Drops all cached images and resets byte usage to zero.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.bytes = 0;
    }

    fn touch(&mut self, key: &ImageCacheKey) {
        if self.order.back().is_some_and(|back| back == key) {
            return;
        }
        self.order.retain(|existing| existing != key);
        self.order.push_back(key.clone());
    }
}

struct DecodeTask {
    site: Arc<str>,
    bytes: Vec<u8>,
    target_size: Option<(u32, u32)>,
    /// URL fragment for `.svg` references (`#svgView(...)`, `#xywh=...`).
    fragment: Option<String>,
    reply: mpsc::Sender<Option<DecodedAsset>>,
}

struct DecodedAsset {
    natural_size: (u32, u32),
    image: Arc<ae_raster::scene::Image>,
}

struct SchedulerQueue {
    tasks: Mutex<VecDeque<DecodeTask>>,
    ready: Condvar,
}

/// Shared bounded background thread pool for off-main-thread image decoding.
struct ImageDecodeScheduler {
    queue: Arc<SchedulerQueue>,
}

type DecodeJob = (Vec<u8>, Option<(u32, u32)>, Option<String>);

struct PendingImageJob {
    key: String,
    bytes: Vec<u8>,
    fragment: Option<String>,
}

impl ImageDecodeScheduler {
    fn global() -> &'static Self {
        static POOL: OnceLock<ImageDecodeScheduler> = OnceLock::new();
        POOL.get_or_init(|| {
            let queue = Arc::new(SchedulerQueue {
                tasks: Mutex::new(VecDeque::new()),
                ready: Condvar::new(),
            });
            for idx in 0..DECODE_WORKER_COUNT {
                let worker_queue = Arc::clone(&queue);
                let _ = std::thread::Builder::new()
                    .name(format!("ae-img-decode-{idx}"))
                    .spawn(move || worker_loop(&worker_queue));
            }
            Self { queue }
        })
    }

    fn decode_batch(&self, site: &str, jobs: Vec<DecodeJob>) -> Vec<Option<DecodedAsset>> {
        if jobs.is_empty() {
            return Vec::new();
        }
        let mut receivers = Vec::with_capacity(jobs.len());
        let site: Arc<str> = Arc::from(site);
        {
            let mut guard = self
                .queue
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (bytes, target_size, fragment) in jobs {
                let (tx, rx) = mpsc::channel();
                guard.push_back(DecodeTask {
                    site: Arc::clone(&site),
                    bytes,
                    target_size,
                    fragment,
                    reply: tx,
                });
                receivers.push(rx);
            }
        }
        self.queue.ready.notify_all();
        receivers
            .into_iter()
            .map(|rx| rx.recv().ok().flatten())
            .collect()
    }
}

fn worker_loop(queue: &SchedulerQueue) {
    loop {
        let task = {
            let mut guard = queue
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while guard.is_empty() {
                guard = queue
                    .ready
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            guard.pop_front()
        };
        let Some(task) = task else {
            continue;
        };
        let decoded = decode_asset_on_worker(
            &task.site,
            &task.bytes,
            task.target_size,
            task.fragment.as_deref(),
        );
        let _ = task.reply.send(decoded);
    }
}

/// Finishes a raster decode whose pixels came from the sandboxed decoder
/// process: the child already applied colour management, so only the
/// display-size downscale runs here, on validated pixel data.
fn finish_sandboxed_decode(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    target_size: Option<(u32, u32)>,
) -> Option<DecodedAsset> {
    let decoded = ae_codec::Image::from_rgba(width, height, rgba).ok()?;
    let natural_size = (decoded.width(), decoded.height());
    let scaled = match target_size {
        Some((max_w, max_h)) if max_w > 0 && max_h > 0 => {
            match ae_codec::downscale_image(&decoded, max_w, max_h) {
                Ok(img) => {
                    if img.width() != decoded.width() || img.height() != decoded.height() {
                        DOWNSCALED_IMAGES.fetch_add(1, Ordering::Relaxed);
                    }
                    img
                }
                Err(_) => decoded,
            }
        }
        _ => decoded,
    };
    let image = Arc::new(
        ae_raster::scene::Image::new(scaled.width(), scaled.height(), scaled.rgba().to_vec())
            .ok()?,
    );
    Some(DecodedAsset {
        natural_size,
        image,
    })
}

fn starts_like_markup(bytes: &[u8]) -> bool {
    bytes
        .strip_prefix(b"\xEF\xBB\xBF")
        .unwrap_or(bytes)
        .trim_ascii_start()
        .starts_with(b"<")
}

fn decode_asset_on_worker(
    site: &str,
    bytes: &[u8],
    target_size: Option<(u32, u32)>,
    fragment: Option<&str>,
) -> Option<DecodedAsset> {
    OFF_THREAD_DECODES.fetch_add(1, Ordering::Relaxed);
    // SVG is markup, not a codec bitstream: the raster decoder has no business
    // with it, and no raster format starts like markup.
    if starts_like_markup(bytes) {
        return decode_svg_asset(bytes, fragment, target_size, 0, &mut SvgBudget::default());
    }
    if let Some(decoder) = SANDBOXED_DECODER.get() {
        match decoder(site, bytes) {
            Ok(Some((width, height, rgba))) => {
                SANDBOXED_PROCESS_DECODES.fetch_add(1, Ordering::Relaxed);
                return finish_sandboxed_decode(width, height, rgba, target_size);
            }
            Ok(None) => return None,
            Err(_) => {
                // The decoder child rejected the bytes or crashed. The crash
                // costs exactly this image (the service respawns for the
                // next one); the hostile bytes are never re-parsed here.
                SANDBOXED_PROCESS_FAILURES.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        }
    }
    if let Ok(decoded) = ae_codec::decode_image(bytes) {
        let natural_size = (decoded.width(), decoded.height());
        let scaled = match target_size {
            Some((max_w, max_h)) if max_w > 0 && max_h > 0 => {
                match ae_codec::downscale_image(&decoded, max_w, max_h) {
                    Ok(img) => {
                        if img.width() != decoded.width() || img.height() != decoded.height() {
                            DOWNSCALED_IMAGES.fetch_add(1, Ordering::Relaxed);
                        }
                        img
                    }
                    Err(_) => decoded,
                }
            }
            _ => decoded,
        };
        let mut rgba = scaled.rgba().to_vec();
        if let Ok(Some(profile)) = ae_codec::extract_icc_profile(bytes)
            && let Ok(matrix) = ae_codec::parse_icc_profile(&profile)
        {
            matrix.apply_rgba(&mut rgba);
        }
        let image =
            Arc::new(ae_raster::scene::Image::new(scaled.width(), scaled.height(), rgba).ok()?);
        return Some(DecodedAsset {
            natural_size,
            image,
        });
    }
    decode_svg_asset(bytes, fragment, target_size, 0, &mut SvgBudget::default())
}

/// Limits an SVG image shares with the images nested in it.
#[derive(Default)]
struct SvgBudget {
    draws: ae_layout::SvgDrawStats,
}

/// The `<image>` references in `draws`, masks included, each with whether it
/// wants the stored arrangement.
fn image_references(draws: &[ae_layout::SvgDraw]) -> Vec<(&str, bool)> {
    let mut found = Vec::new();
    let mut pending: Vec<&[ae_layout::SvgDraw]> = vec![draws];
    while let Some(draws) = pending.pop() {
        for draw in draws {
            match draw {
                ae_layout::SvgDraw::Image(image) => {
                    found.push((image.href.as_str(), image.stored_arrangement));
                }
                ae_layout::SvgDraw::Group(group) => {
                    pending.push(&group.draws);
                    pending.extend(group.masks.iter().map(AsRef::as_ref));
                    let primitives = group.filter.iter().flat_map(|graph| &graph.primitives);
                    pending.extend(primitives.filter_map(|primitive| match &primitive.kind {
                        ae_layout::SvgFilterKind::Image { content } => Some(&content.0[..]),
                        _ => None,
                    }));
                }
                ae_layout::SvgDraw::Path(_) | ae_layout::SvgDraw::Text(_) => {}
            }
        }
    }
    found
}

/// Rasterizes one standalone `.svg` asset, resolving nested `data:` `<image>`
/// references up to a small depth (SVG-as-image loads no external resources).
fn decode_svg_asset(
    bytes: &[u8],
    fragment: Option<&str>,
    target_size: Option<(u32, u32)>,
    depth: usize,
    budget: &mut SvgBudget,
) -> Option<DecodedAsset> {
    let render = ae_runtime::dom::svg::rasterizable_svg_image(
        bytes,
        fragment,
        target_size,
        &mut budget.draws,
        &nested_image_size,
    )?;
    let (full_w, full_h) = render.full_size;
    let mut nested: HashMap<String, Arc<ae_raster::scene::Image>> = HashMap::new();
    let mut stored: HashMap<String, Arc<ae_raster::scene::Image>> = HashMap::new();
    if depth < 3 {
        let references = image_references(&render.draws);
        for &(href, _) in &references {
            if nested.contains_key(href) {
                continue;
            }
            let Some((data_bytes, data_fragment)) = data_resource(href) else {
                continue;
            };
            let decoded = if let Ok(image) = ae_codec::decode_image(&data_bytes) {
                ae_raster::scene::Image::new(image.width(), image.height(), image.rgba().to_vec())
                    .ok()
                    .map(|img| DecodedAsset {
                        natural_size: (img.width, img.height),
                        image: Arc::new(img),
                    })
            } else {
                decode_svg_asset(&data_bytes, data_fragment, None, depth + 1, budget)
            };
            if let Some(asset) = decoded {
                if references.contains(&(href, true))
                    && let Some(pixels) = stored_pixels(&data_bytes, &asset.image)
                {
                    stored.insert(href.to_owned(), pixels);
                }
                nested.insert(href.to_owned(), asset.image);
            }
        }
    }
    let image =
        ae_paint::rasterize_svg_draws_with_images(full_w, full_h, &render.draws, &|draw| {
            let unrotated = draw
                .stored_arrangement
                .then(|| stored.get(&draw.href))
                .flatten();
            unrotated.or_else(|| nested.get(&draw.href)).cloned()
        })?;
    let image = match render.crop {
        Some(crop) => crop_image(&image, crop)?,
        None => image,
    };
    let natural_size = render.natural;
    Some(DecodedAsset {
        natural_size,
        image: Arc::new(image),
    })
}

/// The bytes and fragment of a `data:` URL.
fn data_resource(href: &str) -> Option<(Vec<u8>, Option<&str>)> {
    if !href
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
    {
        return None;
    }
    let (url, fragment) = match href.split_once('#') {
        Some((url, fragment)) => (url, Some(fragment)),
        None => (href, None),
    };
    let (_, bytes) = ae_runtime::dom::replaced::parse_data_url_bytes(url).ok()?;
    Some((bytes, fragment))
}

/// The natural sizes, shown and stored, of an image nested in an SVG image, for
/// its `auto` sizes.
fn nested_image_size(href: &str) -> Option<[(u32, u32); 2]> {
    let (bytes, fragment) = data_resource(href)?;
    let Ok(image) = ae_codec::decode_image(&bytes) else {
        let size = svg_natural_intrinsic_px_for_fragment(&bytes, fragment)?;
        return Some([size, size]);
    };
    let (width, height) = (image.width(), image.height());
    // Orientations 5 to 8 are the quarter turns, which swap the axes.
    let stored = if ae_codec::applied_orientation(&bytes) >= 5 {
        (height, width)
    } else {
        (width, height)
    };
    Some([(width, height), stored])
}

/// Copies the `[x, y, width, height]` region out of `image`.
///
/// Spec: Media Fragments URI 1.0 §4.2.1 — the fragment's region is the
/// rendered resource.
fn crop_image(image: &ae_raster::scene::Image, crop: [u32; 4]) -> Option<ae_raster::scene::Image> {
    let [x, y, w, h] = crop;
    if x == 0 && y == 0 && (w, h) == (image.width, image.height) {
        return ae_raster::scene::Image::new(w, h, image.pixels.clone()).ok();
    }
    let x1 = x.checked_add(w)?.min(image.width);
    let y1 = y.checked_add(h)?.min(image.height);
    if x >= x1 || y >= y1 {
        return None;
    }
    let (out_w, out_h) = (x1 - x, y1 - y);
    let mut pixels = Vec::with_capacity((out_w as usize) * (out_h as usize) * 4);
    for row in y..y1 {
        let start = ((row * image.width + x) * 4) as usize;
        let end = start + (out_w as usize) * 4;
        pixels.extend_from_slice(&image.pixels[start..end]);
    }
    ae_raster::scene::Image::new(out_w, out_h, pixels).ok()
}

/// Decodes one raster image or standalone `.svg` asset on the dedicated
/// background decode pool (never on the calling/main thread).
pub(crate) fn decode_image_bytes(site: &str, bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut results =
        ImageDecodeScheduler::global().decode_batch(site, vec![(bytes.to_vec(), None, None)]);
    let asset = results.pop().flatten()?;
    Some((
        asset.image.width,
        asset.image.height,
        asset.image.pixels.clone(),
    ))
}

/// Decoded raster images referenced by one page: intrinsic sizes for layout
/// plus shared pixels and URL resolution for paint.
pub(crate) struct PageImages {
    /// Intrinsic sizes for layout, keyed by `img` DOM slot.
    pub(crate) intrinsic: HashMap<NodeSlot, (u32, u32)>,
    /// Decoded alpha masks for `shape-outside` images, keyed by float slot.
    pub(crate) shape_images: ae_layout::ShapeImageMap,
    /// Paint store: shared pixels plus slot/URL resolution.
    pub(crate) paint: ae_paint::ImagePaintStore,
    /// Whether each `<img>` slot's selected source loaded, with its URL key.
    pub(crate) img_loads: Vec<(NodeSlot, String, bool)>,
}

/// Whether the decoder supports an image MIME type on `<picture><source type>`.
///
/// Spec: WHATWG HTML §4.8.4.3.5 (skipping `<source>` elements whose `type` is an
/// unsupported MIME type). Backed directly by [`ae_codec::is_supported_image_mime`]
/// plus `image/svg+xml`.
pub(crate) fn is_supported_image_mime(raw: &str) -> bool {
    let essence = raw.split(';').next().unwrap_or("").trim();
    essence.is_empty()
        || ae_codec::is_supported_image_mime(essence)
        || essence.eq_ignore_ascii_case("image/svg+xml")
}

/// Image cache key for one reference: the loader's resource key plus the
/// URL fragment, because a fragment (`#svgView(...)`, `#xywh=...`, a `view`
/// id) changes what the same resource decodes to.
fn image_variant_key(resolved: String, raw: &str) -> String {
    if resolved.contains('#') {
        return resolved;
    }
    match raw.split_once('#') {
        Some((_, fragment)) if !fragment.is_empty() => format!("{resolved}#{fragment}"),
        _ => resolved,
    }
}

/// Extracts an explicit pixel display size hint for an `<img>` element when
/// both `width` and `height` HTML attributes are positive integers, scaled by
/// `dppx`. Returns `None` when either axis is absent/auto.
fn target_display_size(
    document: &Document,
    slot: NodeSlot,
    media: &MediaEnvironment,
) -> Option<(u32, u32)> {
    let w_attr = document.attribute(slot, "width").ok()??.trim();
    let h_attr = document.attribute(slot, "height").ok()??.trim();
    let w: f64 = w_attr.parse().ok()?;
    let h: f64 = h_attr.parse().ok()?;
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let dppx = media.resolution_dppx.max(1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let out_w = (w * dppx).round().clamp(1.0, 16_384.0) as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let out_h = (h * dppx).round().clamp(1.0, 16_384.0) as u32;
    Some((out_w, out_h))
}

/// Name under which a document's images are decoded: its site, or the whole
/// URL where there is no site to share with anything.
fn decoder_site(document: &Document, document_url: Option<&str>) -> String {
    let parsed = document_url.and_then(|url| ae_url::Url::parse(url).ok());
    let Some(url) = parsed.as_ref().or_else(|| document.document_url()) else {
        return String::new();
    };
    url.as_site_key()
        .map_or_else(|| url.serialize(true), |site| site.to_string())
}

/// Decodes every raster image the page references using the background decode
/// worker pool and byte-budget [`ImageLruCache`].
#[allow(clippy::too_many_lines)]
pub(crate) fn load_page_images(
    document: &Document,
    styles: &ae_render_tree::StyleMap,
    media: &MediaEnvironment,
    loader: Option<&dyn PageLoader>,
    mut cache: Option<&mut ImageLruCache>,
    document_url: Option<&str>,
) -> Result<PageImages, DomError> {
    let mut pixels: HashMap<String, Arc<ae_raster::scene::Image>> = HashMap::new();
    let mut natural_dims: HashMap<String, (u32, u32)> = HashMap::new();
    let mut by_slot: HashMap<NodeSlot, String> = HashMap::new();
    let mut intrinsic: HashMap<NodeSlot, (u32, u32)> = HashMap::new();
    let mut svg_intrinsic: HashMap<String, (u32, u32)> = HashMap::new();
    #[allow(clippy::type_complexity)]
    let mut image_natural: HashMap<String, (Option<f64>, Option<f64>, Option<f64>)> =
        HashMap::new();

    if let Some(loader) = loader {
        let mut hrefs = super::img_references(document, media)?;
        hrefs.extend(style_image_references(styles));
        hrefs.retain(|href| loader.permits(ResourceUse::Image, href));
        if let Some(cached) = cache.as_deref_mut() {
            hrefs.retain(|raw| {
                loader
                    .resolve_key(raw)
                    .is_none_or(|key| !cached.contains_full(&key))
            });
        }
        if !hrefs.is_empty() {
            for href in &hrefs {
                loader.expect(ResourceUse::Image, href);
            }
            loader.prefetch(&hrefs);
        }
    }

    let mut raw_by_key: HashMap<String, String> = HashMap::new();
    let mut record_url = |raw: &str| -> Option<String> {
        let loader = loader?;
        let key = image_variant_key(loader.resolve_key(raw)?, raw);
        raw_by_key
            .entry(key.clone())
            .or_insert_with(|| raw.to_owned());
        Some(key)
    };

    collect_img_urls(document, Some(styles), media, &mut record_url, &mut by_slot)?;
    let mut target_hints: HashMap<String, Option<(u32, u32)>> = HashMap::new();
    for (&slot, key) in &by_slot {
        let hint = target_display_size(document, slot, media);
        target_hints
            .entry(key.clone())
            .and_modify(|existing| {
                *existing = match (*existing, hint) {
                    (Some((a, b)), Some((c, d))) => Some((a.max(c), b.max(d))),
                    _ => None,
                };
            })
            .or_insert(hint);
    }
    let style_urls = style_image_references(styles);
    for url in &style_urls {
        if let Some(key) = record_url(url) {
            // CSS background/mask/shape-outside images keep natural resolution.
            target_hints.insert(key, None);
        }
    }
    let mut stored_keys = stored_arrangement_keys(styles, &by_slot, &mut record_url);
    // SVG `<image>` references paint through the vector pipeline's URL store
    // at their natural resolution (SVG 2 §12.3).
    document.visit_shadow_including_elements(|node, _| {
        if document.element_namespace_uri(node)? != Some("http://www.w3.org/2000/svg")
            || !matches!(document.element_local_name(node)?, "image" | "feImage")
        {
            return Ok(());
        }
        let href = match document.attribute(node, "href")? {
            Some(value) => Some(value),
            None => match document.get_attribute_ns(
                node,
                Some("http://www.w3.org/1999/xlink"),
                "href",
            )? {
                Some(value) => Some(value),
                None => document.attribute(node, "xlink:href")?,
            },
        };
        if let Some(href) = href.map(str::trim).filter(|href| !href.is_empty())
            && let Some(key) = record_url(href)
        {
            if styles
                .style(node)
                .is_some_and(|style| ae_paint::ignores_image_orientation(style))
            {
                stored_keys.insert(key.clone());
            }
            target_hints.entry(key).or_insert(None);
        }
        Ok(())
    })?;
    // A display-size hint names the oriented axes, so these decode in full.
    for key in &stored_keys {
        target_hints.insert(key.clone(), None);
    }

    let mut pending_jobs: Vec<PendingImageJob> = Vec::new();
    let mut record_natural = |loader: &dyn PageLoader, raw: &str, key: &str| {
        let Some(bytes) = loader.read_bytes(raw) else {
            return;
        };
        let fragment = raw.split_once('#').map(|(_, f)| f);
        if let Some(size) = ae_runtime::dom::svg::svg_intrinsic_size_for_fragment(&bytes, fragment)
        {
            image_natural.insert(key.to_owned(), (size.width, size.height, size.aspect_ratio));
        }
        if let Some(dims) = svg_natural_intrinsic_px_for_fragment(&bytes, fragment) {
            svg_intrinsic.insert(key.to_owned(), dims);
        }
    };

    if let Some(loader) = loader {
        let mut keys: Vec<String> = raw_by_key.keys().cloned().collect();
        keys.sort();
        for key in keys {
            let Some(raw) = raw_by_key.get(&key) else {
                continue;
            };
            let hint = target_hints.get(&key).copied().flatten();
            if let Some((image, natural_size)) =
                cache.as_deref_mut().and_then(|c| c.get_variant(&key, hint))
            {
                natural_dims.insert(key.clone(), natural_size);
                pixels.insert(key.clone(), image);
                record_natural(loader, raw, &key);
            } else if hint.is_none()
                && let Some(image) = loader.read_decoded_image(&key)
            {
                let natural_size = (image.width, image.height);
                if let Some(cached) = cache.as_deref_mut() {
                    cached.insert_variant(key.clone(), None, Arc::clone(&image), natural_size);
                }
                natural_dims.insert(key.clone(), natural_size);
                pixels.insert(key.clone(), image);
                record_natural(loader, raw, &key);
            } else if let Some(bytes) = loader.read_bytes(raw) {
                record_natural(loader, raw, &key);
                let fragment = raw.split_once('#').map(|(_, f)| f.to_owned());
                pending_jobs.push(PendingImageJob {
                    key,
                    bytes,
                    fragment,
                });
            }
        }
    }

    if !pending_jobs.is_empty() {
        let mut keys = Vec::with_capacity(pending_jobs.len());
        let mut hints = Vec::with_capacity(pending_jobs.len());
        let mut batch = Vec::with_capacity(pending_jobs.len());
        for job in pending_jobs {
            let hint = target_hints.get(&job.key).copied().flatten();
            keys.push(job.key);
            hints.push(hint);
            batch.push((job.bytes, hint, job.fragment));
        }
        let site = decoder_site(document, document_url);
        let decoded = ImageDecodeScheduler::global().decode_batch(&site, batch);
        for ((key, hint), asset) in keys.into_iter().zip(hints).zip(decoded) {
            let Some(asset) = asset else {
                continue;
            };
            natural_dims.insert(key.clone(), asset.natural_size);
            if let Some(cached) = cache.as_deref_mut() {
                cached.insert_variant(
                    key.clone(),
                    hint,
                    Arc::clone(&asset.image),
                    asset.natural_size,
                );
            }
            pixels.insert(key, asset.image);
        }
    }

    let stored: HashMap<String, Arc<ae_raster::scene::Image>> = stored_keys
        .into_iter()
        .filter_map(|key| {
            let bytes = loader?.read_bytes(raw_by_key.get(&key)?)?;
            let image = stored_pixels(&bytes, pixels.get(&key)?)?;
            Some((key, image))
        })
        .collect();

    for (slot, key) in &by_slot {
        let unrotated = stored.get(key).filter(|_| {
            styles
                .style(*slot)
                .is_some_and(|style| ae_paint::ignores_image_orientation(style))
        });
        if let Some(image) = unrotated {
            intrinsic.insert(*slot, (image.width, image.height));
        } else if let Some(&dims) = svg_intrinsic.get(key) {
            intrinsic.insert(*slot, dims);
        } else if let Some(&dims) = natural_dims.get(key) {
            intrinsic.insert(*slot, dims);
        } else if let Some(image) = pixels.get(key) {
            intrinsic.insert(*slot, (image.width, image.height));
        }
    }

    let mut shape_images = ae_layout::ShapeImageMap::new();
    for (&slot, element_style) in styles.map() {
        let Some(ae_style::computed::PropertyValue::Tokens(tokens)) =
            element_style.get("shape-outside")
        else {
            continue;
        };
        let mut hrefs = Vec::new();
        collect_page_urls(tokens, &mut hrefs);
        let Some(raw) = hrefs.first() else {
            continue;
        };
        let Some(key) = loader.and_then(|loader| loader.resolve_key(raw)) else {
            continue;
        };
        let Some(image) = pixels.get(&key) else {
            continue;
        };
        if let Some(mask) =
            ae_layout::ShapeImage::from_rgba(image.width, image.height, &image.pixels)
        {
            shape_images.insert(slot, mask);
        }
    }
    let mut img_loads: Vec<(NodeSlot, String, bool)> = by_slot
        .iter()
        .map(|(&slot, key)| (slot, key.clone(), intrinsic.contains_key(&slot)))
        .collect();
    img_loads.sort_by_key(|(slot, _, _)| (slot.raw_index(), slot.generation()));
    let mut canvas = collect_canvas_bitmaps(document);
    canvas.retain(|slot, _| !by_slot.contains_key(slot));
    Ok(PageImages {
        intrinsic,
        shape_images,
        img_loads,
        paint: ae_paint::ImagePaintStore {
            by_url: pixels,
            stored,
            by_slot,
            natural: image_natural,
            resolve_url: loader.map(|l| {
                let resolve = l.url_resolver();
                let wrapped: ae_paint::UrlResolver =
                    Arc::new(move |raw: &str| Some(image_variant_key(resolve(raw)?, raw)));
                wrapped
            }),
            canvas,
            frames: HashMap::new(),
            svg: HashMap::new(),
            svg_root_transforms: HashMap::new(),
        },
    })
}

/// Image URLs named by computed background, mask, list-marker, and generated
/// content image properties across elements and `::before`/`::after`
/// pseudo-elements, in style-map order.
pub(crate) fn style_image_references(styles: &ae_render_tree::StyleMap) -> Vec<String> {
    let mut hrefs = Vec::new();
    for (&slot, element_style) in styles.map() {
        element_image_references(styles, slot, element_style, &mut hrefs);
    }
    hrefs
}

/// The image URLs one element's style and pseudo-element styles name.
fn element_image_references(
    styles: &ae_render_tree::StyleMap,
    slot: NodeSlot,
    element_style: &Arc<ae_style::ComputedStyle>,
    hrefs: &mut Vec<String>,
) {
    for style in [Some(element_style), styles.before(slot), styles.after(slot)]
        .into_iter()
        .flatten()
    {
        for property in [
            "background-image",
            "background",
            "mask-image",
            "-webkit-mask-image",
            "mask",
            "-webkit-mask",
            "list-style-image",
            "content",
            "shape-outside",
        ] {
            let Some(ae_style::computed::PropertyValue::Tokens(tokens)) = style.get(property)
            else {
                continue;
            };
            collect_page_urls(tokens, hrefs);
        }
    }
}

/// The image keys `image-orientation: none` elements use, which also need their
/// pixels as the files store them.
///
/// Spec: CSS Images 3 §5.3.
fn stored_arrangement_keys(
    styles: &ae_render_tree::StyleMap,
    by_slot: &HashMap<NodeSlot, String>,
    record_url: &mut dyn FnMut(&str) -> Option<String>,
) -> HashSet<String> {
    let mut keys = HashSet::new();
    let mut hrefs = Vec::new();
    for (&slot, element_style) in styles.map() {
        if ae_paint::ignores_image_orientation(element_style) {
            keys.extend(by_slot.get(&slot).cloned());
            element_image_references(styles, slot, element_style, &mut hrefs);
        }
    }
    keys.extend(hrefs.iter().filter_map(|raw| record_url(raw)));
    keys
}

/// The pixels of `image`, decoded from `bytes`, in the arrangement the file
/// stores them; `None` when decoding did not rearrange them.
fn stored_pixels(
    bytes: &[u8],
    image: &ae_raster::scene::Image,
) -> Option<Arc<ae_raster::scene::Image>> {
    let orientation = ae_codec::applied_orientation(bytes);
    if orientation <= 1 {
        return None;
    }
    let stored =
        ae_codec::stored_arrangement(image.width, image.height, image.pixels.clone(), orientation)
            .ok()?;
    ae_raster::scene::Image::new(stored.width(), stored.height(), stored.rgba().to_vec())
        .ok()
        .map(Arc::new)
}

fn collect_canvas_bitmaps(document: &Document) -> HashMap<NodeSlot, Arc<ae_raster::Image>> {
    let mut canvas = HashMap::new();
    for (slot, bitmap) in document.canvas_bitmaps() {
        if bitmap.width == 0 || bitmap.height == 0 {
            continue;
        }
        let rgba = if bitmap.color_space == ae_dom::CanvasColorSpace::DisplayP3 {
            let mut converted = bitmap.rgba.clone();
            for px in converted.as_chunks_mut::<4>().0 {
                let mapped = ae_css::color::convert_pixel_color_space(
                    [px[0], px[1], px[2], px[3]],
                    ae_css::color::PredefinedColorSpace::DisplayP3,
                    ae_css::color::PredefinedColorSpace::Srgb,
                );
                px.copy_from_slice(&mapped);
            }
            converted
        } else {
            bitmap.rgba.clone()
        };
        let Ok(image) = ae_raster::Image::new(bitmap.width, bitmap.height, rgba) else {
            continue;
        };
        canvas.insert(*slot, Arc::new(image));
    }
    canvas
}

/// Computes the CSS Images 3 §4.3.1 / SVG 2 §8.12 natural intrinsic size (in
/// CSS px) for a standalone `.svg` image asset.
#[cfg(test)]
pub(crate) fn svg_natural_intrinsic_px(bytes: &[u8]) -> Option<(u32, u32)> {
    svg_natural_intrinsic_px_for_fragment(bytes, None)
}

fn svg_natural_intrinsic_px_for_fragment(
    bytes: &[u8],
    fragment: Option<&str>,
) -> Option<(u32, u32)> {
    let size = ae_runtime::dom::svg::svg_intrinsic_size_for_fragment(bytes, fragment)?;
    let ratio = size.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0);
    let (w, h) = match (size.width, size.height, ratio) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(r)) => (w, w / r),
        (None, Some(h), Some(r)) => (h * r, h),
        (Some(w), None, None) => (w, 150.0),
        (None, Some(h), None) => (300.0, h),
        (None, None, Some(r)) => {
            if r >= 2.0 {
                (300.0, 300.0 / r)
            } else {
                (150.0 * r, 150.0)
            }
        }
        (None, None, None) => (300.0, 150.0),
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let w_px = w.round().clamp(1.0, 16_384.0) as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let h_px = h.round().clamp(1.0, 16_384.0) as u32;
    Some((w_px, h_px))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_differing_only_in_fragment_are_separate_images() {
        let key = "https://example.test/a.svg";
        let first = image_variant_key(key.to_owned(), "a.svg#svgView(viewBox(0,0,1,1))");
        let second = image_variant_key(key.to_owned(), "a.svg#svgView(viewBox(0,0,2,2))");
        assert_ne!(first, second);
        assert_eq!(image_variant_key(key.to_owned(), "a.svg#"), key);
        assert_eq!(image_variant_key(first.clone(), "a.svg#other"), first);
    }

    #[test]
    fn image_lru_cache_enforces_byte_budget_and_lru_order() -> Result<(), ae_raster::RasterError> {
        let mk = |fill: u8| -> Result<Arc<ae_raster::scene::Image>, ae_raster::RasterError> {
            Ok(Arc::new(ae_raster::scene::Image::new(
                2,
                2,
                vec![fill; 16],
            )?))
        };
        // Budget fits at most 2 images of 16 bytes each.
        let mut cache = ImageLruCache::with_max_bytes(32);
        assert!(cache.insert("a".to_owned(), mk(1)?));
        assert!(cache.insert("b".to_owned(), mk(2)?));
        assert_eq!(cache.byte_len(), 32);
        // Touch "a" so "b" becomes least-recently-used.
        assert!(cache.get("a").is_some());
        assert!(cache.insert("c".to_owned(), mk(3)?));
        assert_eq!(cache.byte_len(), 32);
        assert!(cache.get("a").is_some());
        assert!(cache.get("c").is_some());
        assert!(cache.get("b").is_none());
        // Single image bigger than budget is rejected without clearing existing entries.
        let huge = Arc::new(ae_raster::scene::Image::new(4, 4, vec![9; 64])?);
        assert!(!cache.insert("huge".to_owned(), huge));
        assert_eq!(cache.byte_len(), 32);
        Ok(())
    }

    #[test]
    fn background_pool_decodes_off_calling_thread() -> Result<(), ae_codec::CodecError> {
        let before = image_decode_stats();
        let png = include_bytes!("../../../ae-codec/tests/fixtures/tiny.png");
        let decoded = decode_image_bytes("https://a.test", png)
            .ok_or(ae_codec::CodecError::Malformed("tiny.png"))?;
        assert!(decoded.0 > 0 && decoded.1 > 0);
        let after = image_decode_stats();
        assert!(after.off_thread_decodes > before.off_thread_decodes);
        assert_eq!(after.main_thread_decodes, 0);
        Ok(())
    }

    fn make_solid_bmp(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let pixel_bytes = width * height * 4;
        let file_size = 54 + pixel_bytes;
        let mut out = Vec::with_capacity(file_size as usize);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&file_size.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&54_u32.to_le_bytes());
        out.extend_from_slice(&40_u32.to_le_bytes());
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&32_u16.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&pixel_bytes.to_le_bytes());
        out.extend_from_slice(&[0_u8; 16]);
        for _ in 0..(width * height) {
            out.extend_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
        }
        out
    }

    #[test]
    fn downscaled_cache_entry_preserves_natural_size_and_does_not_poison_full_render()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("ae-page-img-lru-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let img_path = dir.join("hero.bmp");
        std::fs::write(&img_path, make_solid_bmp(16, 16, [20, 120, 220, 255]))?;
        let loader = super::super::page_loader::FilePageLoader::new(Some(dir.clone()), None);
        let key = loader.resolve_key("hero.bmp").ok_or("resolve hero.bmp")?;
        let media = MediaEnvironment::default();
        let styles = ae_render_tree::StyleMap::default();
        let mut shared_cache = ImageLruCache::default();

        // Render 1: explicit width/height=4x4 stores a thumbnail keyed by (url, Some((4, 4)))
        // while keeping natural_size = (16, 16).
        let mut doc_thumb = ae_dom::Document::new()?;
        doc_thumb.set_document_html(
            r#"<!doctype html><body><img src="hero.bmp" width="4" height="4"></body>"#,
        )?;
        let render1 = load_page_images(
            &doc_thumb,
            &styles,
            &media,
            Some(&loader),
            Some(&mut shared_cache),
            None,
        )?;
        let slot_thumb = *render1
            .paint
            .by_slot
            .keys()
            .next()
            .ok_or("missing thumb slot")?;
        let thumb_img = render1
            .paint
            .by_url
            .get(&key)
            .ok_or("missing thumb pixels")?;
        assert_eq!((thumb_img.width, thumb_img.height), (4, 4));
        assert_eq!(render1.intrinsic.get(&slot_thumb).copied(), Some((16, 16)));

        // Render 2: unsized <img> reusing the same cache must receive full 16x16 pixels.
        let mut doc_full = ae_dom::Document::new()?;
        doc_full.set_document_html(r#"<!doctype html><body><img src="hero.bmp"></body>"#)?;
        let render2 = load_page_images(
            &doc_full,
            &styles,
            &media,
            Some(&loader),
            Some(&mut shared_cache),
            None,
        )?;
        let slot_full = *render2
            .paint
            .by_slot
            .keys()
            .next()
            .ok_or("missing full slot")?;
        let full_img = render2
            .paint
            .by_url
            .get(&key)
            .ok_or("missing full pixels")?;
        assert_eq!((full_img.width, full_img.height), (16, 16));
        assert_eq!(render2.intrinsic.get(&slot_full).copied(), Some((16, 16)));

        // Render 3: repeated 4x4 render hits cache and preserves natural intrinsic size (16, 16).
        let render3 = load_page_images(
            &doc_thumb,
            &styles,
            &media,
            Some(&loader),
            Some(&mut shared_cache),
            None,
        )?;
        assert_eq!(render3.intrinsic.get(&slot_thumb).copied(), Some((16, 16)));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
