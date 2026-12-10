#!/usr/bin/env node
/**
 * Detects Deadlock stock Panorama layout drift against panorama/stock_baseline.json.
 *
 * Glamour patches panorama/layout/hud_personal_best.vxml_c (unconflicted HudCore host
 * panel CitadelHudPersonalBest) at build time and hooks panorama/layout/hud_escape_menu.vxml_c
 * (#EscapeMenu -> #SubOptions) and panorama/layout/hud.vxml_c at runtime.
 *
 * Classification:
 *   - MATCH:            SHA-256 matches baseline and all required anchors + patch simulation pass.
 *   - DRIFT_COMPATIBLE: Stock SHA-256 changed, but all required anchors + patch simulation pass.
 *                       Exits 0 with a notice recommending `npm run rebase-stock`.
 *   - NO_BASELINE:      No stock_baseline.json present, and all required anchors + patch pass.
 *                       Exits 0 with a notice recommending `npm run rebase-stock`.
 *   - DRIFT_BREAKING:   Missing VPK entry, parse error, missing required anchor, or patch
 *                       simulation failure. Exits 2 with exact diagnostics.
 *
 * Usage:
 *   node tools/check_drift.mjs [--game <DeadlockDir>] [--baseline <path>] [--json] [--allow-missing-game]
 */
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';
import { buildResource, decodeKv3, encodeKv3, readResourceBlocks } from './lib/kv3.mjs';
import { readVpkFile, readVpkIndex } from './lib/vpk.mjs';

export const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
export const DEFAULT_BASELINE_PATH = path.join(ROOT, 'stock_baseline.json');

// Verified HudCore direct child mounted in stock hud.vxml_c and CompLock hud.vxml_c,
// with zero overlap against CompLock HUD++ or Street Brawl Companion.
export const HOST_LAYOUT_PATH = 'panorama/layout/hud_personal_best.vxml_c';
export const HOST_PANEL_NAME = 'CitadelHudPersonalBest';
export const HOST_SCRIPT_NAMES = ['glamour_config', 'glamour'];

// Stock Escape menu, root HUD, and TopBar layouts queried at runtime by GlamourEscapeUi and GlamourRosterWatcher.
export const ESCAPE_MENU_LAYOUT_PATH = 'panorama/layout/hud_escape_menu.vxml_c';
export const HUD_LAYOUT_PATH = 'panorama/layout/hud.vxml_c';
export const TOP_BAR_LAYOUT_PATH = 'panorama/layout/citadel_hud_top_bar.vxml_c';
export const TOP_BAR_PLAYER_LAYOUT_PATH = 'panorama/layout/citadel_hud_top_bar_player.vxml_c';

export const GAME_GUESSES = [
  path.join(os.homedir(), '.local/share/Steam/steamapps/common/Deadlock'),
  path.join(os.homedir(), '.steam/steam/steamapps/common/Deadlock'),
  path.join(
    os.homedir(),
    '.var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/Deadlock',
  ),
  'C:/Program Files (x86)/Steam/steamapps/common/Deadlock',
];

export const DEFAULT_HOST_REQUIRED_ANCHORS = [
  'block:LaCo',
  'block:DATA',
  'ast:ROOT',
  `top_panel:${HOST_PANEL_NAME}`,
  'top_section:STYLES',
];

export const DEFAULT_WATCHED_LAYOUT_ANCHORS = {
  [ESCAPE_MENU_LAYOUT_PATH]: [
    'block:LaCo',
    'block:DATA',
    'ast:ROOT',
    'top_panel:CitadelHudEscapeMenu',
    'id:SubOptions',
    'id:quit',
    'id:changehero',
    'id:EscapeButton',
    'class:SettingsRow',
    'class:FeedbackRow',
    'class:nav_menu_item',
    'class:minor',
    'class:menuButtonLabel',
  ],
  [HUD_LAYOUT_PATH]: [
    'block:LaCo',
    'block:DATA',
    'ast:ROOT',
    'top_panel:CitadelHud',
    `panel:${HOST_PANEL_NAME}`,
    'panel_id:CitadelHudEscapeMenu#EscapeMenu',
    'panel_id:CitadelHudTopBar#TopBar',
  ],
  [TOP_BAR_LAYOUT_PATH]: [
    'block:LaCo',
    'block:DATA',
    'ast:ROOT',
    'top_panel:CitadelHudTopBar',
    'panel:CitadelHudTopBarTeam',
    'panel_id:CitadelHudTopBarTeam#TeamFriendly',
    'panel_id:CitadelHudTopBarTeam#TeamEnemy',
  ],
  [TOP_BAR_PLAYER_LAYOUT_PATH]: [
    'block:LaCo',
    'block:DATA',
    'ast:ROOT',
    'top_panel:CitadelHudTopBarPlayer',
    'panel_id:CitadelHeroBadge#HeroBadge',
    'id:HeroBadge',
    'class:PlayerName',
    'class:HeroName',
  ],
};

