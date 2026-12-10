#!/usr/bin/env node
/**
 * Zero-dependency headless Chromium CDP screenshot runner for Glamour UI QA.
 *
 * Serves `apps/glamour/dist/` on an ephemeral loopback port, drives Chromium
 * via Chrome DevTools Protocol (using Node's built-in WebSocket), waits for
 * bundled `@fontsource` fonts + async mock IPC hydration, asserts zero console
 * or uncaught JS errors, and captures pixel-exact PNGs into `apps/glamour/tmp-qa/`.
 *
 * Usage:
 *   node scripts/capture-ui.mjs
 *   node scripts/capture-ui.mjs --sizes 1240x800,1280x800
 *   node scripts/capture-ui.mjs --url http://localhost:1420
 *   node scripts/capture-ui.mjs --only play-idle,mods
 */

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const APP_ROOT = path.resolve(__dirname, '..');
const DIST_DIR = path.join(APP_ROOT, 'dist');

const DEFAULT_SIZES = [
  { width: 1240, height: 800 },
  { width: 1280, height: 800 },
];

// Each shot loads `?preview=<scenario>`, opens `screen` through its `data-nav` rail button,
// then runs `actions` in order: { click: selector } | { clickText: label } | { key: '[' }
// | { scroll: selector } | { wait: ms }. A missing selector fails the run.
const DEFAULT_SHOTS = [
  { name: 'play-idle', preview: 'ready', screen: 'play' },
  { name: 'play-setup', preview: 'setup-needed', screen: 'play' },
  {
    name: 'play-steam-prompt',
    preview: 'steam-running',
    screen: 'play',
    actions: [{ click: '[data-play-button]' }, { wait: 700 }],
  },
  { name: 'play-update', preview: 'update-available', screen: 'play' },
  { name: 'play-attention', preview: 'health-warn', screen: 'play' },
  {
    name: 'play-launching',
    preview: 'ready',
    screen: 'play',
    actions: [{ click: '[data-play-button]' }, { wait: 820 }],
  },
  {
    name: 'play-preview-live',
    preview: 'ready',
    screen: 'play',
    actions: [{ click: '[data-play-button]' }, { wait: 1900 }],
  },
  {
    name: 'play-preview-ended',
    preview: 'ready',
    screen: 'play',
    actions: [
      { click: '[data-play-button]' },
      { wait: 1900 },
      { click: '[data-end-preview]' },
      { wait: 900 },
    ],
  },
  { name: 'play-live', preview: 'in-match', screen: 'play' },
  {
    name: 'play-live-peers',
    preview: 'in-match',
    screen: 'play',
    actions: [{ click: '[data-peers-toggle]' }, { wait: 450 }],
  },
  { name: 'mods', preview: 'ready', screen: 'mods' },
  { name: 'mods-all', preview: 'ready', screen: 'mods', actions: [{ clickText: 'All' }, { wait: 950 }] },
  { name: 'mods-global', preview: 'ready', screen: 'mods', actions: [{ clickText: 'Global' }, { wait: 400 }] },
  {
    name: 'mods-drawer',
    preview: 'ready',
    screen: 'mods',
    actions: [{ click: '[data-hero="ghost"]' }, { wait: 500 }],
  },
  {
    name: 'mods-drawer-local-only',
    preview: 'ready',
    screen: 'mods',
    actions: [{ click: '[data-hero="chrono"]' }, { wait: 500 }],
  },
  { name: 'health', preview: 'ready', screen: 'health' },
  { name: 'health-warn', preview: 'health-warn', screen: 'health' },
  {
    name: 'health-tech',
    preview: 'ready',
    screen: 'health',
    actions: [{ click: '[data-disclosure="tech"]' }, { wait: 450 }, { scroll: '.screen' }, { wait: 150 }],
  },
  { name: 'settings', preview: 'ready', screen: 'settings' },
  {
    name: 'settings-update',
    preview: 'update-available',
    screen: 'play',
    actions: [{ click: '[data-whisper="update"]' }, { wait: 600 }],
  },
  {
    name: 'settings-advanced',
    preview: 'ready',
    screen: 'settings',
    actions: [{ click: '[data-disclosure="advanced"]' }, { wait: 450 }, { scroll: '.screen' }, { wait: 150 }],
  },
  { name: 'sidebar-open', preview: 'ready', screen: 'play', actions: [{ key: '[' }, { wait: 450 }] },
];

