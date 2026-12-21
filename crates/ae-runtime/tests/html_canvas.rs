//! Canvas 2D, `TextMetrics`, gradient/pattern, `OffscreenCanvas`, and `ImageBitmap`
//! behavior over the runtime DOM host.
//!
//! Spec: WHATWG HTML §4.12.5 (`canvas`), canvas 2D context interfaces
//! (`CanvasRenderingContext2D`, `OffscreenCanvas`, `TextMetrics`,
//! `CanvasGradient`, `CanvasPattern`, `ImageData`, `ImageBitmap`,
//! `ImageBitmapRenderingContext`).

use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn window() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    Ok(window)
}

fn assert_eval(window: &mut WindowProxy, source: &str, expected: &str) -> TestResult {
    let actual = window.eval(source)?.value;
    assert_eq!(actual, expected, "{source}");
    Ok(())
}

#[test]
fn canvas_interfaces_have_webidl_surface() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var names = ['CanvasRenderingContext2D','OffscreenCanvasRenderingContext2D', \
                      'OffscreenCanvas','TextMetrics','CanvasGradient','CanvasPattern', \
                      'ImageBitmap','ImageBitmapRenderingContext']; \
         names.every(function (name) { return typeof window[name] === 'function'; }) \
         && OffscreenCanvas.prototype instanceof EventTarget \
         && OffscreenCanvas.length === 2 \
         && Object.getPrototypeOf(OffscreenCanvas) === EventTarget \
         && (function () { try { CanvasRenderingContext2D(); return false; } \
              catch (e) { return e instanceof TypeError; } })() \
         && (function () { try { new TextMetrics(); return false; } \
              catch (e) { return e instanceof TypeError; } })() \
         && (function () { try { new OffscreenCanvas(); return false; } \
              catch (e) { return e instanceof TypeError; } })() \
         && CanvasRenderingContext2D.prototype.createLinearGradient.length === 4 \
         && CanvasRenderingContext2D.prototype.createRadialGradient.length === 6 \
         && CanvasRenderingContext2D.prototype.createConicGradient.length === 3 \
         && CanvasRenderingContext2D.prototype.isPointInPath.length === 2 \
         && CanvasRenderingContext2D.prototype.isPointInStroke.length === 2 \
         && CanvasRenderingContext2D.prototype.drawFocusIfNeeded.length === 1 \
         && CanvasGradient.prototype.addColorStop.length === 2 \
         && CanvasPattern.prototype.setTransform.length === 0 \
         && OffscreenCanvasRenderingContext2D.prototype.measureText.length === 1 \
         && ImageBitmap.prototype.close.length === 0 \
         && ImageBitmapRenderingContext.prototype.transferFromImageBitmap.length === 1 \
         && HTMLCanvasElement.prototype.toDataURL.length === 0 \
         && HTMLCanvasElement.prototype.toBlob.length === 1 \
         && HTMLCanvasElement.prototype.transferControlToOffscreen.length === 0 \
         && Object.getOwnPropertyDescriptor(CanvasRenderingContext2D.prototype, 'imageSmoothingEnabled').enumerable === true \
         && Object.getOwnPropertyDescriptor(CanvasRenderingContext2D.prototype, 'textAlign').enumerable === true \
         && Object.getOwnPropertyDescriptor(TextMetrics.prototype, 'actualBoundingBoxAscent').enumerable === true \
         && Object.getOwnPropertyDescriptor(ImageData.prototype, 'pixelFormat').enumerable === true",
        "true",
    )?;
    Ok(())
}