const includeRef = (compiledPath) => ({
  eType: 'INCLUDE',
  child: { eType: 'REFERENCE_COMPILED', name: compiledPath },
});

/** Compute lowercase SHA-256 hex digest of a Buffer or Uint8Array. */
export function sha256Hex(buf) {
  return crypto.createHash('sha256').update(buf).digest('hex');
}

/** Locate local Deadlock installation containing game/citadel/pak01_dir.vpk. */
export function findGameDir(explicitArg = undefined) {
  const candidates = [];
  const pushCandidate = (raw) => {
    if (!raw || typeof raw !== 'string') return;
    let resolved = raw.startsWith('~') ? path.join(os.homedir(), raw.slice(1)) : raw;
    resolved = resolved.replace(/[\\/]+$/, '');
    const suffix = `${path.sep}game${path.sep}citadel`;
    if (resolved.endsWith(suffix) || resolved.endsWith('/game/citadel')) {
      resolved = resolved.slice(0, -'/game/citadel'.length);
    }
    if (resolved && !candidates.includes(resolved)) {
      candidates.push(resolved);
    }
  };

  if (explicitArg) {
    pushCandidate(explicitArg);
  } else {
    pushCandidate(process.env.DEADLOCK_DIR);
    pushCandidate(process.env.DEADLOCK_CITADEL_DIR);

    const vdfFiles = [
      path.join(os.homedir(), '.local/share/Steam/steamapps/libraryfolders.vdf'),
      path.join(os.homedir(), '.steam/steam/steamapps/libraryfolders.vdf'),
      path.join(
        os.homedir(),
        '.var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/libraryfolders.vdf',
      ),
      'C:/Program Files (x86)/Steam/steamapps/libraryfolders.vdf',
    ];
    for (const vdf of vdfFiles) {
      try {
        const text = fs.readFileSync(vdf, 'utf8');
        for (const match of text.matchAll(/^\s*"path"\s+"([^"]+)"/gm)) {
          const lib = match[1].replace(/\\\\/g, '\\');
          pushCandidate(path.join(lib, 'steamapps', 'common', 'Deadlock'));
        }
      } catch {
        // ignore missing libraryfolders.vdf
      }
    }

    for (const guess of GAME_GUESSES) {
      pushCandidate(guess);
    }
  }

  for (const resolved of candidates) {
    if (fs.existsSync(path.join(resolved, 'game', 'citadel', 'pak01_dir.vpk'))) {
      return resolved;
    }
  }
  return null;
}

/** Read Deadlock ClientVersion from game/citadel/steam.inf (returns 'unknown' if unreadable). */
export function readClientVersion(gameDir) {
  try {
    const steamInf = fs.readFileSync(path.join(gameDir, 'game', 'citadel', 'steam.inf'), 'utf8');
    return /ClientVersion=(\d+)/.exec(steamInf)?.[1] ?? 'unknown';
  } catch {
    return 'unknown';
  }
}