const MIME_TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.webp': 'image/webp',
  '.ico': 'image/x-icon',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
  '.ttf': 'font/ttf',
  '.otf': 'font/otf',
};

const LOCAL_DEADLOCK_FONTS_DIR =
  process.env.DEADLOCK_FONTS_DIR ||
  '/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel/panorama/fonts';

const LOCAL_DEADLOCK_VPK_PATH =
  process.env.DEADLOCK_VPK_PATH ||
  '/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel/pak01_dir.vpk';

const LOCAL_PORTRAIT_SLUGS = [
  'ghost',
  'haze',
  'inferno',
  'lash',
  'wraith',
  'chrono',
  'gigawatt',
  'atlas',
  'hornet',
  'shiv',
  'synth',
  'mirage',
  'tengu',
  'yamato',
  'nano',
  'punkgoat',
  'digger',
  'kelvin',
  'viscous',
  'calico',
  'pocket',
  'bebop',
  'warden',
  'mcginnis',
  'dynamo',
  'grey_talon',
  'ivy',
  'krill',
  'seven',
  'vindicta',
  'abrams',
  'infernus',
  'paradox',
  'lady_geist',
  'orion',
  'forge',
  'viper',
];

const PORTRAIT_STEM_ALIASES = {
  atlas: 'bull',
  abrams: 'bull',
  ghost: 'spectre',
  lady_geist: 'spectre',
  orion: 'archer',
  grey_talon: 'archer',
  krill: 'digger',
  forge: 'engineer',
  mcginnis: 'engineer',
  viper: 'kali',
  dynamo: 'sumo',
  infernus: 'inferno',
  paradox: 'chrono',
  seven: 'gigawatt',
  vindicta: 'hornet',
  pocket: 'synth',
  ivy: 'tengu',
  calico: 'nano',
  billy: 'punkgoat',
};

const LOCAL_DEADLOCK_FONT_SPECS = [
  {
    file: 'valveoracle-medium.ttf',
    family: 'DeadlockOracle',
    weight: '500',
    style: 'normal',
    format: 'truetype',
    mime: 'font/ttf',
  },
  {
    file: 'valveoracle-semibold.ttf',
    family: 'DeadlockOracle',
    weight: '600',
    style: 'normal',
    format: 'truetype',
    mime: 'font/ttf',
  },
  {
    file: 'valvepulp-bold.ttf',
    family: 'DeadlockPulp',
    weight: '700',
    style: 'normal',
    format: 'truetype',
    mime: 'font/ttf',
  },
  {
    file: 'radiance-regular.otf',
    family: 'DeadlockRadiance',
    weight: '400',
    style: 'normal',
    format: 'opentype',
    mime: 'font/otf',
  },
  {
    file: 'radiance-semibold.otf',
    family: 'DeadlockRadiance',
    weight: '600',
    style: 'normal',
    format: 'opentype',
    mime: 'font/otf',
  },
];

function discoverLocalDeadlockFonts(fontsDir) {
  if (!fs.existsSync(fontsDir)) {
    return [];
  }
  const available = [];
  for (const spec of LOCAL_DEADLOCK_FONT_SPECS) {
    const fullPath = path.join(fontsDir, spec.file);
    try {
      if (fs.statSync(fullPath).isFile()) {
        available.push({ ...spec, fullPath });
      }
    } catch {
      // Ignore missing/unreadable individual font files.
    }
  }
  return available;
}

function buildLocalDeadlockFontFaceCss(fonts) {
  return fonts
    .map(
      (f) =>
        `@font-face { font-family: "${f.family}"; src: url("/__local_fonts/${encodeURIComponent(f.file)}") format("${f.format}"); font-weight: ${f.weight}; font-style: ${f.style}; font-display: swap; }`,
    )
    .join('\n');
}

