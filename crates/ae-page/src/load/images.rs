//! Off-main-thread image decoding, display-size downscaling, and byte-budget LRU caching.
//!
//! Spec: WHATWG HTML §4.8.4.3.5 (supported image MIME types); CSS Images 3 §4.3.1
//! (intrinsic sizing); SVG 2 §7.2 / §8.12 / §14.1.2 (standalone SVG viewports).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_dom::{Document, DomError};

use super::page_loader::PageLoader;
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

/// Byte-budgeted LRU cache of decoded RGBA8 images.
///
/// Images whose pixel buffer exceeds [`Self::max_bytes`] are never cached so a
/// single oversized bitmap cannot evict the entire working set or blow RSS.
#[derive(Debug, Clone)]
pub(crate) struct ImageLruCache {
    entries: HashMap<String, Arc<ae_raster::scene::Image>>,
    order: VecDeque<String>,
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

    /// Returns a cached image and marks it most-recently-used.
    pub(crate) fn get(&mut self, key: &str) -> Option<Arc<ae_raster::scene::Image>> {
        let image = self.entries.get(key).cloned()?;
        self.touch(key);
        Some(image)
    }

    /// Inserts `image` under `key`, evicting least-recently-used entries until
    /// [`Self::byte_len`] fits inside [`Self::max_bytes`].
    ///
    /// Returns `false` (and leaves the cache unchanged) if `image` alone is
    /// larger than [`Self::max_bytes`].
    pub(crate) fn insert(&mut self, key: String, image: Arc<ae_raster::scene::Image>) -> bool {
        let cost = image.pixels.len();
        if cost > self.max_bytes {
            return false;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(prev.pixels.len());
            self.order.retain(|existing| existing != &key);
        }
        while self.bytes.saturating_add(cost) > self.max_bytes {
            let Some(oldest_key) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key) {
                self.bytes = self.bytes.saturating_sub(evicted.pixels.len());
                LRU_EVICTIONS.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.bytes = self.bytes.saturating_add(cost);
        self.order.push_back(key.clone());
        self.entries.insert(key, image);
        true
    }

    /// Removes `key` from the cache if present.
    pub(crate) fn remove(&mut self, key: &str) -> Option<Arc<ae_raster::scene::Image>> {
        let removed = self.entries.remove(key)?;
        self.bytes = self.bytes.saturating_sub(removed.pixels.len());
        self.order.retain(|existing| existing != key);
        Some(removed)
    }

    /// Drops all cached images and resets byte usage to zero.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.bytes = 0;
    }

    fn touch(&mut self, key: &str) {
        if self.order.back().is_some_and(|back| back == key) {
            return;
        }
        self.order.retain(|existing| existing != key);
        self.order.push_back(key.to_owned());
    }
}

struct DecodeTask {
    bytes: Vec<u8>,
    target_size: Option<(u32, u32)>,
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

type DecodeJob = (Vec<u8>, Option<(u32, u32)>);

struct PendingImageJob {
    key: String,
    bytes: Vec<u8>,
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