/** Patch a stock Source 2 .vxml_c buffer with additional script includes only (preserving all stock panels/styles). */
export function patchHostLayoutScripts(stockBuf, expectedPanelName, scriptNames) {
  const { resourceVersion, blocks } = readResourceBlocks(stockBuf);
  const kinds = blocks.map((b) => b.type);
  const blockMap = new Map(blocks.map((b) => [b.type, b.data]));
  if (!blockMap.has('LaCo') || !blockMap.has('DATA')) {
    throw new Error(`Unexpected layout blocks [${kinds.join(', ')}] for ${expectedPanelName}`);
  }

  const tree = decodeKv3(blockMap.get('LaCo'));
  const root = tree.m_AST?.m_pRoot;
  if (!root || root.eType !== 'ROOT' || !Array.isArray(root.vecChildren)) {
    throw new Error(`Expected ROOT AST node in ${expectedPanelName}`);
  }

  const kids = root.vecChildren;
  const panels = kids.filter((k) => k.eType === 'PANEL');
  if (panels.length !== 1 || panels[0].name !== expectedPanelName) {
    throw new Error(
      `Expected single top panel ${expectedPanelName}, found ${panels.map((p) => p.name).join(', ')}`,
    );
  }

  const styleNodes = kids.filter((k) => k.eType === 'STYLES');
  if (styleNodes.length !== 1) {
    throw new Error(`${expectedPanelName} has unexpected STYLES count (${styleNodes.length})`);
  }

  const includes = scriptNames.map((s) => includeRef(`panorama/scripts/${s}.vjs`));
  const existingScripts = kids.find((k) => k.eType === 'SCRIPTS');
  if (existingScripts) {
    if (!Array.isArray(existingScripts.vecChildren)) {
      existingScripts.vecChildren = existingScripts.child ? [existingScripts.child] : [];
      delete existingScripts.child;
    }
    const present = new Set(
      existingScripts.vecChildren
        .map((item) => item?.child?.name)
        .filter((name) => typeof name === 'string'),
    );
    for (const inc of includes) {
      if (!present.has(inc.child.name)) {
        existingScripts.vecChildren.push(inc);
        present.add(inc.child.name);
      }
    }
  } else {
    kids.splice(kids.indexOf(styleNodes[0]) + 1, 0, {
      eType: 'SCRIPTS',
      vecChildren: includes,
    });
  }

  const laco = encodeKv3(tree);
  // Structural round-trip check before writing bytes.
  decodeKv3(laco);
  const oldData = blockMap.get('DATA');
  if (oldData.length < 4) {
    throw new Error(`Unexpected DATA block length (${oldData.length}) for ${expectedPanelName}`);
  }
  const newData = Buffer.from(oldData);
  newData.writeUInt32LE(zlib.crc32(laco) >>> 0, 0);
  blockMap.set('DATA', newData);
  blockMap.set('LaCo', laco);
  return buildResource(resourceVersion, kinds.map((k) => [k, blockMap.get(k)]));
}

/** Verify a patched .vxml_c buffer round-trips cleanly with all expected SCRIPTS includes and matching CRC32. */
export function verifyPatchedHostLayout(patchedBuf, expectedPanelName, scriptNames) {
  const { blocks } = readResourceBlocks(patchedBuf);
  const blockMap = new Map(blocks.map((b) => [b.type, b.data]));
  const laco = blockMap.get('LaCo');
  const data = blockMap.get('DATA');
  if (!laco || !data) {
    throw new Error('Patched layout is missing LaCo or DATA block');
  }
  const expectedCrc = zlib.crc32(laco) >>> 0;
  const actualCrc = data.readUInt32LE(0);
  if (actualCrc !== expectedCrc) {
    throw new Error(`Patched layout DATA CRC32 mismatch (${actualCrc} !== ${expectedCrc})`);
  }
  const decoded = decodeKv3(laco);
  const root = decoded?.m_AST?.m_pRoot;
  if (!root || root.eType !== 'ROOT' || !Array.isArray(root.vecChildren)) {
    throw new Error('Patched layout failed ROOT AST verification');
  }
  const panels = root.vecChildren.filter((k) => k.eType === 'PANEL');
  if (panels.length !== 1 || panels[0].name !== expectedPanelName) {
    throw new Error(`Patched layout lost top panel ${expectedPanelName}`);
  }
  const scriptsNode = root.vecChildren.find((k) => k.eType === 'SCRIPTS');
  const scriptItems = scriptsNode
    ? Array.isArray(scriptsNode.vecChildren)
      ? scriptsNode.vecChildren
      : scriptsNode.child
        ? [scriptsNode.child]
        : []
    : [];
  const includedNames = new Set(scriptItems.map((item) => item?.child?.name).filter(Boolean));
  for (const scriptName of scriptNames) {
    const want = `panorama/scripts/${scriptName}.vjs`;
    if (!includedNames.has(want)) {
      throw new Error(`Patched layout missing expected script include ${want}`);
    }
  }
}

function directChildrenOf(node) {
  if (!node || typeof node !== 'object') return [];
  const out = [];
  if (node.child && typeof node.child === 'object') out.push(node.child);
  if (Array.isArray(node.vecChildren)) {
    for (const child of node.vecChildren) {
      if (child && typeof child === 'object') out.push(child);
    }
  }
  return out;
}

