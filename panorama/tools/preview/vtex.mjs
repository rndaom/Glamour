/**
 * Pure Node.js Source 2 VTEX / VSVG extractor for Synclock Panorama visual QA previews.
 * Decodes real Deadlock hero card portraits (BGRA8888 / RGBA8888 / embedded PNG) and
 * Panorama SVG icons directly from game/citadel/pak01_dir.vpk with zero external packages.
 */
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { readResourceBlocks } from '../lib/kv3.mjs';
import { readVpkFile, readVpkIndex } from '../lib/vpk.mjs';

const PNG_MAGIC = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

const GAME_GUESSES = [
  '/mnt/fast/SteamLibrary/steamapps/common/Deadlock',
  path.join(os.homedir(), '.local/share/Steam/steamapps/common/Deadlock'),
  path.join(os.homedir(), '.steam/steam/steamapps/common/Deadlock'),
  'C:/Program Files (x86)/Steam/steamapps/common/Deadlock',
];

export function findDeadlockDir(explicitArg) {
  const candidates = explicitArg ? [explicitArg] : GAME_GUESSES;
  for (const raw of candidates) {
    const resolved = raw.startsWith('~') ? path.join(os.homedir(), raw.slice(1)) : raw;
    if (fs.existsSync(path.join(resolved, 'game', 'citadel', 'pak01_dir.vpk'))) {
      return resolved;
    }
  }
  return null;
}

