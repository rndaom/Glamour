#!/usr/bin/env node
/**
 * Builds Glamour's in-game Deadlock Panorama UI assets:
 *   1. Bundles TypeScript (src/index.ts) -> dist/glamour.js via esbuild.
 *   2. Compiles standalone Glamour Panorama layout (.vxml_c), stylesheet (.vcss_c),
 *      runtime config (.vjs_c), and bundled script (.vjs_c).
 *   3. Patches stock unconflicted HudCore host layout (panorama/layout/hud_personal_best.vxml_c)
 *      to include Glamour scripts without touching hud_escape_menu.vxml_c or any CompLock HUD++
 *      or Street Brawl Companion layout, and checks game/citadel/addons/ for zero collisions.
 *   4. Writes compiled Source 2 files into dist/files/ (ready for glamour-agent to embed
 *      inline into pak01_dir.vpk) AND packs standalone dist/glamour_ui_dir.vpk.
 *
 * Usage:
 *   node tools/build.mjs [--game <DeadlockDir>] [--no-game] [--bridge-url <https://...>]
 *                        [--port <38471>] [--token <secret>] [--baseline <path>]
 *                        [--update-baseline]
 */
import { build } from 'esbuild';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  buildLayoutResource,
  buildScriptResource,
  buildStyleResource,
} from './lib/kv3.mjs';
import { parseVpkBuffer, readVpkFile, readVpkIndex, vpkWrite } from './lib/vpk.mjs';
import {
  DEFAULT_BASELINE_PATH,
  ESCAPE_MENU_LAYOUT_PATH,
  HOST_LAYOUT_PATH,
  HOST_PANEL_NAME,
  HOST_SCRIPT_NAMES,
  checkVpkDrift,
  createBaselineFromVpk,
  findGameDir,
  formatDriftReport,
  loadBaseline,
  patchHostLayoutScripts,
  readClientVersion,
  sha256Hex,
  verifyPatchedHostLayout,
  writeBaseline,
} from './check_drift.mjs';

export { HOST_LAYOUT_PATH, HOST_PANEL_NAME, patchHostLayoutScripts };

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const PKG = JSON.parse(fs.readFileSync(path.join(ROOT, 'package.json'), 'utf8'));
const MOD_VERSION = String(PKG.version || '0.1.0');

const DEFAULT_BRIDGE_URL = 'https://glamour.rndaom.com/bridge.html';
const DEFAULT_PORT = 38471;

const attrNode = (k, v) => ({
  eType: 'PANEL_ATTRIBUTE',
  name: k,
  child: { eType: 'PANEL_ATTRIBUTE_VALUE', name: String(v) },
});

export function P(kind, id = null, cls = null, kids = [], attrs = {}) {
  const given = {
    ...(id ? { id } : {}),
    ...(cls ? { class: cls } : {}),
    hittest: 'false',
    ...attrs,
  };
  return {
    eType: 'PANEL',
    name: kind,
    vecChildren: [...Object.entries(given).map(([k, v]) => attrNode(k, v)), ...kids],
  };
}

export function L(id = null, cls = null, text = null, attrs = {}) {
  return P('Label', id, cls, [], { ...(text !== null ? { text } : {}), ...attrs });
}

const includeRef = (compiledPath) => ({
  eType: 'INCLUDE',
  child: { eType: 'REFERENCE_COMPILED', name: compiledPath },
});