function indexAst(root) {
  const panels = new Set();
  const ids = new Set();
  const classes = new Set();
  const panelIds = new Set();
  const strings = new Set();

  const walk = (node) => {
    if (!node || typeof node !== 'object') return;
    if (typeof node.name === 'string' && node.name.length > 0) {
      strings.add(node.name);
    }
    if (node.eType === 'PANEL' && typeof node.name === 'string') {
      panels.add(node.name);
      for (const child of directChildrenOf(node)) {
        if (child.eType === 'PANEL_ATTRIBUTE' && child.name === 'id' && child.child?.name) {
          panelIds.add(`${node.name}#${child.child.name}`);
        }
      }
    }
    if (node.eType === 'PANEL_ATTRIBUTE' && node.child?.name) {
      const val = String(node.child.name);
      if (node.name === 'id') {
        ids.add(val);
      } else if (node.name === 'class') {
        for (const token of val.split(/\s+/)) {
          if (token) classes.add(token);
        }
      }
    }
    for (const child of directChildrenOf(node)) {
      walk(child);
    }
  };

  walk(root);
  return { panels, ids, classes, panelIds, strings };
}

function parseCompiledLayout(buf) {
  const { blocks } = readResourceBlocks(buf);
  const blockTypes = new Set(blocks.map((b) => b.type));
  const laco = blocks.find((b) => b.type === 'LaCo');
  let astRoot = null;
  let kv3Error = null;
  if (laco) {
    try {
      const tree = decodeKv3(laco.data);
      astRoot = tree?.m_AST?.m_pRoot ?? null;
    } catch (err) {
      kv3Error = err instanceof Error ? err.message : String(err);
    }
  }
  return { blockTypes, astRoot, kv3Error };
}

/**
 * Verify all required structural anchors against a compiled .vxml_c buffer and/or XML text.
 *
 * Supported anchor forms:
 *   - block:<TYPE>          Source 2 resource block exists (e.g. block:LaCo, block:DATA)
 *   - ast:<ETYPE>           m_AST.m_pRoot.eType equals <ETYPE> (e.g. ast:ROOT)
 *   - top_panel:<NAME>      ROOT has exactly 1 direct PANEL child named <NAME>
 *   - top_section:<ETYPE>   ROOT has exactly 1 direct child with eType === <ETYPE>
 *   - panel:<NAME>          Any PANEL descendant has name === <NAME>
 *   - id:<ID>               Any PANEL_ATTRIBUTE id equals <ID>
 *   - class:<CLASS>         Any PANEL_ATTRIBUTE class list contains <CLASS>
 *   - panel_id:<P>#<ID>     A PANEL named <P> has direct attribute id === <ID>
 *   - <plain string>        Substring match in xmlText or decoded AST string values
 *
 * @param {object} [params]
 * @param {Buffer | Uint8Array | null} [params.buf]
 * @param {string | null} [params.xmlText]
 * @param {string[]} [params.requiredAnchors]
 */
export function verifyLayoutAnchors({
  buf = null,
  xmlText = null,
  requiredAnchors = DEFAULT_HOST_REQUIRED_ANCHORS,
} = {}) {
  let blockTypes = null;
  let astRoot = null;
  let parseError = null;

  if (buf !== null && buf !== undefined) {
    try {
      const parsed = parseCompiledLayout(Buffer.isBuffer(buf) ? buf : Buffer.from(buf));
      blockTypes = parsed.blockTypes;
      astRoot = parsed.astRoot;
      if (parsed.kv3Error) {
        parseError = `Failed to decode LaCo KV3: ${parsed.kv3Error}`;
      }
    } catch (err) {
      parseError = `Failed to parse Source 2 layout resource: ${err instanceof Error ? err.message : String(err)}`;
    }
  }

  const astIndex = astRoot ? indexAst(astRoot) : null;
  const topChildren = Array.isArray(astRoot?.vecChildren) ? astRoot.vecChildren : [];
  const topPanels = topChildren.filter((k) => k?.eType === 'PANEL');

  const missingAnchors = [];
  for (const anchor of requiredAnchors) {
    let matched = false;
    if (anchor.startsWith('block:')) {
      const kind = anchor.slice('block:'.length);
      matched = blockTypes !== null && blockTypes.has(kind);
    } else if (anchor.startsWith('ast:')) {
      const eType = anchor.slice('ast:'.length);
      matched = astRoot !== null && astRoot.eType === eType;
    } else if (anchor.startsWith('top_panel:')) {
      const panelName = anchor.slice('top_panel:'.length);
      matched = topPanels.length === 1 && topPanels[0].name === panelName;
    } else if (anchor.startsWith('top_section:')) {
      const sectionType = anchor.slice('top_section:'.length);
      const matches = topChildren.filter((k) => k?.eType === sectionType);
      matched = matches.length === 1;
    } else if (anchor.startsWith('panel:')) {
      const panelName = anchor.slice('panel:'.length);
      matched = astIndex !== null && astIndex.panels.has(panelName);
    } else if (anchor.startsWith('id:')) {
      const id = anchor.slice('id:'.length);
      matched = astIndex !== null && astIndex.ids.has(id);
    } else if (anchor.startsWith('class:')) {
      const cls = anchor.slice('class:'.length);
      matched = astIndex !== null && astIndex.classes.has(cls);
    } else if (anchor.startsWith('panel_id:')) {
      const spec = anchor.slice('panel_id:'.length);
      matched = astIndex !== null && astIndex.panelIds.has(spec);
    } else {
      if (typeof xmlText === 'string') {
        matched = xmlText.includes(anchor);
      } else if (astIndex !== null) {
        matched = astIndex.strings.has(anchor);
      }
    }

    if (!matched) {
      missingAnchors.push(anchor);
    }
  }

  return {
    ok: parseError === null && missingAnchors.length === 0,
    missingAnchors,
    parseError,
    blockTypes: blockTypes ? [...blockTypes] : [],
    astRoot,
  };
}