#[test]
fn canvas_2d_state_text_metrics_and_gradients_work() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var canvas = document.createElement('canvas'); \
         canvas.width = 100; canvas.height = 80; \
         var ctx = canvas.getContext('2d'); \
         var same = ctx === canvas.getContext('2d'); \
         var modeLocked = canvas.getContext('bitmaprenderer') === null \
           && canvas.getContext('webgl') === null && canvas.getContext('2d') === ctx; \
         var lost = ctx.isContextLost() === false; \
         var defaults = ctx.imageSmoothingEnabled === true && ctx.imageSmoothingQuality === 'low' \
           && ctx.filter === 'none' && ctx.textAlign === 'start' \
           && ctx.textBaseline === 'alphabetic' && ctx.direction === 'inherit' \
           && ctx.fontKerning === 'auto' && ctx.fontStretch === 'normal' \
           && ctx.fontVariantCaps === 'normal' && ctx.textRendering === 'auto' \
           && ctx.letterSpacing === '0px' && ctx.wordSpacing === '0px'; \
         ctx.imageSmoothingEnabled = false; ctx.imageSmoothingQuality = 'high'; \
         ctx.filter = 'blur(2px)'; ctx.textAlign = 'center'; ctx.textBaseline = 'middle'; \
         ctx.direction = 'rtl'; ctx.fontKerning = 'none'; ctx.fontStretch = 'expanded'; \
         ctx.fontVariantCaps = 'small-caps'; ctx.textRendering = 'optimizeLegibility'; \
         ctx.letterSpacing = '1px'; ctx.wordSpacing = '2px'; \
         var changed = ctx.imageSmoothingEnabled === false && ctx.imageSmoothingQuality === 'high' \
           && ctx.filter === 'blur(2px)' && ctx.textAlign === 'center' \
           && ctx.textBaseline === 'middle' && ctx.direction === 'rtl' \
           && ctx.fontKerning === 'none' && ctx.fontStretch === 'expanded' \
           && ctx.fontVariantCaps === 'small-caps' && ctx.textRendering === 'optimizeLegibility' \
           && ctx.letterSpacing === '1px' && ctx.wordSpacing === '2px'; \
         ctx.textAlign = 'bogus'; ctx.imageSmoothingQuality = 'bogus'; \
         var ignored = ctx.textAlign === 'center' && ctx.imageSmoothingQuality === 'high'; \
         ctx.save(); ctx.textAlign = 'right'; ctx.imageSmoothingEnabled = true; \
         var savedChanged = ctx.textAlign === 'right' && ctx.imageSmoothingEnabled === true; \
         ctx.restore(); \
         var restored = ctx.textAlign === 'center' && ctx.imageSmoothingEnabled === false; \
         ctx.reset(); \
         var reset = ctx.textAlign === 'start' && ctx.imageSmoothingEnabled === true; \
         var gradient = ctx.createLinearGradient(0, 0, 100, 100); \
         gradient.addColorStop(0, 'red'); gradient.addColorStop(1, 'blue'); \
         var gradientOk = gradient instanceof CanvasGradient && ctx.createRadialGradient(0, 0, 0, 10, 10, 5) instanceof CanvasGradient \
           && ctx.createConicGradient(0, 5, 5) instanceof CanvasGradient; \
         var rangeError = 0; var syntaxError = 0; var typeError = 0; \
         try { gradient.addColorStop(2, 'red'); } catch (e) { if (e.name === 'IndexSizeError') rangeError++; } \
         try { gradient.addColorStop(0, 'not-a-color'); } catch (e) { if (e.name === 'SyntaxError') syntaxError++; } \
         try { ctx.createLinearGradient(0, 0, NaN, 1); } catch (e) { if (e instanceof TypeError) typeError++; } \
         ctx.fillStyle = gradient; \
         var styleOk = ctx.fillStyle === gradient; \
         var badStyle = 0; \
         try { ctx.fillStyle = {}; } catch (e) { if (e instanceof TypeError) badStyle++; } \
         ctx.strokeStyle = gradient; \
         var strokeOk = ctx.strokeStyle === gradient; \
         ctx.fillStyle = '#112233'; \
         var stringBack = ctx.fillStyle === '#112233'; \
         var metrics = ctx.measureText('hello'); \
         var metricsOk = metrics instanceof TextMetrics && metrics.width > 0 \
           && metrics.actualBoundingBoxRight === metrics.width \
           && metrics.actualBoundingBoxAscent > 0 \
           && metrics.fontBoundingBoxDescent > 0 && metrics.alphabeticBaseline === 0; \
         same && modeLocked && lost && defaults && changed && ignored && savedChanged \
           && restored && reset && gradientOk && rangeError === 1 && syntaxError === 1 \
           && typeError === 1 && styleOk && badStyle === 1 && strokeOk && stringBack && metricsOk",
        "true",
    )?;
    Ok(())
}