async function loadLocalDeadlockPortraits(vpkPath) {
  const portraits = new Map();
  if (!fs.existsSync(vpkPath)) {
    return portraits;
  }

  try {
    const [{ decodeVtexToPng }, { readVpkIndex, readVpkFile }] = await Promise.all([
      import('../../../panorama/tools/preview/vtex.mjs'),
      import('../../../panorama/tools/lib/vpk.mjs'),
    ]);
    const index = readVpkIndex(vpkPath);
    const decodedByEntry = new Map();

    for (const slug of LOCAL_PORTRAIT_SLUGS) {
      const stem = PORTRAIT_STEM_ALIASES[slug] || slug;
      const candidates = [
        `panorama/images/heroes/${stem}_card_psd.vtex_c`,
        `panorama/images/heroes/${stem}_vertical_psd.vtex_c`,
        `panorama/images/heroes/${stem}_sm_psd.vtex_c`,
      ];
      if (stem !== slug) {
        candidates.push(
          `panorama/images/heroes/${slug}_card_psd.vtex_c`,
          `panorama/images/heroes/${slug}_vertical_psd.vtex_c`,
          `panorama/images/heroes/${slug}_sm_psd.vtex_c`,
        );
      }

      const hit = candidates.find((entryPath) => index.entries.has(entryPath));
      if (!hit) continue;

      let png = decodedByEntry.get(hit);
      if (!png) {
        try {
          const vtexBuf = readVpkFile(index, hit);
          const decoded = decodeVtexToPng(vtexBuf);
          if (decoded?.png && Buffer.isBuffer(decoded.png)) {
            png = decoded.png;
            decodedByEntry.set(hit, png);
          }
        } catch {
          // Skip unreadable or unsupported textures cleanly.
        }
      }

      if (png) {
        portraits.set(slug, png);
      }
    }
  } catch (err) {
    console.warn(`WARN: skipped local Deadlock portrait extraction (${err?.message || err})`);
  }

  return portraits;
}

function parseArgs(argv) {
  const opts = {
    outDir: path.join(APP_ROOT, 'tmp-qa'),
    sizes: DEFAULT_SIZES,
    only: null,
    baseUrl: null,
    chromium: process.env.CHROMIUM_BIN || '/usr/bin/chromium',
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--out' && argv[i + 1]) {
      opts.outDir = path.resolve(argv[++i]);
    } else if (arg === '--url' && argv[i + 1]) {
      opts.baseUrl = argv[++i].replace(/\/+$/, '');
    } else if (arg === '--chromium' && argv[i + 1]) {
      opts.chromium = argv[++i];
    } else if (arg === '--only' && argv[i + 1]) {
      opts.only = new Set(
        argv[++i]
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean),
      );
    } else if (arg === '--sizes' && argv[i + 1]) {
      opts.sizes = argv[++i]
        .split(',')
        .map((pair) => {
          const [w, h] = pair.trim().split('x').map(Number);
          if (!Number.isFinite(w) || !Number.isFinite(h) || w <= 0 || h <= 0) {
            throw new Error(`Invalid size specification: ${pair}`);
          }
          return { width: w, height: h };
        });
    }
  }
  return opts;
}