/** Load stock_baseline.json from disk; returns null if file does not exist. */
export function loadBaseline(baselinePath = DEFAULT_BASELINE_PATH) {
  if (!fs.existsSync(baselinePath)) return null;
  return JSON.parse(fs.readFileSync(baselinePath, 'utf8'));
}

/** Write stock_baseline.json with stable formatting. */
export function writeBaseline(baselinePath, baseline) {
  fs.mkdirSync(path.dirname(baselinePath), { recursive: true });
  fs.writeFileSync(baselinePath, `${JSON.stringify(baseline, null, 2)}\n`, 'utf8');
}

/**
 * Classify Deadlock stock layout drift into MATCH, DRIFT_COMPATIBLE, NO_BASELINE, or DRIFT_BREAKING.
 *
 * @param {object} [params]
 * @param {Buffer | Uint8Array | null} [params.stockBytes]
 * @param {string | null} [params.stockXmlText]
 * @param {Record<string, any> | null} [params.baseline]
 * @param {string} [params.clientVersion]
 * @param {string} [params.hostPanelName]
 * @param {string[]} [params.scriptNames]
 * @param {Record<string, Buffer | Uint8Array | null> | null} [params.watchedBuffers]
 * @param {((ctx: { stockBytes: Buffer | null; stockXmlText: string | null; hostPanelName: string; scriptNames: string[] }) => unknown) | null} [params.patchSimulator]
 */