/** Minimal lossless 8-bit RGBA PNG encoder using Node's built-in zlib. */
export function encodeRgbaPng(width, height, rgba) {
  const chunk = (type, data) => {
    const t = Buffer.from(type, 'ascii');
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length, 0);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(zlib.crc32(Buffer.concat([t, data])) >>> 0, 0);
    return Buffer.concat([len, t, data, crc]);
  };

  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  const stride = width * 4;
  const scanlines = Buffer.allocUnsafe((stride + 1) * height);
  for (let y = 0; y < height; y++) {
    const dst = y * (stride + 1);
    scanlines[dst] = 0; // filter None
    rgba.copy(scanlines, dst + 1, y * stride, (y + 1) * stride);
  }
  const idat = zlib.deflateSync(scanlines, { level: 6 });
  return Buffer.concat([
    PNG_MAGIC,
    chunk('IHDR', ihdr),
    chunk('IDAT', idat),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

/**
 * Decode a Source 2 `.vtex_c` buffer to a PNG Buffer.
 * Supports:
 *   - Embedded PNG payloads (VTexFormat PNG_RGBA8888 / PNG_DXT5, etc.)
 *   - Uncompressed BGRA8888 (fmt === 28, used by all Deadlock hero *_card_psd.vtex_c)
 *   - Uncompressed RGBA8888 (fmt === 4)
 */
export function decodeVtexToPng(vtexBuf) {
  const pngOff = vtexBuf.indexOf(PNG_MAGIC);
  if (pngOff >= 0) {
    // Locate PNG IEND chunk to trim any trailing bytes cleanly.
    const iendMarker = Buffer.from([0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44]);
    const iendOff = vtexBuf.indexOf(iendMarker, pngOff);
    const end = iendOff >= 0 ? Math.min(vtexBuf.length, iendOff + 12) : vtexBuf.length;
    return {
      png: Buffer.from(vtexBuf.subarray(pngOff, end)),
      format: 'embedded_png',
    };
  }

  const { blocks } = readResourceBlocks(vtexBuf);
  const data = blocks.find((b) => b.type === 'DATA')?.data;
  if (!data || data.length < 28) {
    throw new Error('VTEX missing valid DATA header');
  }

  const width = data.readUInt16LE(20);
  const height = data.readUInt16LE(22);
  const fmt = data.readUInt8(26);
  const mip0Bytes = width * height * 4;

  if ((fmt === 28 || fmt === 4) && width > 0 && height > 0 && vtexBuf.length >= mip0Bytes) {
    // Source 2 VTEX stores mipmaps smallest-to-largest; mip 0 sits at the tail of the resource.
    const mip0 = vtexBuf.subarray(vtexBuf.length - mip0Bytes);
    let rgba;
    if (fmt === 28) {
      rgba = Buffer.allocUnsafe(mip0Bytes);
      for (let i = 0; i < mip0Bytes; i += 4) {
        rgba[i] = mip0[i + 2];
        rgba[i + 1] = mip0[i + 1];
        rgba[i + 2] = mip0[i];
        rgba[i + 3] = mip0[i + 3];
      }
    } else {
      rgba = mip0;
    }
    return {
      png: encodeRgbaPng(width, height, rgba),
      width,
      height,
      format: fmt === 28 ? 'BGRA8888' : 'RGBA8888',
    };
  }

  throw new Error(`Unsupported VTEX format ${fmt} (${width}x${height})`);
}

/** Extract raw `<svg>...</svg>` markup from a Source 2 `.vsvg_c` resource buffer. */
export function decodeVsvgToSvg(vsvgBuf) {
  const { blocks } = readResourceBlocks(vsvgBuf);
  const data = blocks.find((b) => b.type === 'DATA')?.data;
  if (!data) throw new Error('VSVG missing DATA block');
  const start = data.indexOf('<svg');
  if (start < 0) throw new Error('VSVG DATA block does not contain <svg>');
  const end = data.indexOf('</svg>', start);
  const slice = end >= 0 ? data.subarray(start, end + 6) : data.subarray(start);
  return slice.toString('utf8').replace(/\0+$/, '');
}

/** Convert a Panorama `s2r://...` resource URI to a VPK compiled asset path. */
export function s2rToVpkPath(s2rUri) {
  let rel = String(s2rUri || '').replace(/^s2r:\/\//i, '').replace(/^\/+/, '');
  if (rel.endsWith('.vtex')) rel += '_c';
  else if (rel.endsWith('.vsvg')) rel += '_c';
  return rel;
}

function fallbackPortraitSvg(label, hueSeed) {
  let hash = 0;
  for (let i = 0; i < hueSeed.length; i++) hash = (hash * 31 + hueSeed.charCodeAt(i)) >>> 0;
  const h = hash % 360;
  const initials = label
    .split(/\s+/)
    .map((w) => w[0] || '')
    .join('')
    .slice(0, 2)
    .toUpperCase();
  return `<svg xmlns="http://www.w3.org/2000/svg" width="280" height="380" viewBox="0 0 280 380">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="hsl(${h}, 34%, 26%)"/>
      <stop offset="100%" stop-color="hsl(${(h + 24) % 360}, 28%, 11%)"/>
    </linearGradient>
  </defs>
  <rect width="280" height="380" fill="url(#bg)"/>
  <circle cx="140" cy="138" r="56" fill="rgba(255,239,215,0.16)" stroke="rgba(212,180,117,0.55)" stroke-width="3"/>
  <path d="M52 340 C60 245 100 220 140 220 C180 220 220 245 228 340 Z" fill="rgba(255,239,215,0.14)"/>
  <text x="140" y="152" text-anchor="middle" font-family="sans-serif" font-weight="700" font-size="44" fill="#FFEFD7">${initials}</text>
</svg>`;
}

/**
 * Extract all requested `s2r://` hero portraits, icons, and optional Deadlock menu backdrop
 * into `cacheDir`, returning a lookup map (`s2rUri -> { filePath, fileUrl, svgText?, source }`).
 */
export function extractPreviewAssets({ gameDir, cacheDir, portraitSpecs, iconUris = [] }) {
  fs.mkdirSync(cacheDir, { recursive: true });
  const assets = new Map();
  const stats = {
    gameDir: gameDir || null,
    vpkExtracted: 0,
    fallbacks: 0,
    backdropPath: null,
    fontsDir: null,
  };

  let vpkIndex = null;
  if (gameDir) {
    const vpkPath = path.join(gameDir, 'game', 'citadel', 'pak01_dir.vpk');
    if (fs.existsSync(vpkPath)) {
      vpkIndex = readVpkIndex(vpkPath);
    }
    const fontsDir = path.join(gameDir, 'game', 'citadel', 'panorama', 'fonts');
    if (fs.existsSync(fontsDir)) {
      stats.fontsDir = fontsDir;
    }
  }

  for (const spec of portraitSpecs) {
    const vpkPath = s2rToVpkPath(spec.s2rUri);
    const safeName = spec.slug.replace(/[^a-z0-9_-]/gi, '_');
    const pngPath = path.join(cacheDir, `hero_${safeName}.png`);

    if (vpkIndex && vpkIndex.entries.has(vpkPath)) {
      try {
        if (!fs.existsSync(pngPath)) {
          const decoded = decodeVtexToPng(readVpkFile(vpkIndex, vpkPath));
          fs.writeFileSync(pngPath, decoded.png);
        }
        assets.set(spec.s2rUri, {
          filePath: pngPath,
          fileUrl: `file://${pngPath}`,
          source: 'vpk',
        });
        stats.vpkExtracted += 1;
        continue;
      } catch (err) {
        console.warn(`[preview] VTEX decode failed for ${vpkPath}: ${err.message}`);
      }
    }

    const svgPath = path.join(cacheDir, `hero_${safeName}_fallback.svg`);
    fs.writeFileSync(svgPath, fallbackPortraitSvg(spec.displayName, spec.slug), 'utf8');
    assets.set(spec.s2rUri, {
      filePath: svgPath,
      fileUrl: `file://${svgPath}`,
      source: 'fallback',
    });
    stats.fallbacks += 1;
  }

  for (const uri of iconUris) {
    const vpkPath = s2rToVpkPath(uri);
    const safeName = path.basename(vpkPath).replace(/[^a-z0-9._-]/gi, '_');
    const svgPath = path.join(cacheDir, `${safeName}.svg`);
    if (vpkIndex && vpkIndex.entries.has(vpkPath)) {
      try {
        const svgText = decodeVsvgToSvg(readVpkFile(vpkIndex, vpkPath));
        fs.writeFileSync(svgPath, svgText, 'utf8');
        assets.set(uri, {
          filePath: svgPath,
          fileUrl: `file://${svgPath}`,
          svgText,
          source: 'vpk',
        });
        continue;
      } catch (err) {
        console.warn(`[preview] VSVG decode failed for ${vpkPath}: ${err.message}`);
      }
    }
    const fallbackSvg =
      '<svg width="48" height="48" viewBox="0 0 48 48" xmlns="http://www.w3.org/2000/svg"><path d="M10 10L38 38M38 10L10 38" stroke="white" stroke-width="6" stroke-linecap="round"/></svg>';
    fs.writeFileSync(svgPath, fallbackSvg, 'utf8');
    assets.set(uri, {
      filePath: svgPath,
      fileUrl: `file://${svgPath}`,
      svgText: fallbackSvg,
      source: 'fallback',
    });
  }

  // Extract a real Deadlock key-art backdrop if available for an authentic Escape-menu background.
  const bgVpk = 'panorama/images/main_menu/city_never_sleeps_png.vtex_c';
  if (vpkIndex && vpkIndex.entries.has(bgVpk)) {
    try {
      const bgPath = path.join(cacheDir, 'deadlock_backdrop.png');
      if (!fs.existsSync(bgPath)) {
        const decoded = decodeVtexToPng(readVpkFile(vpkIndex, bgVpk));
        fs.writeFileSync(bgPath, decoded.png);
      }
      stats.backdropPath = bgPath;
    } catch {
      // ignore optional backdrop error
    }
  }

  return { assets, stats };
}