/** Standalone Escape-menu drawer layout AST (loaded via BLoadLayout into #GlamourHost). */
export function glamourDrawerLayoutAst() {
  return {
    eType: 'ROOT',
    vecChildren: [
      {
        eType: 'STYLES',
        vecChildren: [
          includeRef('panorama/styles/citadel_base_styles.vcss'),
          includeRef('panorama/styles/glamour_drawer.vcss'),
        ],
      },
      P(
        'Panel',
        null,
        'GlamourOverlayRoot',
        [
          P('Panel', 'GlamourBackdrop', null, [], { hittest: 'true' }),
          P(
            'Panel',
            'GlamourDrawer',
            null,
            [
              P(
                'Panel',
                'GlamourInner',
                null,
                [
                  P(
                    'Panel',
                    'GlamourHead',
                    null,
                    [
                      L('GlamourTitle', null, 'GLAMOUR'),
                      P('Button', 'GlamourClose', null, [], { hittest: 'true' }),
                    ],
                    { hittest: 'true' },
                  ),
                  P(
                    'Panel',
                    'GlamourOfflineBanner',
                    null,
                    [
                      P('Panel', 'GlamourOfflineGem'),
                      L(
                        'GlamourOfflineText',
                        null,
                        "Glamour isn't running — launch Deadlock through Steam with Glamour's launch option.",
                      ),
                      P(
                        'Button',
                        'GlamourRetryBtn',
                        null,
                        [L('GlamourRetryLabel', null, 'Retry')],
                        { hittest: 'true' },
                      ),
                    ],
                    { hittest: 'true' },
                  ),
                  P('Panel', 'GlamourTabs', null, [], { hittest: 'true' }),
                  P('Panel', 'GlamourBodies', null, [], { hittest: 'true' }),
                  P(
                    'Panel',
                    'GlamourFoot',
                    null,
                    [
                      P('Panel', 'GlamourStatusGem'),
                      L('GlamourStatusText', null, 'Not Running'),
                      L('GlamourGenLabel', null, ''),
                    ],
                    { hittest: 'true' },
                  ),
                ],
                { hittest: 'true' },
              ),
              P('Panel', null, 'GlamourCorner GlamourCornerTL'),
              P('Panel', null, 'GlamourCorner GlamourCornerTR'),
              P('Panel', null, 'GlamourCorner GlamourCornerBL'),
              P('Panel', null, 'GlamourCorner GlamourCornerBR'),
            ],
            { hittest: 'true' },
          ),
        ],
        { hittest: 'false' },
      ),
    ],
  };
}

/** Generate default glamour_config.js (overridable inline by glamour-agent at launch). */
export function buildConfigScriptSource({
  bridgeUrl = DEFAULT_BRIDGE_URL,
  port = DEFAULT_PORT,
  token = '',
} = {}) {
  const portExpr =
    port === DEFAULT_PORT
      ? `Number("__GLAMOUR_PORT__") || ${DEFAULT_PORT}`
      : String(port);
  const tokenExpr =
    !token
      ? `("__GLAMOUR_TOKEN__" === "__GLAMOUR_" + "TOKEN__" ? "" : "__GLAMOUR_TOKEN__")`
      : JSON.stringify(token);
  return `var GlamourConfig = { bridgeUrl: ${JSON.stringify(bridgeUrl)}, port: ${portExpr}, token: ${tokenExpr} };\n`;
}

/** Verify our compiled Panorama files never collide with installed addons (CompLock HUD++, SBC, etc.). */
export function checkAddonCollisions(addonsDir, ourFilePaths) {
  const collisions = [];
  if (!fs.existsSync(addonsDir)) return collisions;
  const wantLower = ourFilePaths.map((p) => [p, p.toLowerCase()]);
  for (const entry of fs.readdirSync(addonsDir).sort()) {
    if (!/^pak\d+_dir\.vpk$/i.test(entry)) continue;
    try {
      const idx = readVpkIndex(path.join(addonsDir, entry));
      const otherLower = new Set([...idx.entries.keys()].map((k) => k.toLowerCase()));
      for (const [filePath, low] of wantLower) {
        if (otherLower.has(low)) {
          collisions.push(`${entry} already owns ${filePath}`);
        }
      }
    } catch {
      // ignore non-v2 or foreign pak files
    }
  }
  return collisions;
}