function startStaticServer(rootDir, localFonts = [], localPortraits = new Map()) {
  if (!fs.existsSync(path.join(rootDir, 'index.html'))) {
    throw new Error(
      `Missing ${path.join(rootDir, 'index.html')}. Run "npm run build" first or pass --url.`,
    );
  }

  const localFontMap = new Map(localFonts.map((f) => [f.file, f]));

  return new Promise((resolve, reject) => {
    const server = http.createServer((req, res) => {
      const reqUrl = new URL(req.url || '/', 'http://127.0.0.1');

      if (reqUrl.pathname.startsWith('/__local_fonts/')) {
        const fontFile = decodeURIComponent(
          reqUrl.pathname.slice('/__local_fonts/'.length),
        );
        const match = localFontMap.get(fontFile);
        if (!match) {
          res.writeHead(404);
          res.end('Not Found');
          return;
        }
        res.writeHead(200, {
          'Content-Type': match.mime,
          'Cache-Control': 'no-store',
        });
        fs.createReadStream(match.fullPath).pipe(res);
        return;
      }

      if (reqUrl.pathname.startsWith('/__local_portraits/')) {
        const rawName = decodeURIComponent(
          reqUrl.pathname.slice('/__local_portraits/'.length),
        );
        const slug = rawName.endsWith('.png') ? rawName.slice(0, -4) : rawName;
        const pngBuf = localPortraits.get(slug);
        if (!pngBuf) {
          res.writeHead(404);
          res.end('Not Found');
          return;
        }
        res.writeHead(200, {
          'Content-Type': 'image/png',
          'Content-Length': String(pngBuf.length),
          'Cache-Control': 'no-store',
        });
        res.end(pngBuf);
        return;
      }

      let relPath = decodeURIComponent(reqUrl.pathname).replace(/^\/+/, '');
      if (!relPath) relPath = 'index.html';

      let filePath = path.resolve(rootDir, relPath);
      if (!filePath.startsWith(rootDir)) {
        res.writeHead(403);
        res.end('Forbidden');
        return;
      }
      if (!fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) {
        filePath = path.join(rootDir, 'index.html');
      }

      const ext = path.extname(filePath).toLowerCase();
      res.writeHead(200, {
        'Content-Type': MIME_TYPES[ext] || 'application/octet-stream',
        'Cache-Control': 'no-store',
      });
      fs.createReadStream(filePath).pipe(res);
    });

    server.on('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      if (!addr || typeof addr === 'string') {
        reject(new Error('Failed to bind ephemeral HTTP port'));
        return;
      }
      resolve({
        server,
        url: `http://127.0.0.1:${addr.port}`,
      });
    });
  });
}