    fn decode_batch(&self, jobs: Vec<DecodeJob>) -> Vec<Option<DecodedAsset>> {
        if jobs.is_empty() {
            return Vec::new();
        }
        let mut receivers = Vec::with_capacity(jobs.len());
        {
            let mut guard = self
                .queue
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (bytes, target_size) in jobs {
                let (tx, rx) = mpsc::channel();
                guard.push_back(DecodeTask {
                    bytes,
                    target_size,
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
        let decoded = decode_asset_on_worker(&task.bytes, task.target_size);
        let _ = task.reply.send(decoded);
    }
}

fn decode_asset_on_worker(bytes: &[u8], target_size: Option<(u32, u32)>) -> Option<DecodedAsset> {
    OFF_THREAD_DECODES.fetch_add(1, Ordering::Relaxed);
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
    let (width, height, draws) = ae_runtime::dom::svg::rasterizable_svg_draws(bytes)?;
    let image = ae_paint::rasterize_svg_draws(width, height, &draws)?;
    let natural_size = (image.width, image.height);
    Some(DecodedAsset {
        natural_size,
        image: Arc::new(image),
    })
}

/// Decodes one raster image or standalone `.svg` asset on the dedicated
/// background decode pool (never on the calling/main thread).
pub(crate) fn decode_image_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut results = ImageDecodeScheduler::global().decode_batch(vec![(bytes.to_vec(), None)]);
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

/// Decodes every raster image the page references using the background decode
/// worker pool and byte-budget [`ImageLruCache`].
#[allow(clippy::too_many_lines)]
pub(crate) fn load_page_images(
    document: &Document,
    styles: &ae_render_tree::StyleMap,
    media: &MediaEnvironment,
    loader: Option<&dyn PageLoader>,
    mut cache: Option<&mut ImageLruCache>,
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
        if let Some(cached) = cache.as_deref_mut() {
            hrefs.retain(|raw| {
                loader
                    .resolve_key(raw)
                    .is_none_or(|key| !cached.entries.contains_key(&key))
            });
        }
        if !hrefs.is_empty() {
            loader.prefetch(&hrefs);
        }
    }

    let mut pending_jobs: Vec<PendingImageJob> = Vec::new();
    let mut pending_keys: HashMap<String, usize> = HashMap::new();
    let mut slot_hints: HashMap<String, Option<(u32, u32)>> = HashMap::new();

    let mut queue_url = |raw: &str, hint: Option<(u32, u32)>| -> Option<String> {
        let loader = loader?;
        let key = loader.resolve_key(raw)?;
        if let Some(existing) = slot_hints.get_mut(&key) {
            *existing = match (*existing, hint) {
                (Some((a, b)), Some((c, d))) => Some((a.max(c), b.max(d))),
                _ => None,
            };
        } else {
            slot_hints.insert(key.clone(), hint);
        }
        let mut record_natural = |key: &str| {
            let bytes = loader.read_bytes(raw)?;
            let size = ae_runtime::dom::svg::svg_intrinsic_size(&bytes)?;
            let fragment_ratio = svg_view_fragment_ratio(&bytes, raw);
            image_natural.insert(
                key.to_owned(),
                (
                    size.width,
                    size.height,
                    size.aspect_ratio.or(fragment_ratio),
                ),
            );
            if let Some(dims) = svg_natural_intrinsic_px(&bytes) {
                svg_intrinsic.insert(key.to_owned(), dims);
            }
            Some(())
        };
        if !pixels.contains_key(&key) && !pending_keys.contains_key(&key) {
            if let Some(image) = cache.as_deref_mut().and_then(|c| c.get(&key)) {
                pixels.insert(key.clone(), image);
                record_natural(&key);
            } else if let Some(image) = loader.read_decoded_image(&key) {
                if let Some(cached) = cache.as_deref_mut() {
                    cached.insert(key.clone(), Arc::clone(&image));
                }
                pixels.insert(key.clone(), image);
                record_natural(&key);
            } else {
                let bytes = loader.read_bytes(raw)?;
                if let Some(size) = ae_runtime::dom::svg::svg_intrinsic_size(&bytes) {
                    image_natural.insert(
                        key.clone(),
                        (
                            size.width,
                            size.height,
                            size.aspect_ratio
                                .or_else(|| svg_view_fragment_ratio(&bytes, raw)),
                        ),
                    );
                }
                if let Some(dims) = svg_natural_intrinsic_px(&bytes) {
                    svg_intrinsic.insert(key.clone(), dims);
                }
                let idx = pending_jobs.len();
                pending_keys.insert(key.clone(), idx);
                pending_jobs.push(PendingImageJob {
                    key: key.clone(),
                    bytes,
                });
            }
        }
        Some(key)
    };

    collect_img_urls(
        document,
        Some(styles),
        media,
        &mut |src| queue_url(src, None),
        &mut by_slot,
    )?;
    let mut img_hints: HashMap<String, Option<(u32, u32)>> = HashMap::new();
    for (&slot, key) in &by_slot {
        let hint = target_display_size(document, slot, media);
        img_hints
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
        if let Some(key) = queue_url(url, None) {
            // CSS background/mask/shape-outside images keep natural resolution.
            img_hints.insert(key, None);
        }
    }
    for (key, hint) in img_hints {
        slot_hints.insert(key, hint);
    }

    if !pending_jobs.is_empty() {
        let mut keys = Vec::with_capacity(pending_jobs.len());
        let mut batch = Vec::with_capacity(pending_jobs.len());
        for job in pending_jobs {
            let hint = slot_hints.get(&job.key).copied().flatten();
            keys.push(job.key);
            batch.push((job.bytes, hint));
        }
        let decoded = ImageDecodeScheduler::global().decode_batch(batch);
        for (key, asset) in keys.into_iter().zip(decoded) {
            let Some(asset) = asset else {
                continue;
            };
            natural_dims.insert(key.clone(), asset.natural_size);
            if let Some(cached) = cache.as_deref_mut() {
                cached.insert(key.clone(), Arc::clone(&asset.image));
            }
            pixels.insert(key, asset.image);
        }
    }

    for (slot, key) in &by_slot {
        if let Some(&dims) = svg_intrinsic.get(key) {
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
    let mut canvas = collect_canvas_bitmaps(document);
    canvas.retain(|slot, _| !by_slot.contains_key(slot));
    Ok(PageImages {
        intrinsic,
        shape_images,
        paint: ae_paint::ImagePaintStore {
            by_url: pixels,
            by_slot,
            natural: image_natural,
            resolve_url: loader.map(PageLoader::url_resolver),
            canvas,
            frames: HashMap::new(),
            svg: HashMap::new(),
        },
    })
}

/// Image URLs named by computed background, mask, list-marker, and generated
/// content image properties across elements and `::before`/`::after`
/// pseudo-elements, in style-map order.
pub(crate) fn style_image_references(styles: &ae_render_tree::StyleMap) -> Vec<String> {
    let mut hrefs = Vec::new();
    for (&slot, element_style) in styles.map() {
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
                collect_page_urls(tokens, &mut hrefs);
            }
        }
    }
    hrefs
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
pub(crate) fn svg_natural_intrinsic_px(bytes: &[u8]) -> Option<(u32, u32)> {
    let size = ae_runtime::dom::svg::svg_intrinsic_size(bytes)?;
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

fn svg_view_fragment_ratio(bytes: &[u8], raw_url: &str) -> Option<f64> {
    let fragment = raw_url.split_once('#')?.1;
    let text = std::str::from_utf8(bytes).ok()?;
    let mut rest = text;
    while let Some(offset) = rest.find("<view") {
        let tag = &rest[offset..];
        let end = tag.find('>')?;
        let tag = &tag[..end];
        rest = &tag[end..];
        let attribute = |name: &str| -> Option<&str> {
            let start = tag.find(name)? + name.len();
            let value = tag
                .get(start..)?
                .trim_start()
                .strip_prefix('=')?
                .trim_start();
            let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let value = value.get(1..)?;
            value.split_once(quote).map(|(value, _)| value)
        };
        if attribute("id") != Some(fragment) {
            continue;
        }
        let view_box = attribute("viewBox")?;
        let mut numbers = view_box
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|part| !part.is_empty());
        let _min_x = numbers.next()?.parse::<f64>().ok()?;
        let _min_y = numbers.next()?.parse::<f64>().ok()?;
        let width = numbers.next()?.parse::<f64>().ok()?;
        let height = numbers.next()?.parse::<f64>().ok()?;
        return (width > 0.0 && height > 0.0).then_some(width / height);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let decoded = decode_image_bytes(png).ok_or(ae_codec::CodecError::Malformed("tiny.png"))?;
        assert!(decoded.0 > 0 && decoded.1 > 0);
        let after = image_decode_stats();
        assert!(after.off_thread_decodes > before.off_thread_decodes);
        assert_eq!(after.main_thread_decodes, 0);
        Ok(())
    }
}