#[test]
fn canvas_point_in_path_stroke_and_pattern_work() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var canvas = document.createElement('canvas'); \
         var ctx = canvas.getContext('2d'); \
         ctx.beginPath(); ctx.rect(10, 10, 40, 30); \
         var inside = ctx.isPointInPath(20, 20) === true; \
         var outside = ctx.isPointInPath(5, 5) === false; \
         ctx.lineWidth = 4; \
         var strokeInside = ctx.isPointInStroke(10, 10) === true; \
         var strokeOutside = ctx.isPointInStroke(30, 25) === false; \
         var path = new Path2D(); path.rect(0, 0, 10, 10); \
         var pathInside = ctx.isPointInPath(path, 5, 5) === true \
           && ctx.isPointInPath(path, 20, 20) === false; \
         ctx.beginPath(); ctx.rect(0, 0, 20, 20); ctx.rect(5, 5, 10, 10); \
         var holeNonZero = ctx.isPointInPath(10, 10, 'nonzero') === true; \
         var holeEvenOdd = ctx.isPointInPath(10, 10, 'evenodd') === false; \
         ctx.setTransform(2, 0, 0, 2, 0, 0); \
         ctx.beginPath(); ctx.rect(0, 0, 10, 10); \
         var transformed = ctx.isPointInPath(15, 15) === true \
           && ctx.isPointInPath(25, 25) === false; \
         var pattern = ctx.createPattern(canvas, 'repeat'); \
         var bogusRepetition = ctx.createPattern(canvas, 'bogus') === null; \
         var invalidSource = 0; \
         try { ctx.createPattern({}, 'repeat'); } catch (e) { if (e instanceof TypeError) invalidSource++; } \
         var patternOk = pattern instanceof CanvasPattern && bogusRepetition && invalidSource === 1; \
         pattern.setTransform({ a: 2, b: 0, c: 0, d: 2, e: 5, f: 5 }); \
         inside && outside && strokeInside && strokeOutside && pathInside \
           && holeNonZero && holeEvenOdd && transformed && patternOk",
        "true",
    )?;
    Ok(())
}

#[test]
fn canvas_to_data_url_offscreen_and_image_bitmap_work() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var canvas = document.createElement('canvas'); canvas.width = 4; canvas.height = 3; \
         var ctx = canvas.getContext('2d'); ctx.fillStyle = '#ff0000'; ctx.fillRect(0, 0, 4, 3); \
         var url = canvas.toDataURL(); \
         var decoded = atob(url.split(',')[1]); \
         var png = decoded.charCodeAt(0) === 0x89 && decoded.charCodeAt(1) === 0x50 \
           && decoded.charCodeAt(2) === 0x4e && decoded.charCodeAt(3) === 0x47; \
         var unsupported = canvas.toDataURL('image/jpeg') === 'data:,'; \
         canvas.width = 0; \
         var empty = canvas.toDataURL() === 'data:,'; \
         var offscreen = new OffscreenCanvas(16, 12); \
         var offCtx = offscreen.getContext('2d'); \
         var offOk = offscreen instanceof OffscreenCanvas && offscreen instanceof EventTarget \
           && offCtx instanceof OffscreenCanvasRenderingContext2D \
           && offCtx.canvas === offscreen && offscreen.width === 16 && offscreen.height === 12 \
           && offscreen.getContext('2d') === offCtx \
           && offscreen.getContext('webgl') === null; \
         offCtx.fillStyle = '#00ff00'; offCtx.fillRect(0, 0, 16, 12); \
         var bitmap = offscreen.transferToImageBitmap(); \
         var bitmapOk = bitmap instanceof ImageBitmap && bitmap.width === 16 && bitmap.height === 12; \
         var renderer = offscreen.getContext('bitmaprenderer'); \
         var rendererOk = renderer === null; \
         var bitmapCanvas = document.createElement('canvas'); \
         var bitmapRenderer = bitmapCanvas.getContext('bitmaprenderer'); \
         var rendererSurface = bitmapRenderer instanceof ImageBitmapRenderingContext \
           && bitmapRenderer.canvas === bitmapCanvas; \
         bitmapRenderer.transferFromImageBitmap(bitmap); \
         var transferred = bitmap.width === 0 && bitmap.height === 0 \
           && bitmapCanvas.width === 16 && bitmapCanvas.height === 12; \
         var offRenderer = new OffscreenCanvas(4, 4).getContext('bitmaprenderer'); \
         var offRendererCanvas = offRenderer !== null && offRenderer.canvas instanceof OffscreenCanvas; \
         var data = new ImageData(2, 2); \
         var imageDataOk = data.width === 2 && data.height === 2 && data.pixelFormat === 'rgba-unorm8' \
           && data.colorSpace === 'srgb' && data.data.length === 16 \
           && ImageData.prototype.hasOwnProperty('width'); \
         png && unsupported && empty && offOk && bitmapOk && rendererOk \
           && rendererSurface && transferred && offRendererCanvas && imageDataOk",
        "true",
    )?;
    Ok(())
}

