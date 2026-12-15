// Pure Node.js PNG decoder/encoder and perceptual image comparison metrics.
// Supports 1/2/4/8-bit grayscale, RGB, indexed (PLTE+tRNS), gray+alpha, and RGBA PNGs.

import { deflateSync, inflateSync } from "node:zlib";

export interface RgbaImage {
  width: number;
  height: number;
  data: Uint8Array;
}

export interface ImageVisualStats {
  width: number;
  height: number;
  dominantRgb: [number, number, number];
  dominantRatio: number;
  nonBgRatio: number;
  nonWhiteRatio: number;
  distinctColorBuckets: number;
  occupiedQuadrants: number;
  totalQuadrants: number;
  quadrantOccupancy: number[];
  meanLuminance: number;
}

export interface PixelComparison {
  actualWidth: number;
  actualHeight: number;
  referenceWidth: number;
  referenceHeight: number;
  geometryMatch: boolean;
  differentPixels: number;
  pixelDiffRatio: number;
  maxDelta: number;
  meanAbsError: number;
  ssim: number;
  edgeSimilarity: number;
  colorHistogramSimilarity: number;
  quadrantCoverageRatio: number;
  actualStats: ImageVisualStats;
  referenceStats: ImageVisualStats;
  heatmapPng: Buffer | null;
}