export function checkDrift({
  stockBytes = null,
  stockXmlText = null,
  baseline = null,
  clientVersion = 'unknown',
  hostPanelName = baseline?.host_panel_name ?? HOST_PANEL_NAME,
  scriptNames = HOST_SCRIPT_NAMES,
  watchedBuffers = null,
  patchSimulator = null,
} = {}) {
  const stockEntryPath = baseline?.stock_entry_path ?? HOST_LAYOUT_PATH;
  const requiredAnchors = Array.isArray(baseline?.required_anchors)
    ? baseline.required_anchors
    : DEFAULT_HOST_REQUIRED_ANCHORS;

  const hostBuf =
    stockBytes !== null && stockBytes !== undefined
      ? Buffer.isBuffer(stockBytes)
        ? stockBytes
        : Buffer.from(stockBytes)
      : null;

  const stockSha256 =
    hostBuf !== null
      ? sha256Hex(hostBuf)
      : typeof stockXmlText === 'string'
        ? sha256Hex(Buffer.from(stockXmlText, 'utf8'))
        : null;

  const expectedSha256 =
    typeof baseline?.stock_host_layout_sha256 === 'string'
      ? baseline.stock_host_layout_sha256
      : null;

  const baselineClientVersion =
    typeof baseline?.client_version === 'string' ? baseline.client_version : null;
  const clientVersionChanged =
    baselineClientVersion !== null &&
    clientVersion !== 'unknown' &&
    baselineClientVersion !== clientVersion;

  const missingAnchors = [];
  const errors = [];
  let hostAnchorsOk = false;
  let patchSimulationOk = false;

  if (hostBuf === null && typeof stockXmlText !== 'string') {
    missingAnchors.push(`vpk_entry:${stockEntryPath}`);
    errors.push(`Missing stock layout payload for ${stockEntryPath}`);
  } else {
    const anchorCheck = verifyLayoutAnchors({
      buf: hostBuf,
      xmlText: stockXmlText,
      requiredAnchors,
    });
    hostAnchorsOk = anchorCheck.ok;
    if (anchorCheck.parseError) {
      errors.push(`${stockEntryPath}: ${anchorCheck.parseError}`);
    }
    for (const anchor of anchorCheck.missingAnchors) {
      missingAnchors.push(anchor);
    }

    if (typeof patchSimulator === 'function') {
      try {
        patchSimulator({ stockBytes: hostBuf, stockXmlText, hostPanelName, scriptNames });
        patchSimulationOk = true;
      } catch (err) {
        patchSimulationOk = false;
        errors.push(
          `Patch simulation failed for ${stockEntryPath}: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    } else if (hostBuf !== null) {
      try {
        const patched = patchHostLayoutScripts(hostBuf, hostPanelName, scriptNames);
        verifyPatchedHostLayout(patched, hostPanelName, scriptNames);
        patchSimulationOk = true;
      } catch (err) {
        patchSimulationOk = false;
        errors.push(
          `Patch simulation failed for ${stockEntryPath}: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    } else {
      patchSimulationOk = hostAnchorsOk;
    }
  }

  let hostStatus;
  if (!hostAnchorsOk || !patchSimulationOk) {
    hostStatus = 'DRIFT_BREAKING';
  } else if (!baseline || !expectedSha256) {
    hostStatus = 'NO_BASELINE';
  } else if (stockSha256 === expectedSha256) {
    hostStatus = 'MATCH';
  } else {
    hostStatus = 'DRIFT_COMPATIBLE';
  }

  const watchedLayouts = {};
  const changedLayouts = [];
  if (hostStatus === 'DRIFT_COMPATIBLE') {
    changedLayouts.push(stockEntryPath);
  }

  let allWatchedOk = true;
  let allWatchedMatch = true;
  let anyWatchedNoBaseline = false;

  if (watchedBuffers && typeof watchedBuffers === 'object') {
    const baselineWatched = baseline?.watched_layouts ?? {};
    const layoutPaths = new Set([
      ...Object.keys(baselineWatched),
      ...Object.keys(watchedBuffers),
    ]);
    for (const layoutPath of [...layoutPaths].sort()) {
      const rawBuf = Object.prototype.hasOwnProperty.call(watchedBuffers, layoutPath)
        ? watchedBuffers[layoutPath]
        : null;
      const spec = baselineWatched[layoutPath];
      const watchAnchors = Array.isArray(spec?.required_anchors)
        ? spec.required_anchors
        : (DEFAULT_WATCHED_LAYOUT_ANCHORS[layoutPath] ?? ['block:LaCo', 'block:DATA', 'ast:ROOT']);
      const watchExpectedSha = typeof spec?.sha256 === 'string' ? spec.sha256 : null;

      if (rawBuf === null || rawBuf === undefined) {
        allWatchedOk = false;
        allWatchedMatch = false;
        const missingTag = `${layoutPath} -> vpk_entry:${layoutPath}`;
        missingAnchors.push(missingTag);
        errors.push(`Missing watched stock layout in VPK: ${layoutPath}`);
        watchedLayouts[layoutPath] = {
          sha256: null,
          expectedSha256: watchExpectedSha,
          status: 'DRIFT_BREAKING',
          missingAnchors: [`vpk_entry:${layoutPath}`],
          error: `Missing VPK entry ${layoutPath}`,
        };
        continue;
      }

      const buf = Buffer.isBuffer(rawBuf) ? rawBuf : Buffer.from(rawBuf);
      const actualSha = sha256Hex(buf);
      const check = verifyLayoutAnchors({ buf, requiredAnchors: watchAnchors });
      let layoutStatus;
      if (!check.ok) {
        allWatchedOk = false;
        allWatchedMatch = false;
        layoutStatus = 'DRIFT_BREAKING';
        if (check.parseError) {
          errors.push(`${layoutPath}: ${check.parseError}`);
        }
        for (const anchor of check.missingAnchors) {
          missingAnchors.push(`${layoutPath} -> ${anchor}`);
        }
      } else if (!baseline || !watchExpectedSha) {
        allWatchedMatch = false;
        anyWatchedNoBaseline = true;
        layoutStatus = 'NO_BASELINE';
      } else if (actualSha === watchExpectedSha) {
        layoutStatus = 'MATCH';
      } else {
        allWatchedMatch = false;
        layoutStatus = 'DRIFT_COMPATIBLE';
        changedLayouts.push(layoutPath);
      }

      watchedLayouts[layoutPath] = {
        sha256: actualSha,
        expectedSha256: watchExpectedSha,
        status: layoutStatus,
        missingAnchors: check.missingAnchors,
        error: check.parseError,
      };
    }
  }

  const anchorsVerified = hostAnchorsOk && patchSimulationOk && allWatchedOk;

  let status;
  if (!anchorsVerified) {
    status = 'DRIFT_BREAKING';
  } else if (!baseline || !expectedSha256 || anyWatchedNoBaseline) {
    status = 'NO_BASELINE';
  } else if (hostStatus === 'MATCH' && allWatchedMatch) {
    status = 'MATCH';
  } else {
    status = 'DRIFT_COMPATIBLE';
  }

  const exitCode = status === 'DRIFT_BREAKING' ? 2 : 0;

  let message;
  if (status === 'MATCH') {
    message = `MATCH: stock Deadlock layouts match baseline (client ${clientVersion}). All required anchors and host patch simulation verified.`;
  } else if (status === 'DRIFT_COMPATIBLE') {
    message = `DRIFT_COMPATIBLE: Valve updated stock layout(s) [${changedLayouts.join(', ')}] (client ${clientVersion}, baseline ${baselineClientVersion ?? 'unknown'}), but all required anchors and host patch simulation succeeded. Run "npm run rebase-stock" to update panorama/stock_baseline.json.`;
  } else if (status === 'NO_BASELINE') {
    message = `NO_BASELINE: panorama/stock_baseline.json not found (client ${clientVersion}), but all required anchors and host patch simulation succeeded. Run "npm run rebase-stock" to record a baseline.`;
  } else {
    const details = [
      ...(missingAnchors.length > 0 ? [`missing anchors: [${missingAnchors.join(', ')}]`] : []),
      ...errors,
    ].join('; ');
    message = `DRIFT_BREAKING: installed Deadlock layouts are incompatible with Glamour's Panorama hooks (client ${clientVersion}): ${details}`;
  }

  return {
    status,
    exitCode,
    anchorsVerified,
    clientVersion,
    baselineClientVersion,
    clientVersionChanged,
    stockEntryPath,
    stockSha256,
    expectedSha256,
    hostStatus,
    missingAnchors,
    errors,
    patchSimulationOk,
    watchedLayouts,
    changedLayouts,
    message,
  };
}

function readOptionalVpkFile(vpkIndex, entryPath) {
  if (!vpkIndex.entries.has(entryPath)) return null;
  return readVpkFile(vpkIndex, entryPath);
}

/**
 * Run full drift check directly against an indexed Deadlock pak01_dir.vpk.
 *
 * @param {object} params
 * @param {any} params.vpkIndex
 * @param {Record<string, any> | null} [params.baseline]
 * @param {string} [params.clientVersion]
 * @param {string} [params.hostPanelName]
 * @param {string[]} [params.scriptNames]
 */
export function checkVpkDrift({
  vpkIndex,
  baseline = null,
  clientVersion = 'unknown',
  hostPanelName = baseline?.host_panel_name ?? HOST_PANEL_NAME,
  scriptNames = HOST_SCRIPT_NAMES,
}) {
  const stockEntryPath = baseline?.stock_entry_path ?? HOST_LAYOUT_PATH;
  const stockBytes = readOptionalVpkFile(vpkIndex, stockEntryPath);

  const watchedPaths = new Set([
    ...Object.keys(DEFAULT_WATCHED_LAYOUT_ANCHORS),
    ...Object.keys(baseline?.watched_layouts ?? {}),
  ]);
  const watchedBuffers = {};
  for (const layoutPath of [...watchedPaths].sort()) {
    watchedBuffers[layoutPath] = readOptionalVpkFile(vpkIndex, layoutPath);
  }

  return checkDrift({
    stockBytes,
    baseline,
    clientVersion,
    hostPanelName,
    scriptNames,
    watchedBuffers,
  });
}

/**
 * Build a fresh stock_baseline.json object from a verified VPK index.
 *
 * @param {object} params
 * @param {any} params.vpkIndex
 * @param {string} [params.clientVersion]
 * @param {Record<string, any> | null} [params.existingBaseline]
 */
export function createBaselineFromVpk({
  vpkIndex,
  clientVersion = 'unknown',
  existingBaseline = null,
}) {
  const stockEntryPath = existingBaseline?.stock_entry_path ?? HOST_LAYOUT_PATH;
  const hostPanelName = existingBaseline?.host_panel_name ?? HOST_PANEL_NAME;
  const requiredAnchors = Array.isArray(existingBaseline?.required_anchors)
    ? existingBaseline.required_anchors
    : [...DEFAULT_HOST_REQUIRED_ANCHORS];

  const stockBytes = readOptionalVpkFile(vpkIndex, stockEntryPath);
  if (!stockBytes) {
    throw new Error(`Cannot create baseline: missing ${stockEntryPath} in VPK`);
  }

  const watchedPaths = new Set([
    ...Object.keys(DEFAULT_WATCHED_LAYOUT_ANCHORS),
    ...Object.keys(existingBaseline?.watched_layouts ?? {}),
  ]);
  const watchedLayouts = {};
  for (const layoutPath of [...watchedPaths].sort()) {
    const buf = readOptionalVpkFile(vpkIndex, layoutPath);
    if (!buf) {
      throw new Error(`Cannot create baseline: missing watched layout ${layoutPath} in VPK`);
    }
    const existingAnchors = existingBaseline?.watched_layouts?.[layoutPath]?.required_anchors;
    watchedLayouts[layoutPath] = {
      sha256: sha256Hex(buf),
      required_anchors: Array.isArray(existingAnchors)
        ? existingAnchors
        : [...(DEFAULT_WATCHED_LAYOUT_ANCHORS[layoutPath] ?? ['block:LaCo', 'block:DATA', 'ast:ROOT'])],
    };
  }

  return {
    schema_version: 1,
    client_version: String(clientVersion),
    stock_entry_path: stockEntryPath,
    host_panel_name: hostPanelName,
    stock_host_layout_sha256: sha256Hex(stockBytes),
    required_anchors: requiredAnchors,
    watched_layouts: watchedLayouts,
  };
}

/**
 * Locate Deadlock VPK + steam.inf under gameDir and run drift check against baselinePath.
 *
 * @param {object} params
 * @param {string} params.gameDir
 * @param {string} [params.baselinePath]
 */
export function checkGameDirDrift({ gameDir, baselinePath = DEFAULT_BASELINE_PATH }) {
  const citadel = path.join(gameDir, 'game', 'citadel');
  const clientVersion = readClientVersion(gameDir);
  const vpkIndex = readVpkIndex(path.join(citadel, 'pak01_dir.vpk'));
  const baseline = loadBaseline(baselinePath);
  return checkVpkDrift({ vpkIndex, baseline, clientVersion });
}

/** Format a concise multi-line report for CLI logging. */
export function formatDriftReport(result) {
  const lines = [
    `[Glamour drift] ${result.message}`,
    `  host: ${result.stockEntryPath} (${result.hostStatus}) sha256=${result.stockSha256 ?? 'missing'}`,
  ];
  for (const [layoutPath, info] of Object.entries(result.watchedLayouts ?? {})) {
    lines.push(`  watched: ${layoutPath} (${info.status}) sha256=${info.sha256 ?? 'missing'}`);
  }
  if (result.missingAnchors.length > 0) {
    lines.push(`  missing anchors: ${result.missingAnchors.join(', ')}`);
  }
  return lines.join('\n');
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
  const jsonOutput = args.includes('--json');
  const allowMissingGame = args.includes('--allow-missing-game');

  try {
    const baselineArg = argVal('--baseline');
    const baselinePath = baselineArg ? path.resolve(baselineArg) : DEFAULT_BASELINE_PATH;
    const gameDir = findGameDir(argVal('--game'));
    if (!gameDir) {
      const payload = {
        status: 'SKIPPED_NO_GAME',
        exitCode: allowMissingGame ? 0 : 1,
        message: 'Deadlock installation not found (pass --game <DeadlockDir> to specify its path).',
      };
      if (jsonOutput) {
        console.log(JSON.stringify(payload, null, 2));
      } else {
        const log = allowMissingGame ? console.warn : console.error;
        log(`[Glamour drift] ${payload.message}`);
      }
      process.exit(payload.exitCode);
    }

    const result = checkGameDirDrift({ gameDir, baselinePath });
    if (jsonOutput) {
      console.log(JSON.stringify(result, null, 2));
    } else if (result.status === 'DRIFT_BREAKING') {
      console.error(formatDriftReport(result));
    } else if (result.status === 'DRIFT_COMPATIBLE' || result.status === 'NO_BASELINE') {
      console.warn(formatDriftReport(result));
    } else {
      console.log(formatDriftReport(result));
    }
    process.exit(result.exitCode);
  } catch (err) {
    console.error(
      `[Glamour drift] Failed: ${err instanceof Error ? err.message : String(err)}`,
    );
    process.exit(1);
  }
}