#[test]
fn canvas_to_blob_transfer_control_and_focus_work() -> Result<(), Box<dyn std::error::Error>> {
    let mut events = ae_runtime::EventLoop::for_document()?;
    let window = events.window();
    window.install_dom()?;
    window.eval(
        "var canvas = document.createElement('canvas'); canvas.width = 4; canvas.height = 4; \
         var ctx = canvas.getContext('2d'); ctx.fillStyle = '#00ff00'; ctx.fillRect(0, 0, 4, 4); \
         var blobResult = 'pending'; \
         canvas.toBlob(function (blob) { \
           blobResult = (blob instanceof Blob) + ':' + blob.type + ':' + (blob.size > 0); \
         }, 'image/png'); \
         var offscreenPromise = null; \
         var offscreen = new OffscreenCanvas(4, 4); \
         var octx = offscreen.getContext('2d'); octx.fillStyle = '#0000ff'; octx.fillRect(0, 0, 4, 4); \
         offscreen.convertToBlob().then(function (blob) { \
           offscreenPromise = (blob instanceof Blob) + ':' + blob.type + ':' + (blob.size > 0); \
         }); \
         var focusCanvas = document.createElement('canvas'); \
         var fctx = focusCanvas.getContext('2d'); \
         var focusedDiv = document.createElement('div'); \
         document.body.appendChild(focusedDiv); \
         fctx.beginPath(); fctx.rect(0, 0, 10, 10); \
         fctx.drawFocusIfNeeded(focusedDiv); \
         focusedDiv.focus(); \
         fctx.drawFocusIfNeeded(focusedDiv); \
         var transferSource = document.createElement('canvas'); transferSource.width = 8; transferSource.height = 6; \
         var offscreenControl = transferSource.transferControlToOffscreen(); \
         var transferOk = offscreenControl instanceof OffscreenCanvas \
           && offscreenControl.width === 8 && offscreenControl.height === 6; \
         var transferredThrow = 0; \
         try { transferSource.getContext('2d'); } catch (e) { if (e.name === 'InvalidStateError') transferredThrow++; } \
         var secondTransfer = 0; \
         try { transferSource.transferControlToOffscreen(); } catch (e) { if (e.name === 'InvalidStateError') secondTransfer++; } \
         var shapeOk = transferOk && transferredThrow === 1 && secondTransfer === 1;",
    )?;
    events.pump(8)?;
    let results = events
        .window()
        .eval("[blobResult, offscreenPromise, shapeOk].join('|')")?
        .value;
    assert_eq!(results, "true:image/png:true|true:image/png:true|true");
    Ok(())
}