const PNG_SIG = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(bytes: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) {
    c = CRC_TABLE[(c ^ bytes[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function paethPredictor(a: number, b: number, c: number): number {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}

function channelsForColorType(colorType: number): number {
  if (colorType === 0) return 1;
  if (colorType === 2) return 3;
  if (colorType === 3) return 1;
  if (colorType === 4) return 2;
  if (colorType === 6) return 4;
  throw new Error(`Unsupported PNG color type ${colorType}`);
}

export function decodePng(buffer: Uint8Array): RgbaImage {
  if (buffer.length < 24) throw new Error("PNG buffer too small");
  for (let i = 0; i < 8; i++) {
    if (buffer[i] !== PNG_SIG[i]) throw new Error("Invalid PNG signature");
  }

  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = 0;
  let interlace = 0;
  let palette: Uint8Array | null = null;
  let trns: Uint8Array | null = null;
  const idatChunks: Uint8Array[] = [];

  let offset = 8;
  while (offset + 12 <= buffer.length) {
    const view = new DataView(buffer.buffer, buffer.byteOffset + offset, 8);
    const length = view.getUint32(0);
    const type = String.fromCharCode(
      buffer[offset + 4],
      buffer[offset + 5],
      buffer[offset + 6],
      buffer[offset + 7],
    );
    const dataStart = offset + 8;
    const dataEnd = dataStart + length;
    if (dataEnd + 4 > buffer.length) throw new Error(`Truncated PNG chunk ${type}`);
    const payload = buffer.subarray(dataStart, dataEnd);

    if (type === "IHDR") {
      if (length < 13) throw new Error("Invalid IHDR length");
      const ihdr = new DataView(payload.buffer, payload.byteOffset, 13);
      width = ihdr.getUint32(0);
      height = ihdr.getUint32(4);
      bitDepth = payload[8];
      colorType = payload[9];
      interlace = payload[12];
      if (interlace !== 0) throw new Error("Interlaced PNGs are not supported");
    } else if (type === "PLTE") {
      palette = payload;
    } else if (type === "tRNS") {
      trns = payload;
    } else if (type === "IDAT") {
      idatChunks.push(payload);
    } else if (type === "IEND") {
      break;
    }
    offset = dataEnd + 4;
  }

  if (width <= 0 || height <= 0) throw new Error("Missing or empty PNG IHDR");
  if (bitDepth !== 8 && bitDepth !== 4 && bitDepth !== 2 && bitDepth !== 1) {
    throw new Error(`Unsupported PNG bit depth ${bitDepth}`);
  }

  const rawCompressed = Buffer.concat(idatChunks);
  const inflated = inflateSync(rawCompressed);
  const channels = channelsForColorType(colorType);
  const bitsPerPixel = channels * bitDepth;
  const rowBytes = Math.ceil((width * bitsPerPixel) / 8);
  const filterBpp = Math.max(1, Math.ceil(bitsPerPixel / 8));
  const expectedBytes = height * (1 + rowBytes);
  if (inflated.length < expectedBytes) {
    throw new Error(`PNG IDAT underflow: got ${inflated.length}, expected ${expectedBytes}`);
  }

  const unfiltered = new Uint8Array(height * rowBytes);
  for (let y = 0; y < height; y++) {
    const srcRow = y * (1 + rowBytes);
    const dstRow = y * rowBytes;
    const filterType = inflated[srcRow];
    for (let x = 0; x < rowBytes; x++) {
      const raw = inflated[srcRow + 1 + x];
      const a = x >= filterBpp ? unfiltered[dstRow + x - filterBpp] : 0;
      const b = y > 0 ? unfiltered[(y - 1) * rowBytes + x] : 0;
      const c = y > 0 && x >= filterBpp ? unfiltered[(y - 1) * rowBytes + x - filterBpp] : 0;
      let val = raw;
      if (filterType === 1) val = (raw + a) & 0xff;
      else if (filterType === 2) val = (raw + b) & 0xff;
      else if (filterType === 3) val = (raw + ((a + b) >> 1)) & 0xff;
      else if (filterType === 4) val = (raw + paethPredictor(a, b, c)) & 0xff;
      else if (filterType !== 0) throw new Error(`Unsupported PNG filter ${filterType}`);
      unfiltered[dstRow + x] = val;
    }
  }

  const rgba = new Uint8Array(width * height * 4);
  for (let y = 0; y < height; y++) {
    const rowOff = y * rowBytes;
    for (let x = 0; x < width; x++) {
      const dst = (y * width + x) * 4;
      if (colorType === 6 && bitDepth === 8) {
        const src = rowOff + x * 4;
        rgba[dst] = unfiltered[src];
        rgba[dst + 1] = unfiltered[src + 1];
        rgba[dst + 2] = unfiltered[src + 2];
        rgba[dst + 3] = unfiltered[src + 3];
      } else if (colorType === 2 && bitDepth === 8) {
        const src = rowOff + x * 3;
        rgba[dst] = unfiltered[src];
        rgba[dst + 1] = unfiltered[src + 1];
        rgba[dst + 2] = unfiltered[src + 2];
        rgba[dst + 3] = 255;
      } else if (colorType === 4 && bitDepth === 8) {
        const src = rowOff + x * 2;
        const g = unfiltered[src];
        rgba[dst] = g;
        rgba[dst + 1] = g;
        rgba[dst + 2] = g;
        rgba[dst + 3] = unfiltered[src + 1];
      } else if (colorType === 0) {
        const sample = readPackedSample(unfiltered, rowOff, x, bitDepth);
        const maxVal = (1 << bitDepth) - 1;
        const g = Math.round((sample * 255) / maxVal);
        rgba[dst] = g;
        rgba[dst + 1] = g;
        rgba[dst + 2] = g;
        rgba[dst + 3] = 255;
      } else if (colorType === 3) {
        if (!palette) throw new Error("Indexed PNG missing PLTE");
        const idx = readPackedSample(unfiltered, rowOff, x, bitDepth);
        const pOff = idx * 3;
        rgba[dst] = palette[pOff] ?? 0;
        rgba[dst + 1] = palette[pOff + 1] ?? 0;
        rgba[dst + 2] = palette[pOff + 2] ?? 0;
        rgba[dst + 3] = trns && idx < trns.length ? trns[idx] : 255;
      }
    }
  }
  return { width, height, data: rgba };
}

function readPackedSample(
  buf: Uint8Array,
  rowOff: number,
  x: number,
  bitDepth: number,
): number {
  if (bitDepth === 8) return buf[rowOff + x];
  const samplesPerByte = 8 / bitDepth;
  const byteIndex = rowOff + Math.floor(x / samplesPerByte);
  const shift = 8 - bitDepth * (1 + (x % samplesPerByte));
  const mask = (1 << bitDepth) - 1;
  return (buf[byteIndex] >> shift) & mask;
}

function makeChunk(type: string, data: Uint8Array): Buffer {
  const out = Buffer.alloc(12 + data.length);
  out.writeUInt32BE(data.length, 0);
  out.write(type, 4, 4, "ascii");
  Buffer.from(data.buffer, data.byteOffset, data.byteLength).copy(out, 8);
  const crc = crc32(out.subarray(4, 8 + data.length));
  out.writeUInt32BE(crc, 8 + data.length);
  return out;
}

export function encodePng(img: RgbaImage): Buffer {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(img.width, 0);
  ihdr.writeUInt32BE(img.height, 4);
  ihdr[8] = 8;
  ihdr[9] = 6;
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  const stride = img.width * 4;
  const raw = Buffer.alloc(img.height * (1 + stride));
  for (let y = 0; y < img.height; y++) {
    const dst = y * (1 + stride);
    raw[dst] = 0;
    const srcStart = y * stride;
    Buffer.from(img.data.buffer, img.data.byteOffset + srcStart, stride).copy(raw, dst + 1);
  }
  const compressed = deflateSync(raw, { level: 6 });
  return Buffer.concat([
    Buffer.from(PNG_SIG),
    makeChunk("IHDR", ihdr),
    makeChunk("IDAT", compressed),
    makeChunk("IEND", new Uint8Array(0)),
  ]);
}

function compositeOverWhite(data: Uint8Array, idx: number): [number, number, number] {
  const a = data[idx + 3] / 255;
  if (a >= 0.999) return [data[idx], data[idx + 1], data[idx + 2]];
  const inv = 1 - a;
  return [
    Math.round(data[idx] * a + 255 * inv),
    Math.round(data[idx + 1] * a + 255 * inv),
    Math.round(data[idx + 2] * a + 255 * inv),
  ];
}

export function computeImageVisualStats(img: RgbaImage): ImageVisualStats {
  const totalPixels = img.width * img.height;
  const bucketCounts = new Map<number, number>();
  const sampleStep = totalPixels > 250_000 ? 2 : 1;
  let sampledCount = 0;
  let nonWhiteCount = 0;
  let lumSum = 0;

  for (let y = 0; y < img.height; y += sampleStep) {
    for (let x = 0; x < img.width; x += sampleStep) {
      const idx = (y * img.width + x) * 4;
      const [r, g, b] = compositeOverWhite(img.data, idx);
      if (r < 248 || g < 248 || b < 248) nonWhiteCount++;
      lumSum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
      const qr = r >> 3;
      const qg = g >> 3;
      const qb = b >> 3;
      const key = (qr << 10) | (qg << 5) | qb;
      bucketCounts.set(key, (bucketCounts.get(key) ?? 0) + 1);
      sampledCount++;
    }
  }

  let domKey = 0;
  let domCount = 0;
  for (const [k, count] of bucketCounts.entries()) {
    if (count > domCount) {
      domCount = count;
      domKey = k;
    }
  }
  const domR = ((domKey >> 10) & 31) * 8 + 4;
  const domG = ((domKey >> 5) & 31) * 8 + 4;
  const domB = (domKey & 31) * 8 + 4;

  const gridCols = 4;
  const gridRows = 4;
  const cellNonBg = Array.from<number>({ length: gridCols * gridRows }).fill(0);
  const cellTotal = Array.from<number>({ length: gridCols * gridRows }).fill(0);
  let nonBgCount = 0;

  for (let y = 0; y < img.height; y += sampleStep) {
    const gy = Math.min(gridRows - 1, Math.floor((y * gridRows) / img.height));
    for (let x = 0; x < img.width; x += sampleStep) {
      const gx = Math.min(gridCols - 1, Math.floor((x * gridCols) / img.width));
      const idx = (y * img.width + x) * 4;
      const [r, g, b] = compositeOverWhite(img.data, idx);
      const cellIdx = gy * gridCols + gx;
      cellTotal[cellIdx]++;
      const dist = Math.abs(r - domR) + Math.abs(g - domG) + Math.abs(b - domB);
      if (dist > 30) {
        nonBgCount++;
        cellNonBg[cellIdx]++;
      }
    }
  }

  const quadrantOccupancy: number[] = [];
  let occupiedQuadrants = 0;
  for (let i = 0; i < cellTotal.length; i++) {
    const ratio = cellTotal[i] > 0 ? cellNonBg[i] / cellTotal[i] : 0;
    quadrantOccupancy.push(Number(ratio.toFixed(4)));
    if (ratio >= 0.015) occupiedQuadrants++;
  }

  return {
    width: img.width,
    height: img.height,
    dominantRgb: [domR, domG, domB],
    dominantRatio: sampledCount > 0 ? domCount / sampledCount : 1,
    nonBgRatio: sampledCount > 0 ? nonBgCount / sampledCount : 0,
    nonWhiteRatio: sampledCount > 0 ? nonWhiteCount / sampledCount : 0,
    distinctColorBuckets: bucketCounts.size,
    occupiedQuadrants,
    totalQuadrants: gridCols * gridRows,
    quadrantOccupancy,
    meanLuminance: sampledCount > 0 ? lumSum / sampledCount : 255,
  };
}

function buildLuminanceGrid(img: RgbaImage, width: number, height: number): Float32Array {
  const lum = new Float32Array(width * height);
  for (let y = 0; y < height; y++) {
    const sy = Math.min(img.height - 1, Math.floor((y * img.height) / height));
    for (let x = 0; x < width; x++) {
      const sx = Math.min(img.width - 1, Math.floor((x * img.width) / width));
      const idx = (sy * img.width + sx) * 4;
      const [r, g, b] = compositeOverWhite(img.data, idx);
      lum[y * width + x] = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    }
  }
  return lum;
}

function computeSsimFromLum(
  a: Float32Array,
  b: Float32Array,
  width: number,
  height: number,
): number {
  const block = 8;
  const c1 = (0.01 * 255) ** 2;
  const c2 = (0.03 * 255) ** 2;
  let sumSsim = 0;
  let count = 0;

  for (let by = 0; by + block <= height; by += block) {
    for (let bx = 0; bx + block <= width; bx += block) {
      let meanA = 0;
      let meanB = 0;
      const n = block * block;
      for (let dy = 0; dy < block; dy++) {
        const row = (by + dy) * width + bx;
        for (let dx = 0; dx < block; dx++) {
          meanA += a[row + dx];
          meanB += b[row + dx];
        }
      }
      meanA /= n;
      meanB /= n;

      let varA = 0;
      let varB = 0;
      let cov = 0;
      for (let dy = 0; dy < block; dy++) {
        const row = (by + dy) * width + bx;
        for (let dx = 0; dx < block; dx++) {
          const da = a[row + dx] - meanA;
          const db = b[row + dx] - meanB;
          varA += da * da;
          varB += db * db;
          cov += da * db;
        }
      }
      varA /= n - 1;
      varB /= n - 1;
      cov /= n - 1;

      const num = (2 * meanA * meanB + c1) * (2 * cov + c2);
      const den = (meanA * meanA + meanB * meanB + c1) * (varA + varB + c2);
      sumSsim += den > 0 ? num / den : 1;
      count++;
    }
  }
  return count > 0 ? Math.max(0, Math.min(1, sumSsim / count)) : 0;
}

function computeEdgeSimilarity(
  a: Float32Array,
  b: Float32Array,
  width: number,
  height: number,
): number {
  let dot = 0;
  let normA = 0;
  let normB = 0;
  for (let y = 1; y < height - 1; y++) {
    for (let x = 1; x < width - 1; x++) {
      const idx = y * width + x;
      const gax = Math.abs(a[idx + 1] - a[idx - 1]);
      const gay = Math.abs(a[idx + width] - a[idx - width]);
      const ga = Math.min(255, gax + gay);

      const gbx = Math.abs(b[idx + 1] - b[idx - 1]);
      const gby = Math.abs(b[idx + width] - b[idx - width]);
      const gb = Math.min(255, gbx + gby);

      dot += ga * gb;
      normA += ga * ga;
      normB += gb * gb;
    }
  }
  if (normA === 0 && normB === 0) return 1;
  if (normA === 0 || normB === 0) return 0;
  return Math.max(0, Math.min(1, dot / (Math.sqrt(normA) * Math.sqrt(normB))));
}

function computeColorHistogramSimilarity(a: RgbaImage, b: RgbaImage): number {
  const bins = 64; // 4x4x4 RGB
  const histA = new Float64Array(bins);
  const histB = new Float64Array(bins);

  const fill = (img: RgbaImage, hist: Float64Array): void => {
    const step = img.width * img.height > 200_000 ? 2 : 1;
    for (let y = 0; y < img.height; y += step) {
      for (let x = 0; x < img.width; x += step) {
        const idx = (y * img.width + x) * 4;
        const [r, g, bl] = compositeOverWhite(img.data, idx);
        const bin = ((r >> 6) << 4) | ((g >> 6) << 2) | (bl >> 6);
        hist[bin]++;
      }
    }
  };
  fill(a, histA);
  fill(b, histB);

  let dot = 0;
  let na = 0;
  let nb = 0;
  for (let i = 0; i < bins; i++) {
    dot += histA[i] * histB[i];
    na += histA[i] * histA[i];
    nb += histB[i] * histB[i];
  }
  if (na === 0 || nb === 0) return 0;
  return Math.max(0, Math.min(1, dot / (Math.sqrt(na) * Math.sqrt(nb))));
}

export function compareImages(
  actual: RgbaImage,
  reference: RgbaImage,
  generateHeatmap: boolean,
): PixelComparison {
  const actualStats = computeImageVisualStats(actual);
  const referenceStats = computeImageVisualStats(reference);
  const geometryMatch = actual.width === reference.width && actual.height === reference.height;

  const w = reference.width;
  const h = reference.height;
  const heatmapData = generateHeatmap ? new Uint8Array(w * h * 4) : null;

  let differentPixels = 0;
  let maxDelta = 0;
  let absSum = 0;
  const totalPixels = w * h;

  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const refIdx = (y * w + x) * 4;
      const [rr, rg, rb] = compositeOverWhite(reference.data, refIdx);
      let ar = 255;
      let ag = 255;
      let ab = 255;
      if (x < actual.width && y < actual.height) {
        const actIdx = (y * actual.width + x) * 4;
        [ar, ag, ab] = compositeOverWhite(actual.data, actIdx);
      }
      const dr = Math.abs(ar - rr);
      const dg = Math.abs(ag - rg);
      const db = Math.abs(ab - rb);
      const pxMax = Math.max(dr, dg, db);
      const pxMean = (dr + dg + db) / (3 * 255);
      absSum += pxMean;
      if (pxMax > 12) differentPixels++;
      if (pxMax > maxDelta) maxDelta = pxMax;

      if (heatmapData) {
        if (pxMax <= 12) {
          const gray = Math.round((0.299 * rr + 0.587 * rg + 0.114 * rb) * 0.35);
          heatmapData[refIdx] = gray;
          heatmapData[refIdx + 1] = gray;
          heatmapData[refIdx + 2] = gray;
          heatmapData[refIdx + 3] = 255;
        } else {
          const t = Math.min(1, pxMax / 255);
          heatmapData[refIdx] = 255;
          heatmapData[refIdx + 1] = Math.round(210 * (1 - t));
          heatmapData[refIdx + 2] = Math.round(140 * t);
          heatmapData[refIdx + 3] = 255;
        }
      }
    }
  }

  // Downsample luminance grids to ~320x200 for fast SSIM & edge similarity.
  const simW = Math.min(320, w);
  const simH = Math.max(64, Math.round((simW * h) / w));
  const lumActual = buildLuminanceGrid(actual, simW, simH);
  const lumRef = buildLuminanceGrid(reference, simW, simH);

  const ssim = computeSsimFromLum(lumActual, lumRef, simW, simH);
  const edgeSimilarity = computeEdgeSimilarity(lumActual, lumRef, simW, simH);
  const colorHistogramSimilarity = computeColorHistogramSimilarity(actual, reference);

  const quadrantCoverageRatio =
    referenceStats.occupiedQuadrants > 0
      ? Math.min(1, actualStats.occupiedQuadrants / referenceStats.occupiedQuadrants)
      : actualStats.occupiedQuadrants === 0
        ? 1
        : 0;

  return {
    actualWidth: actual.width,
    actualHeight: actual.height,
    referenceWidth: reference.width,
    referenceHeight: reference.height,
    geometryMatch,
    differentPixels,
    pixelDiffRatio: totalPixels > 0 ? differentPixels / totalPixels : 1,
    maxDelta,
    meanAbsError: totalPixels > 0 ? absSum / totalPixels : 1,
    ssim,
    edgeSimilarity,
    colorHistogramSimilarity,
    quadrantCoverageRatio,
    actualStats,
    referenceStats,
    heatmapPng: heatmapData ? encodePng({ width: w, height: h, data: heatmapData }) : null,
  };
}