async function launchChromium(chromiumBin) {
  const userDataDir = fs.mkdtempSync('/tmp/glamour-qa-chromium-');
  const args = [
    '--headless=new',
    '--disable-gpu',
    '--no-sandbox',
    '--disable-dev-shm-usage',
    '--hide-scrollbars',
    '--remote-debugging-port=0',
    `--user-data-dir=${userDataDir}`,
    'about:blank',
  ];

  const proc = spawn(chromiumBin, args, {
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  const wsBrowserUrl = await new Promise((resolve, reject) => {
    let stderrBuf = '';
    const timeout = setTimeout(() => {
      reject(new Error(`Timed out waiting for Chromium DevTools endpoint.\n${stderrBuf}`));
    }, 15_000);

    proc.once('exit', (code) => {
      clearTimeout(timeout);
      reject(new Error(`Chromium exited early with code ${code}.\n${stderrBuf}`));
    });

    proc.stderr.on('data', (chunk) => {
      const text = chunk.toString('utf8');
      stderrBuf += text;
      const match = stderrBuf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (match) {
        clearTimeout(timeout);
        resolve(match[1]);
      }
    });
  });

  const debugOrigin = wsBrowserUrl.replace(/^ws:/, 'http:').replace(/\/devtools\/browser\/.*$/, '');
  const listRes = await fetch(`${debugOrigin}/json/list`);
  const targets = await listRes.json();
  const pageTarget = targets.find((t) => t.type === 'page' && t.webSocketDebuggerUrl);
  if (!pageTarget) {
    throw new Error('Could not find an active Chromium page target');
  }

  return {
    proc,
    userDataDir,
    pageWsUrl: pageTarget.webSocketDebuggerUrl,
  };
}

class CdpClient {
  constructor(wsUrl) {
    this.wsUrl = wsUrl;
    this.ws = null;
    this.nextId = 1;
    this.pending = new Map();
    this.listeners = new Map();
  }

  async connect() {
    this.ws = new WebSocket(this.wsUrl);
    await new Promise((resolve, reject) => {
      this.ws.addEventListener('open', resolve, { once: true });
      this.ws.addEventListener('error', (err) => reject(err), { once: true });
    });

    this.ws.addEventListener('message', (event) => {
      const msg = JSON.parse(String(event.data));
      if (typeof msg.id === 'number') {
        const entry = this.pending.get(msg.id);
        if (entry) {
          this.pending.delete(msg.id);
          if (msg.error) {
            entry.reject(new Error(`CDP ${entry.method}: ${msg.error.message}`));
          } else {
            entry.resolve(msg.result);
          }
        }
        return;
      }
      if (msg.method) {
        const handlers = this.listeners.get(msg.method);
        if (handlers) {
          for (const fn of handlers) fn(msg.params);
        }
      }
    });
  }

  on(method, fn) {
    if (!this.listeners.has(method)) {
      this.listeners.set(method, new Set());
    }
    this.listeners.get(method).add(fn);
  }

  send(method, params = {}, timeoutMs = 30_000) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`CDP ${method} timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (v) => {
          clearTimeout(timer);
          resolve(v);
        },
        reject: (e) => {
          clearTimeout(timer);
          reject(e);
        },
        method,
      });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  waitForEvent(method, timeoutMs = 15_000) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.listeners.get(method)?.delete(handler);
        reject(new Error(`Timed out waiting for CDP event ${method}`));
      }, timeoutMs);
      const handler = (params) => {
        clearTimeout(timer);
        this.listeners.get(method)?.delete(handler);
        resolve(params);
      };
      this.on(method, handler);
    });
  }

  close() {
    if (this.ws) {
      try {
        this.ws.close();
      } catch {
        // Ignore close race
      }
    }
  }
}

async function evaluateJson(cdp, expression) {
  const result = await cdp.send('Runtime.evaluate', {
    expression,
    awaitPromise: true,
    returnByValue: true,
  });
  if (result.exceptionDetails) {
    throw new Error(
      `Page evaluation failed: ${
        result.exceptionDetails.exception?.description ||
        result.exceptionDetails.text
      }`,
    );
  }
  return result.result?.value;
}

async function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function runAction(cdp, action) {
  if (action.wait) {
    await sleep(action.wait);
    return true;
  }
  return evaluateJson(
    cdp,
    `(() => {
      const a = ${JSON.stringify(action)};
      if (a.click) {
        const el = document.querySelector(a.click);
        if (!el) return false;
        el.click();
        return true;
      }
      if (a.clickText) {
        const el = Array.from(document.querySelectorAll('button, a, [role="radio"], [role="tab"]')).find(
          (n) => (n.textContent || '').trim() === a.clickText,
        );
        if (!el) return false;
        el.click();
        return true;
      }
      if (a.key) {
        document.body.dispatchEvent(new KeyboardEvent('keydown', { key: a.key, bubbles: true }));
        return true;
      }
      if (a.scroll) {
        const el = document.querySelector(a.scroll);
        if (!el) return false;
        el.scrollTop = el.scrollHeight;
        return true;
      }
      return false;
    })()`,
  );
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const shots = opts.only
    ? DEFAULT_SHOTS.filter((s) => opts.only.has(s.name))
    : DEFAULT_SHOTS;

  if (shots.length === 0) {
    throw new Error('No capture shots matched --only filter.');
  }

  const localDeadlockFonts = discoverLocalDeadlockFonts(LOCAL_DEADLOCK_FONTS_DIR);
  const localDeadlockFontCss =
    localDeadlockFonts.length > 0
      ? buildLocalDeadlockFontFaceCss(localDeadlockFonts)
      : '';

  let serverHandle = null;
  let baseUrl = opts.baseUrl;
  let localDeadlockPortraits = new Map();
  if (!baseUrl) {
    localDeadlockPortraits = await loadLocalDeadlockPortraits(LOCAL_DEADLOCK_VPK_PATH);
    serverHandle = await startStaticServer(
      DIST_DIR,
      localDeadlockFonts,
      localDeadlockPortraits,
    );
    baseUrl = serverHandle.url;
  }

  const browser = await launchChromium(opts.chromium);
  const cdp = new CdpClient(browser.pageWsUrl);
  const errors = [];

  try {
    await cdp.connect();
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Log.enable');

    if (serverHandle && localDeadlockPortraits.size > 0) {
      const portraitUrls = Object.fromEntries(
        Array.from(localDeadlockPortraits.keys()).map((slug) => [
          slug,
          `/__local_portraits/${encodeURIComponent(slug)}.png`,
        ]),
      );
      await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `window.__GLAMOUR_LOCAL_PORTRAITS__ = ${JSON.stringify(portraitUrls)};`,
      });
    }

    let currentShotTag = 'init';
    cdp.on('Runtime.consoleAPICalled', (params) => {
      if (params.type === 'error') {
        const text = (params.args || [])
          .map((a) => a.value ?? a.description ?? a.type)
          .join(' ');
        errors.push(`[${currentShotTag}] console.error: ${text}`);
      }
    });
    cdp.on('Runtime.exceptionThrown', (params) => {
      const desc =
        params.exceptionDetails?.exception?.description ||
        params.exceptionDetails?.text ||
        'Unknown JS exception';
      errors.push(`[${currentShotTag}] uncaught: ${desc}`);
    });
    cdp.on('Log.entryAdded', (params) => {
      if (params.entry?.level === 'error') {
        errors.push(`[${currentShotTag}] browser-log: ${params.entry.text}`);
      }
    });

    const captured = [];

    for (const size of opts.sizes) {
      const sizeLabel = `${size.width}x${size.height}`;
      const sizeOutDir = path.join(opts.outDir, sizeLabel);
      fs.mkdirSync(sizeOutDir, { recursive: true });

      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: size.width,
        height: size.height,
        deviceScaleFactor: 1,
        mobile: false,
      });

      for (const shot of shots) {
        currentShotTag = `${sizeLabel}/${shot.name}`;
        const url = `${baseUrl}/?preview=${encodeURIComponent(shot.preview)}&_shot=${encodeURIComponent(shot.name)}`;

        const loaded = cdp.waitForEvent('Page.loadEventFired', 15_000);
        await cdp.send('Page.navigate', { url });
        await loaded;

        // Inject local Deadlock @font-face rules during local QA preview capture only.
        if (serverHandle && localDeadlockFontCss) {
          await evaluateJson(
            cdp,
            `(async () => {
              let styleEl = document.getElementById('glamour-qa-local-deadlock-fonts');
              if (!styleEl) {
                styleEl = document.createElement('style');
                styleEl.id = 'glamour-qa-local-deadlock-fonts';
                document.head.appendChild(styleEl);
              }
              styleEl.textContent = ${JSON.stringify(localDeadlockFontCss)};
              const specs = ${JSON.stringify(
                localDeadlockFonts.map((f) => `${f.weight} 16px "${f.family}"`),
              )};
              await Promise.race([Promise.allSettled(specs.map((s) => document.fonts.load(s))), new Promise((r) => setTimeout(r, 3000))]);
              await Promise.race([document.fonts.ready, new Promise((r) => setTimeout(r, 3000))]);
              return true;
            })()`,
          );
        }

        // Wait for bundled @fontsource fonts and initial React hydration
        await evaluateJson(
          cdp,
          `(async () => {
            await Promise.race([document.fonts.ready, new Promise((r) => setTimeout(r, 3000))]);
            await Promise.race([new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))), new Promise((r) => setTimeout(r, 1000))]);
            return true;
          })()`,
        );
        await sleep(220);

        // Navigate to target screen when not the initial default screen
        if (shot.screen && shot.screen !== 'play') {
          const switched = await evaluateJson(
            cdp,
            `(() => {
              const target = ${JSON.stringify(shot.screen)};
              const direct = document.querySelector(
                '[data-nav="' + target + '"], [data-tab="' + target + '"], [data-screen-nav="' + target + '"]'
              );
              if (direct && typeof direct.click === 'function') {
                direct.click();
                return true;
              }
              const candidates = Array.from(document.querySelectorAll('button, a, [role="tab"]'));
              const byText = candidates.find((el) => {
                const text = (el.textContent || '').trim().toLowerCase();
                return text === target || text.startsWith(target + ' ');
              });
              if (byText && typeof byText.click === 'function') {
                byText.click();
                return true;
              }
              return false;
            })()`,
          );
          if (!switched) {
            console.warn(`WARN [${currentShotTag}]: could not find nav button for "${shot.screen}"`);
          }
          await evaluateJson(
            cdp,
            `(async () => {
              await Promise.race([document.fonts.ready, new Promise((r) => setTimeout(r, 3000))]);
              await Promise.race([new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))), new Promise((r) => setTimeout(r, 1000))]);
              return true;
            })()`,
          );
          await sleep(450);
        }

        for (const action of shot.actions || []) {
          const ok = await runAction(cdp, action);
          if (!ok) {
            errors.push(`[${currentShotTag}] action failed: ${JSON.stringify(action)}`);
          }
        }

        // Wait for all <img> portraits to load & decode before capturing PNG.
        const imgSummary = await evaluateJson(
          cdp,
          `(async () => {
            const waitImg = (img) => {
              if (img.complete) {
                return typeof img.decode === 'function'
                  ? img.decode().catch(() => {})
                  : Promise.resolve();
              }
              return new Promise((resolve) => {
                const done = () => resolve();
                img.addEventListener('load', done, { once: true });
                img.addEventListener('error', done, { once: true });
              });
            };
            const imgs = Array.from(document.querySelectorAll('img'));
            await Promise.race([
              Promise.all(imgs.map(waitImg)),
              new Promise((r) => setTimeout(r, 4000)),
            ]);
            await Promise.race([
              new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))),
              new Promise((r) => setTimeout(r, 1000)),
            ]);
            return {
              total: imgs.length,
              localPortraits: imgs.filter((i) => (i.getAttribute('src') || '').includes('/__local_portraits/') && i.complete && i.naturalWidth > 0).length,
              broken: imgs.filter((i) => !i.complete || i.naturalWidth === 0).map((i) => i.getAttribute('src')),
            };
          })()`,
        );

        const fontSummary = await evaluateJson(
          cdp,
          `Array.from(new Set(Array.from(document.fonts).filter((f) => f.status === 'loaded').map((f) => f.family)))`,
        );

        // Headless Chromium can starve frames, which freezes CSS transitions mid-flight.
        // Finish every finite animation so each PNG shows the settled state; the
        // atmosphere's infinite drift keeps running untouched.
        await evaluateJson(
          cdp,
          `(() => {
            for (const a of document.getAnimations()) {
              const t = a.effect && a.effect.getComputedTiming ? a.effect.getComputedTiming() : null;
              if (t && Number.isFinite(t.endTime) && a.playState === 'running') a.finish();
            }
            return true;
          })()`,
        );

        let shotData;
        try {
          shotData = await cdp.send('Page.captureScreenshot', { format: 'png', fromSurface: true }, 15_000);
        } catch {
          // Headless Chromium occasionally drops a frame request; one retry is enough.
          shotData = await cdp.send('Page.captureScreenshot', { format: 'png', fromSurface: true }, 15_000);
        }
        const outPath = path.join(sizeOutDir, `${shot.name}.png`);
        fs.writeFileSync(outPath, Buffer.from(shotData.data, 'base64'));
        captured.push({
          tag: currentShotTag,
          path: outPath,
          fonts: fontSummary || [],
          imgs: imgSummary || { total: 0, localPortraits: 0, broken: [] },
        });
        console.log(
          `captured ${currentShotTag} -> ${path.relative(APP_ROOT, outPath)}` +
            (imgSummary?.localPortraits
              ? ` (${imgSummary.localPortraits}/${imgSummary.total} local PNG portraits)`
              : ''),
        );
      }
    }

    const loadedFonts = new Set(captured.flatMap((c) => c.fonts));
    const maxLocalPortraits = captured.reduce(
      (max, c) => Math.max(max, c.imgs?.localPortraits || 0),
      0,
    );
    console.log(
      `\nSummary: ${captured.length} screenshots saved to ${path.relative(APP_ROOT, opts.outDir)}`,
    );
    console.log(`Loaded fonts: ${Array.from(loadedFonts).join(', ') || '(none)'}`);
    console.log(
      `Local Deadlock portraits: ${localDeadlockPortraits.size} decoded in-memory (${maxLocalPortraits} rendered on screen)`,
    );

    if (errors.length > 0) {
      console.error(`\nDetected ${errors.length} browser error(s):`);
      for (const err of errors) {
        console.error(`  - ${err}`);
      }
      process.exitCode = 1;
    }
  } finally {
    cdp.close();
    const exited = new Promise((resolve) => browser.proc.once('exit', resolve));
    browser.proc.kill('SIGTERM');
    await Promise.race([exited, sleep(3000)]);
    try {
      fs.rmSync(browser.userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
    } catch {
      // A leftover temp profile must not hide the real result.
    }
    if (serverHandle) {
      await new Promise((resolve) => serverHandle.server.close(resolve));
    }
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