function writeTreeToDisk(baseDir, fileMap) {
  fs.rmSync(baseDir, { recursive: true, force: true });
  fs.mkdirSync(baseDir, { recursive: true });
  for (const [relPath, buf] of Object.entries(fileMap)) {
    const dest = path.join(baseDir, relPath);
    fs.mkdirSync(path.dirname(dest), { recursive: true });
    fs.writeFileSync(dest, buf);
  }
}

/**
 * Build Glamour's Panorama UI assets, run stock layout drift checks when Deadlock is present,
 * and emit dist/files/, dist/glamour_ui_dir.vpk, and dist/manifest.json.
 *
 * @param {object} [options]
 * @param {string} [options.game]
 * @param {boolean} [options.noGame]
 * @param {string} [options.bridgeUrl]
 * @param {number} [options.port]
 * @param {string} [options.token]
 * @param {string} [options.baselinePath]
 * @param {boolean} [options.updateBaseline]
 * @param {string} [options.distDir]
 */
export async function buildGlamourPanorama(options = {}) {
  const distDir = options.distDir ?? path.join(ROOT, 'dist');
  const filesDir = path.join(distDir, 'files');
  const baselinePath = options.baselinePath ?? DEFAULT_BASELINE_PATH;
  const updateBaseline = Boolean(options.updateBaseline);

  if (updateBaseline && options.noGame) {
    throw new Error('--update-baseline cannot be combined with --no-game');
  }

  let validatedPort = DEFAULT_PORT;
  if (options.port !== undefined) {
    const parsedPort = Number(options.port);
    if (!Number.isInteger(parsedPort) || parsedPort < 1024 || parsedPort > 65535) {
      throw new Error(
        `Invalid --port "${String(options.port)}": expected integer in 1024..65535`,
      );
    }
    validatedPort = parsedPort;
  }

  const validatedBridgeUrl = options.bridgeUrl ?? DEFAULT_BRIDGE_URL;
  if (
    typeof validatedBridgeUrl !== 'string' ||
    !/^https:\/\/[^/\s#:?@]+(?::\d{1,5})?(?:\/[^\s#]*)?$/i.test(validatedBridgeUrl.trim())
  ) {
    throw new Error(
      `Invalid --bridge-url "${String(options.bridgeUrl)}": must be a valid https:// URL`,
    );
  }

  let clientVersion = 'unknown';
  let hostLayoutPatched = false;
  let baselineUpdated = false;
  let patchedHostBuf = null;
  let driftResult = null;
  let gameAddonsDir = null;

  const gameDir = options.noGame ? null : findGameDir(options.game);
  if (updateBaseline && !gameDir) {
    throw new Error(
      'Cannot update stock baseline: Deadlock installation not found (pass --game <DeadlockDir>).',
    );
  }

  if (gameDir) {
    const citadel = path.join(gameDir, 'game', 'citadel');
    gameAddonsDir = path.join(citadel, 'addons');
    clientVersion = readClientVersion(gameDir);
    const stockIndex = readVpkIndex(path.join(citadel, 'pak01_dir.vpk'));
    const existingBaseline = loadBaseline(baselinePath);

    driftResult = checkVpkDrift({
      vpkIndex: stockIndex,
      baseline: existingBaseline,
      clientVersion,
    });

    if (driftResult.status === 'DRIFT_BREAKING') {
      const err = new Error(formatDriftReport(driftResult));
      // @ts-ignore attach structured exit metadata for CLI and test callers
      err.exitCode = 2;
      // @ts-ignore attach drift result for programmatic callers
      err.driftResult = driftResult;
      throw err;
    }

    if (updateBaseline) {
      const nextBaseline = createBaselineFromVpk({
        vpkIndex: stockIndex,
        clientVersion,
        existingBaseline,
      });
      writeBaseline(baselinePath, nextBaseline);
      baselineUpdated = true;
      driftResult = checkVpkDrift({
        vpkIndex: stockIndex,
        baseline: nextBaseline,
        clientVersion,
      });
      if (driftResult.status !== 'MATCH') {
        const err = new Error(
          `Baseline re-verification failed after update:\n${formatDriftReport(driftResult)}`,
        );
        // @ts-ignore attach structured exit metadata
        err.exitCode = driftResult.exitCode || 1;
        throw err;
      }
      console.log(
        `Updated stock baseline at ${baselinePath} (client ${clientVersion}, host sha256=${nextBaseline.stock_host_layout_sha256}).`,
      );
    } else if (driftResult.status === 'DRIFT_COMPATIBLE' || driftResult.status === 'NO_BASELINE') {
      console.warn(formatDriftReport(driftResult));
    }

    const stockHostBuf = readVpkFile(stockIndex, HOST_LAYOUT_PATH);
    patchedHostBuf = patchHostLayoutScripts(stockHostBuf, HOST_PANEL_NAME, HOST_SCRIPT_NAMES);
    verifyPatchedHostLayout(patchedHostBuf, HOST_PANEL_NAME, HOST_SCRIPT_NAMES);
    hostLayoutPatched = true;
  } else if (!options.noGame) {
    console.warn(
      'Deadlock installation not found; built standalone Glamour assets without patched host layout.',
    );
  }

  fs.mkdirSync(distDir, { recursive: true });

  const bundleOut = path.join(distDir, 'glamour.js');
  await build({
    entryPoints: [path.join(ROOT, 'src', 'index.ts')],
    outfile: bundleOut,
    bundle: true,
    minify: false,
    format: 'iife',
    platform: 'neutral',
    target: 'es2020',
    mainFields: ['module', 'main'],
  });
  const bundleBuf = fs.readFileSync(bundleOut);

  const configSource = buildConfigScriptSource({
    bridgeUrl: validatedBridgeUrl.trim(),
    port: validatedPort,
    token: options.token ?? '',
  });
  const configOut = path.join(distDir, 'glamour_config.js');
  fs.writeFileSync(configOut, configSource, 'utf8');

  const cssBuf = fs.readFileSync(path.join(ROOT, 'styles', 'glamour_drawer.css'));

  const compiledFiles = {
    'panorama/layout/glamour_drawer.vxml_c': buildLayoutResource(
      'glamour_drawer',
      glamourDrawerLayoutAst(),
    ),
    'panorama/styles/glamour_drawer.vcss_c': buildStyleResource('glamour_drawer', cssBuf),
    'panorama/scripts/glamour_config.vjs_c': buildScriptResource(
      'glamour_config',
      Buffer.from(configSource, 'utf8'),
    ),
    'panorama/scripts/glamour.vjs_c': buildScriptResource('glamour', bundleBuf),
  };

  if (patchedHostBuf) {
    compiledFiles[HOST_LAYOUT_PATH] = patchedHostBuf;
  }

  if (gameAddonsDir) {
    const collisions = checkAddonCollisions(gameAddonsDir, Object.keys(compiledFiles));
    if (collisions.length > 0) {
      throw new Error(`Addon layout collision detected:\n  - ${collisions.join('\n  - ')}`);
    }
  }

  // Write compiled Panorama files tree for direct inline embedding by glamour-agent.
  writeTreeToDisk(filesDir, compiledFiles);

  // Copy static HTTPS bridge page into dist/ for deployment/testing.
  const bridgeSrc = path.join(ROOT, 'bridge-page', 'bridge.html');
  const bridgeDest = path.join(distDir, 'bridge.html');
  fs.copyFileSync(bridgeSrc, bridgeDest);

  // Pack standalone VPK for isolated testing.
  const vpkEntries = {
    ...compiledFiles,
    'addoninfo.txt': Buffer.from(
      `"AddonInfo"\n{\n    addontitle "Glamour UI"\n    addonversion "${MOD_VERSION}"\n    builtforclient "${clientVersion}"\n}\n`,
      'utf8',
    ),
  };
  const vpkBuf = vpkWrite(vpkEntries);
  // Read-back verification of VPK directory tree.
  const verified = parseVpkBuffer(vpkBuf, 'glamour_ui_dir.vpk');
  if (verified.entries.size !== Object.keys(vpkEntries).length) {
    throw new Error('VPK verification entry count mismatch');
  }
  const vpkOut = path.join(distDir, 'glamour_ui_dir.vpk');
  fs.writeFileSync(vpkOut, vpkBuf);
  const bundleVpkSha256 = sha256Hex(vpkBuf);

  const watchedManifest = {};
  if (driftResult?.watchedLayouts) {
    for (const [layoutPath, info] of Object.entries(driftResult.watchedLayouts)) {
      watchedManifest[layoutPath] = {
        sha256: info.sha256,
        status: info.status,
      };
    }
  }

  const manifest = {
    schema_version: 1,
    version: MOD_VERSION,
    client_version: clientVersion,
    stock_entry_path: HOST_LAYOUT_PATH,
    host_layout_patched: hostLayoutPatched,
    stock_host_layout_sha256: driftResult?.stockSha256 ?? null,
    stock_escape_menu_sha256: driftResult?.watchedLayouts?.[ESCAPE_MENU_LAYOUT_PATH]?.sha256 ?? null,
    bundle_vpk_path: 'glamour_ui_dir.vpk',
    bundle_vpk_sha256: bundleVpkSha256,
    drift_status: driftResult ? driftResult.status : 'SKIPPED_NO_GAME',
    anchors_verified: driftResult ? driftResult.anchorsVerified : false,
    watched_layouts: watchedManifest,
    files: Object.entries(compiledFiles)
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
      .map(([vpkPath, buf]) => ({
        path: vpkPath,
        bytes: buf.length,
        sha256: sha256Hex(buf),
      })),
  };
  const manifestOut = path.join(distDir, 'manifest.json');
  fs.writeFileSync(manifestOut, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');

  console.log(
    `Built Glamour Panorama UI: ${Object.keys(compiledFiles).length} compiled files in dist/files/ + dist/glamour_ui_dir.vpk (${Math.round(vpkBuf.length / 1024)} KB, client ${clientVersion}, hostPatched=${hostLayoutPatched}, drift=${manifest.drift_status}).`,
  );

  return {
    bundleOut,
    filesDir,
    vpkOut,
    bridgeDest,
    manifestOut,
    manifest,
    driftResult,
    bundleVpkSha256,
    baselineUpdated,
    clientVersion,
    hostLayoutPatched,
    filePaths: Object.keys(compiledFiles),
  };
}

if (path.resolve(process.argv[1] ?? '') === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const argVal = (flag) => {
    const idx = args.indexOf(flag);
    if (idx < 0) return undefined;
    const next = args[idx + 1];
    if (next === undefined || next.startsWith('--')) {
      throw new Error(`Flag ${flag} requires a value`);
    }
    return next;
  };
  Promise.resolve()
    .then(() => {
      const portRaw = argVal('--port');
      let parsedPort;
      if (portRaw !== undefined) {
        if (!/^\d+$/.test(portRaw.trim())) {
          throw new Error(`Invalid --port "${portRaw}": expected integer in 1024..65535`);
        }
        parsedPort = Number(portRaw.trim());
        if (!Number.isInteger(parsedPort) || parsedPort < 1024 || parsedPort > 65535) {
          throw new Error(`Invalid --port "${portRaw}": expected integer in 1024..65535`);
        }
      }
      const baselineArg = argVal('--baseline');
      return buildGlamourPanorama({
        game: argVal('--game'),
        noGame: args.includes('--no-game'),
        bridgeUrl: argVal('--bridge-url'),
        port: parsedPort,
        token: argVal('--token'),
        baselinePath: baselineArg ? path.resolve(baselineArg) : undefined,
        updateBaseline: args.includes('--update-baseline'),
      });
    })
    .catch((err) => {
      console.error(`Glamour Panorama build failed: ${err.message}`);
      process.exit(typeof err?.exitCode === 'number' ? err.exitCode : 1);
    });
}
