#!/usr/bin/env node
/**
 * Headless visual QA preview renderer for Synclock's Deadlock Escape-menu Panorama UI.
 *
 * Live-bundles `panorama/src/synclock_ui.ts`, `synclock_bridge.ts`, `convar.ts`, `heroes.ts`,
 * and `protocol.ts`, reads `panorama/styles/synclock_drawer.css` and `synclockDrawerLayoutAst()`
 * live, extracts real hero portraits + SVG icons + fonts from Deadlock's `pak01_dir.vpk`,
 * and renders crisp PNG screenshots at 1920x1080 and 1280x800 via headless Chromium.
 *
 * Usage:
 *   node panorama/tools/preview/render.mjs [--out <dir>] [--game <DeadlockDir>] [--no-game]
 *                                          [--keep-html] [--only <scenarioId>] [--strict]
 */
import { build as esbuild } from 'esbuild';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { synclockDrawerLayoutAst } from '../build.mjs';
import {
  buildDeadlockFontFaces,
  PANORAMA_LAYOUT_SCRIPT,
  translatePanoramaCss,
  translatePanoramaGradient,
} from './css_translate.mjs';
import { extractPreviewAssets, findDeadlockDir } from './vtex.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const PANORAMA_ROOT = path.resolve(HERE, '..', '..');

const RESOLUTIONS = [
  { width: 1920, height: 1080, label: '1920x1080' },
  { width: 1280, height: 800, label: '1280x800' },
];

const BROWSER_CANDIDATES = [
  process.env.CHROME_BIN,
  'chromium',
  'google-chrome-stable',
  'google-chrome',
  'chromium-browser',
].filter(Boolean);

function findHeadlessBrowser() {
  for (const bin of BROWSER_CANDIDATES) {
    try {
      const resolved = execFileSync('which', [bin], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
      if (resolved) return resolved;
    } catch {
      if (fs.existsSync(bin)) return bin;
    }
  }
  throw new Error(
    `No headless Chromium/Chrome binary found (checked: ${BROWSER_CANDIDATES.join(', ')}). Set CHROME_BIN to override.`,
  );
}

/** Compile real TypeScript UI runtime modules into a single importable ESM bundle in cacheDir. */
async function loadRealPanoramaRuntime(cacheDir) {
  fs.mkdirSync(cacheDir, { recursive: true });
  const entrySource = `
    export { SynclockEscapeUi } from ${JSON.stringify(path.join(PANORAMA_ROOT, 'src', 'synclock_ui.ts'))};
    export { SynclockBridge } from ${JSON.stringify(path.join(PANORAMA_ROOT, 'src', 'synclock_bridge.ts'))};
    export { SoundGenDispatcher } from ${JSON.stringify(path.join(PANORAMA_ROOT, 'src', 'convar.ts'))};
    export { HERO_SLUG_TO_DISPLAY_NAME, portraitImageForHero, displayHeroName } from ${JSON.stringify(path.join(PANORAMA_ROOT, 'src', 'heroes.ts'))};
    export { normalizeStateSnapshot } from ${JSON.stringify(path.join(PANORAMA_ROOT, 'src', 'protocol.ts'))};
  `;
  const bundleOut = path.join(cacheDir, 'synclock_preview_runtime.mjs');
  await esbuild({
    stdin: {
      contents: entrySource,
      resolveDir: PANORAMA_ROOT,
      loader: 'ts',
    },
    outfile: bundleOut,
    bundle: true,
    format: 'esm',
    platform: 'node',
    target: 'es2022',
  });
  return import(`${pathToFileURL(bundleOut).href}?t=${Date.now()}`);
}

/** Lightweight Panorama panel DOM implementation matching Source 2 APIs used by SynclockEscapeUi. */
class PreviewPanel {
  constructor(paneltype, id = '', onLoadLayout = null) {
    this.paneltype = paneltype;
    this.id = id;
    this.text = '';
    this.visible = true;
    this.hittest = true;
    this.hittestchildren = true;
    this.acceptsfocus = true;
    this.acceptsinput = false;
    this.maxChars = 0;
    this.style = {};
    this.parent = null;
    this.children = [];
    this.classes = new Set();
    this.events = new Map();
    this.attrs = new Map();
    this.imageSrc = '';
    this.imageScaling = '';
    this.valid = true;
    this._onLoadLayout = onLoadLayout;
  }

  IsValid() {
    return this.valid;
  }
  GetParent() {
    return this.parent;
  }
  GetChildCount() {
    return this.children.length;
  }
  GetChild(index) {
    return this.children[index] ?? null;
  }
  appendChild(child) {
    if (child.parent) {
      child.parent.children = child.parent.children.filter((c) => c !== child);
    }
    child.parent = this;
    this.children.push(child);
    return child;
  }
  FindChildTraverse(id) {
    for (const c of this.children) {
      if (!c.valid) continue;
      if (c.id === id) return c;
      const found = c.FindChildTraverse(id);
      if (found) return found;
    }
    return null;
  }
  FindChildrenWithClassTraverse(cls) {
    const out = [];
    const walk = (n) => {
      for (const c of n.children) {
        if (!c.valid) continue;
        if (c.classes.has(cls)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  BHasClass(cls) {
    return this.classes.has(cls);
  }
  AddClass(cls) {
    for (const token of String(cls || '').split(/\s+/)) {
      if (token) this.classes.add(token);
    }
  }
  RemoveClass(cls) {
    this.classes.delete(cls);
  }
  SetHasClass(cls, on) {
    if (on) this.classes.add(cls);
    else this.classes.delete(cls);
  }
  SetPanelEvent(ev, fn) {
    this.events.set(ev, fn);
  }
  BLoadLayout(layoutPath) {
    return this._onLoadLayout ? this._onLoadLayout(this, layoutPath) : true;
  }
  RemoveAndDeleteChildren() {
    for (const c of this.children) {
      c.valid = false;
      c.parent = null;
    }
    this.children = [];
  }
  DeleteAsync() {
    this.valid = false;
    if (this.parent) {
      this.parent.children = this.parent.children.filter((c) => c !== this);
      this.parent = null;
    }
  }
  MoveChildBefore(child, target) {
    const ci = this.children.indexOf(child);
    const ti = this.children.indexOf(target);
    if (ci < 0 || ti < 0 || ci === ti) return;
    this.children.splice(ci, 1);
    const nextTi = this.children.indexOf(target);
    this.children.splice(nextTi, 0, child);
  }
  GetAttributeString(name, fallback) {
    return this.attrs.has(name) ? this.attrs.get(name) : fallback;
  }
  SetAttributeString(name, value) {
    this.attrs.set(name, String(value));
  }
  SetMaxChars(maxChars) {
    this.maxChars = Number(maxChars) || 0;
  }
  SetURL() {}
  SetImage(src) {
    this.imageSrc = String(src || '');
  }
  SetScaling(mode) {
    this.imageScaling = String(mode || '');
  }
  ScrollToTop() {}
}

/** Instantiate the real compiled XML AST from `tools/build.mjs` into PreviewPanel nodes. */
function buildPanelsFromAst(astNode, parent, onLoadLayout) {
  if (!astNode) return;
  if (astNode.eType === 'ROOT') {
    for (const child of astNode.vecChildren || []) {
      if (child.eType === 'PANEL') {
        buildPanelsFromAst(child, parent, onLoadLayout);
      }
    }
    return;
  }
  if (astNode.eType !== 'PANEL') return;

  const attrs = {};
  const childPanels = [];
  for (const item of astNode.vecChildren || []) {
    if (item.eType === 'PANEL_ATTRIBUTE') {
      attrs[item.name] = item.child?.name ?? '';
    } else if (item.eType === 'PANEL') {
      childPanels.push(item);
    }
  }
  const panel = new PreviewPanel(astNode.name, attrs.id || '', onLoadLayout);
  if (attrs.class) panel.AddClass(attrs.class);
  if (attrs.text !== undefined) panel.text = attrs.text;
  if (attrs.hittest === 'false') panel.hittest = false;
  parent.appendChild(panel);
  for (const cp of childPanels) {
    buildPanelsFromAst(cp, panel, onLoadLayout);
  }
}

function createPreviewPanoramaEnv() {
  const layoutAst = synclockDrawerLayoutAst();
  const onLoadLayout = (host, layoutPath) => {
    if (layoutPath.includes('synclock_drawer.xml')) {
      buildPanelsFromAst(layoutAst, host, onLoadLayout);
      return true;
    }
    return true;
  };

  const hudRoot = new PreviewPanel('CitadelHud', 'Hud', onLoadLayout);
  hudRoot.AddClass('ShowEscapeMenu');
  const hudCore = hudRoot.appendChild(new PreviewPanel('Panel', 'HudCore', onLoadLayout));
  const contextPanel = hudCore.appendChild(
    new PreviewPanel('CitadelHudPersonalBest', 'PersonalBest', onLoadLayout),
  );
  const escapeMenu = hudRoot.appendChild(
    new PreviewPanel('CitadelHudEscapeMenu', 'EscapeMenu', onLoadLayout),
  );
  const subOptions = escapeMenu.appendChild(new PreviewPanel('Panel', 'SubOptions', onLoadLayout));
  const feedbackRow = subOptions.appendChild(new PreviewPanel('Panel', '', onLoadLayout));
  feedbackRow.AddClass('FeedbackRow');
  const settingsRow = subOptions.appendChild(new PreviewPanel('Panel', '', onLoadLayout));
  settingsRow.AddClass('SettingsRow');
  subOptions.appendChild(new PreviewPanel('Button', 'quit', onLoadLayout));

  const htmlTitleHandlers = new Map();
  const scheduled = [];
  let nextId = 1;

  const api = {
    GetContextPanel: () => contextPanel,
    CreatePanel: (panelType, parent, id) => {
      const p = new PreviewPanel(panelType, id || '', onLoadLayout);
      parent.appendChild(p);
      return p;
    },
    Schedule: (delay, cb) => {
      const id = nextId++;
      scheduled.push({ id, delay, cb });
      return id;
    },
    CancelScheduled: () => {},
    DispatchEvent: () => {},
    RegisterEventHandler: (ev, panel, handler) => {
      if (ev === 'HTMLTitle') {
        const list = htmlTitleHandlers.get(panel) || [];
        list.push(handler);
        htmlTitleHandlers.set(panel, list);
      }
    },
    RegisterForUnhandledEvent: () => 0,
    UnregisterForUnhandledEvent: () => {},
    Msg: () => {},
  };

  return {
    api,
    hudRoot,
    contextPanel,
    escapeMenu,
    emitHtmlTitle(panel, title) {
      for (const fn of htmlTitleHandlers.get(panel) || []) {
        fn(panel, title);
      }
    },
  };
}

function escapeHtml(s) {
  return String(s ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function camelToKebab(k) {
  return k.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`);
}

/** Serialize a PreviewPanel subtree to HTML with inline Panorama style bindings preserved. */
function panelToHtml(panel, assets) {
  if (!panel || !panel.valid) return '';
  const tag =
    panel.paneltype === 'Label'
      ? 'span'
      : panel.paneltype === 'Image'
        ? 'img'
        : panel.paneltype === 'TextEntry'
          ? 'input'
          : 'div';
  const attrs = [`data-paneltype="${escapeHtml(panel.paneltype)}"`];
  if (panel.id) attrs.push(`id="${escapeHtml(panel.id)}"`);
  const cls = [...panel.classes].join(' ');
  if (cls) attrs.push(`class="${escapeHtml(cls)}"`);

  const inlineCss = [];
  for (const [k, rawV] of Object.entries(panel.style || {})) {
    if (rawV === undefined || rawV === null || rawV === '') continue;
    const v = translatePanoramaGradient(String(rawV));
    if (k === 'visibility') attrs.push(`data-inline-vis="${escapeHtml(v)}"`);
    else if (k === 'flowChildren') attrs.push(`data-inline-flow="${escapeHtml(v)}"`);
    else if (k === 'horizontalAlign') attrs.push(`data-inline-ha="${escapeHtml(v)}"`);
    else if (k === 'verticalAlign') attrs.push(`data-inline-va="${escapeHtml(v)}"`);
    else if (k === 'ignoreParentFlow' && v === 'true') attrs.push('data-inline-ipf="1"');
    else if (k === 'width' || k === 'height') {
      const fillM = /^fill-parent-flow\(\s*([\d.]+)\s*\)$/i.exec(v);
      if (fillM) {
        inlineCss.push(
          k === 'width' ? `--fill-w: ${fillM[1]}` : `--fill-h: ${fillM[1]}`,
          `flex: ${fillM[1]} 1 0px`,
          k === 'width' ? 'min-width: 0px' : 'min-height: 0px',
        );
      } else if (v === 'fit-children') {
        inlineCss.push(k === 'width' ? '--fit-w: 1' : '--fit-h: 1', `${k}: fit-content`);
      } else {
        if (k === 'width' && v === '100%') inlineCss.push('--pct-w: 100');
        inlineCss.push(`${camelToKebab(k)}: ${v}`);
      }
    } else if (k === 'overflow') {
      if (v === 'noclip') inlineCss.push('overflow: visible');
      else if (v === 'clip') inlineCss.push('overflow: hidden');
      else inlineCss.push(`overflow: ${v}`);
    } else if (k === 'backgroundColor' && v.includes('-gradient(')) {
      inlineCss.push(`background-image: ${v}`);
    } else {
      inlineCss.push(`${camelToKebab(k)}: ${v}`);
    }
  }

  if (tag === 'img') {
    const asset = assets.get(panel.imageSrc);
    const srcUrl = asset ? asset.fileUrl : '';
    attrs.push(`src="${escapeHtml(srcUrl)}"`);
    if (panel.imageScaling === 'stretch-to-cover-preserve-aspect') {
      inlineCss.push('object-fit: cover', 'object-position: center 22%');
    } else {
      inlineCss.push('object-fit: contain');
    }
    if (inlineCss.length) attrs.push(`style="${escapeHtml(inlineCss.join('; '))}"`);
    return `<img ${attrs.join(' ')} />`;
  }

  if (tag === 'input') {
    attrs.push('type="text"', 'readonly');
    if (panel.text) attrs.push(`value="${escapeHtml(panel.text)}"`);
    const placeholderAttr = panel.attrs?.get('placeholder');
    const hasSiblingPlaceholder = Boolean(
      panel.parent?.children?.some((c) => c !== panel && c.classes?.has('SynclockSearchPlaceholder')),
    );
    if (placeholderAttr && !hasSiblingPlaceholder) {
      attrs.push(`placeholder="${escapeHtml(placeholderAttr)}"`);
    }
    inlineCss.push('appearance: none', 'outline: none', 'font-family: "DeadlockSans", "Helvetica Neue", "Arial", sans-serif');
    if (inlineCss.length) attrs.push(`style="${escapeHtml(inlineCss.join('; '))}"`);
    return `<input ${attrs.join(' ')} />`;
  }

  if (inlineCss.length) attrs.push(`style="${escapeHtml(inlineCss.join('; '))}"`);
  const inner =
    tag === 'span'
      ? escapeHtml(panel.text)
      : panel.children.map((c) => panelToHtml(c, assets)).join('');
  return `<${tag} ${attrs.join(' ')}>${inner}</${tag}>`;
}

/** Build the realistic 20-hero snapshot used across all 4 preview scenarios. */
function buildPreviewSnapshot(runtime) {
  const { HERO_SLUG_TO_DISPLAY_NAME, portraitImageForHero, normalizeStateSnapshot } = runtime;

  const rosterSlugs = [
    'atlas',     // Abrams
    'nano',      // Calico
    'chrono',    // Paradox
    'inferno',   // Infernus
    'orion',     // Grey Talon
    'haze',      // Haze
    'gigawatt',  // Seven
    'lash',      // Lash
    'tengu',     // Ivy
    'forge',     // McGinnis
    'synth',     // Pocket
    'familiar',  // Rem
    'bebop',     // Bebop
    'dynamo',    // Dynamo
    'ghost',     // Lady Geist
    'krill',     // Mo & Krill
    'shiv',      // Shiv
    'viscous',   // Viscous
    'wraith',    // Wraith
    'yamato',    // Yamato
  ];

  const modsByHero = {
    atlas: {
      installedMods: [
        {
          id: 'abrams_noir_trench',
          name: 'Noir Detective Trenchcoat',
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          nsfw: false,
          sliceSha256: '1111aaaa',
          sourceKind: 'gamebanana',
        },
        {
          id: 'abrams_hellboy_combo',
          name: 'Crimson Brawler Overhaul',
          hasVisuals: true,
          hasAudio: true,
          safetyOk: true,
          nsfw: false,
          sliceSha256: '1111bbbb',
          sourceKind: 'gamebanana',
        },
        {
          id: 'abrams_ed_edd_eddy_sfx',
          name: 'Ed, Edd n Eddy Full SFX Pack',
          hasVisuals: false,
          hasAudio: true,
          safetyOk: true,
          nsfw: false,
          sliceSha256: '1111cccc',
          sourceKind: 'gamebanana',
        },
      ],
      activeSkinModId: 'abrams_noir_trench',
      activeAudioModId: 'abrams_ed_edd_eddy_sfx',
      shareEnabled: true,
      preferLocal: false,
    },
    nano: {
      installedMods: [
        {
          id: 'calico_swedish',
          name: 'Swedish Calico',
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          nsfw: false,
          sliceSha256: '2222aaaa',
          sourceKind: 'gamebanana',
        },
      ],
      activeSkinModId: 'calico_swedish',
      activeAudioModId: null,
      shareEnabled: true,
      preferLocal: true,
    },
    chrono: {
      installedMods: [
        {
          id: 'paradox_synthwave_sfx',
          name: 'Synthwave Timepiece SFX',
          hasVisuals: false,
          hasAudio: true,
          safetyOk: true,
          nsfw: false,
          sliceSha256: '3333aaaa',
          sourceKind: 'gamebanana',
        },
      ],
      activeSkinModId: null,
      activeAudioModId: 'paradox_synthwave_sfx',
      shareEnabled: true,
      preferLocal: false,
    },
    inferno: {
      installedMods: [
        {
          id: 'inferno_blue_flame',
          name: 'Cobalt Bartender Jacket',
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          nsfw: false,
        },
        {
          id: 'inferno_jazz_sfx',
          name: 'Smoky Jazz Finger Snap SFX',
          hasVisuals: false,
          hasAudio: true,
          safetyOk: true,
          nsfw: false,
        },
      ],
      activeSkinModId: null,
      activeAudioModId: null,
      shareEnabled: false,
      preferLocal: false,
    },
    haze: {
      installedMods: [
        {
          id: 'haze_cyber_phantom',
          name: 'Cyberpunk Phantom',
          hasVisuals: true,
          hasAudio: true,
          safetyOk: true,
          nsfw: false,
        },
      ],
      activeSkinModId: 'haze_cyber_phantom',
      activeAudioModId: 'haze_cyber_phantom',
      shareEnabled: true,
      preferLocal: false,
    },
    gigawatt: {
      installedMods: [
        {
          id: 'seven_tesla_coil',
          name: 'Tesla Coil Overcharge',
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          nsfw: false,
        },
      ],
      activeSkinModId: null,
      activeAudioModId: null,
      shareEnabled: true,
      preferLocal: false,
    },
    lash: {
      installedMods: [
        {
          id: 'lash_golden_brawler',
          name: 'Golden Showman Jacket',
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          nsfw: false,
        },
      ],
      activeSkinModId: 'lash_golden_brawler',
      activeAudioModId: null,
      shareEnabled: true,
      preferLocal: false,
    },
  };

  const localHeroes = rosterSlugs.map((slug) => {
    const cfg = modsByHero[slug] || {
      installedMods: [],
      activeSkinModId: null,
      activeAudioModId: null,
      shareEnabled: true,
      preferLocal: false,
    };
    return {
      slug,
      displayName: HERO_SLUG_TO_DISPLAY_NAME[slug] || slug,
      portraitImage: portraitImageForHero(slug),
      installedMods: cfg.installedMods,
      activeModId: cfg.activeSkinModId || cfg.activeAudioModId,
      activeSkinModId: cfg.activeSkinModId,
      activeAudioModId: cfg.activeAudioModId,
      shareEnabled: cfg.shareEnabled,
      preferLocal: cfg.preferLocal,
    };
  });

  return normalizeStateSnapshot({
    type: 'state_snapshot',
    connected: true,
    soundGen: 1,
    settings: {
      enabled: true,
      hideNsfw: true,
      streamerSfwOnly: false,
      allowStrangerUploads: false,
      vanillaWhenPeerUnmodded: false,
      maxDownloadWaitMs: 3500,
      cacheCapMb: 2048,
      perHeroShare: {
        atlas: true,
        nano: true,
        chrono: true,
        inferno: false,
        haze: true,
        gigawatt: true,
        lash: true,
      },
      perHeroPreferLocal: {
        atlas: false,
        nano: true,
        chrono: false,
        inferno: false,
        haze: false,
        gigawatt: false,
        lash: false,
      },
    },
    localHeroes,
    globalPacks: [
      {
        packId: 'pack:ed44',
        name: 'Ed, Edd n Eddy Full SFX Pack',
        heroCount: 44,
        activeHeroCount: 44,
        activeSkinCount: 0,
        activeAudioCount: 44,
        hasVisuals: false,
        hasAudio: true,
        safetyOk: true,
        unsafeHeroCount: 0,
        nsfw: false,
        sourceKind: 'library',
      },
      {
        packId: 'pack:overhaul18',
        name: 'Noir Cell-Shaded Hero Pack',
        heroCount: 18,
        visualHeroCount: 18,
        audioHeroCount: 12,
        activeHeroCount: 15,
        activeSkinCount: 15,
        activeAudioCount: 12,
        hasVisuals: true,
        hasAudio: true,
        safetyOk: true,
        unsafeHeroCount: 0,
        nsfw: false,
        sourceKind: 'addons',
      },
      {
        packId: 'pack:lowtex38',
        name: 'Low Detail Hero Textures',
        heroCount: 38,
        activeHeroCount: 0,
        activeSkinCount: 0,
        activeAudioCount: 0,
        hasVisuals: true,
        hasAudio: false,
        safetyOk: false,
        unsafeHeroCount: 1,
        nsfw: false,
        sourceKind: 'addons',
      },
    ],
    matchState: {
      inMatch: true,
      matchId: '48291034',
      localHeroSlug: 'atlas',
      peers: [
        {
          peerId: 'peer_kestrel',
          heroSlug: 'nano',
          playerName: 'Kestrel',
          modName: 'Swedish Calico (GameBanana)',
          sliceSha256: 'a1b2c3d4e5f60001',
          status: 'Loaded',
          hidden: false,
          muted: false,
          trusted: true,
          nsfw: false,
          missedWindow: false,
        },
        {
          peerId: 'peer_mothman',
          heroSlug: 'chrono',
          playerName: 'MothmanTV',
          modName: 'Cyberpunk Chrono Custom v2',
          sliceSha256: 'a1b2c3d4e5f60002',
          status: 'Blocked: Unverified Upload',
          hidden: false,
          muted: false,
          trusted: false,
          nsfw: false,
          missedWindow: false,
        },
        {
          peerId: 'peer_vex99',
          heroSlug: 'inferno',
          playerName: 'Vex_99',
          modName: 'Neon Inferno Flame Pack',
          sliceSha256: 'a1b2c3d4e5f60003',
          status: 'Hidden',
          hidden: true,
          muted: true,
          trusted: false,
          nsfw: false,
          missedWindow: true,
        },
      ],
    },
  });
}

const SCENARIOS = [
  {
    id: '01_my_mods_grid',
    title: 'My Mods — Hero Portrait Grid (All Heroes)',
    apply(ui) {
      ui.selectTab('solo');
      ui.selectHeroDetail(null);
      ui.setHeroFilter('all');
    },
  },
  {
    id: '01b_global_packs',
    title: 'My Mods — Universal Global Packs',
    apply(ui) {
      ui.selectTab('solo');
      ui.selectHeroDetail(null);
      ui.setHeroFilter('global');
    },
  },
  {
    id: '02_hero_detail_abrams',
    title: 'My Mods — Abrams Detail Picker (with Apply Skin Now)',
    snapshotPatch: (snap) => ({
      ...snap,
      matchState: {
        ...snap.matchState,
        inMatch: false,
        currentMap: 'dl_hideout',
        canQuickReloadSkin: true,
        pendingSkinReload: true,
      },
    }),
    apply(ui) {
      ui.selectTab('solo');
      ui.selectHeroDetail('atlas');
    },
  },
  {
    id: '02b_hero_detail_local_only_direct',
    title: 'My Mods — LOCAL ONLY Detail Rows, Direct Mount Banner & Active Sync Progress',
    resolutions: [{ width: 1280, height: 800, label: '1280x800' }],
    snapshotPatch: (snap) => ({
      ...snap,
      mountMode: 'direct',
      syncProgress: {
        active: true,
        completed: 2,
        total: 5,
        label: 'Synced 2/5 (Noir Detective Trenchcoat)',
      },
      localHeroes: snap.localHeroes.map((h) =>
        h.slug !== 'atlas'
          ? h
          : {
              ...h,
              installedMods: [
                ...h.installedMods,
                {
                  id: 'abrams_4k_vram',
                  name: '4K Ultra PBR Coat',
                  hasVisuals: true,
                  hasAudio: false,
                  safetyOk: false,
                  skinSafetyOk: false,
                  audioSafetyOk: true,
                  localOnly: true,
                  corrupt: false,
                  sliceByteSize: 18 * 1024 * 1024,
                  safetyReason: 'estimated hero texture VRAM 280 MiB exceeds 256 MiB cap',
                  nsfw: false,
                },
                {
                  id: 'abrams_giant_bundle',
                  name: 'Full Cinema Asset Bundle',
                  hasVisuals: true,
                  hasAudio: false,
                  safetyOk: false,
                  skinSafetyOk: false,
                  audioSafetyOk: true,
                  localOnly: true,
                  corrupt: false,
                  sliceByteSize: 180_000_000,
                  safetyReason: 'bundle size 180000000 bytes exceeds 167772160 byte limit',
                  nsfw: false,
                },
              ],
            },
      ),
      matchState: {
        ...snap.matchState,
        inMatch: false,
        currentMap: 'dl_hideout',
        canQuickReloadSkin: true,
        pendingSkinReload: true,
      },
    }),
    apply(ui) {
      ui.selectTab('solo');
      ui.selectHeroDetail('atlas');
    },
  },
  {
    id: '02c_hero_detail_sharing',
    title: 'My Mods — Hero Detail Scrolled to Match Sharing Toggles',
    resolutions: [{ width: 1280, height: 800, label: '1280x800' }],
    scrollBodiesTop: 200,
    apply(ui) {
      ui.selectTab('solo');
      ui.selectHeroDetail('atlas');
    },
  },
  {
    id: '03_this_match',
    title: 'This Match — Live Peers & Reconnect Banner',
    apply(ui) {
      ui.selectTab('match');
    },
  },
  {
    id: '03b_this_match_streamer_sfw',
    title: 'This Match — Streamer SFW Block & Non-Reloadable Blocked Filtering',
    resolutions: [{ width: 1280, height: 800, label: '1280x800' }],
    snapshotPatch: (snap) => ({
      ...snap,
      settings: {
        ...snap.settings,
        streamerSfwOnly: true,
      },
      matchState: {
        ...snap.matchState,
        peers: [
          ...snap.matchState.peers.slice(0, 2),
          {
            peerId: 'peer_streamer_blk',
            heroSlug: 'haze',
            playerName: 'ShadowStep',
            modName: 'Unverified Custom Haze',
            sliceSha256: 'a1b2c3d4e5f60004',
            status: 'Blocked: Streamer SFW',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: true,
          },
        ],
      },
    }),
    apply(ui) {
      ui.selectTab('match');
    },
  },
  {
    id: '04_settings',
    title: 'Settings — Safety & Match Behavior',
    apply(ui) {
      ui.selectTab('settings');
    },
  },
  {
    id: '04b_settings_scrolled',
    title: 'Settings — Scrolled to Match Behavior',
    scrollBodiesTop: 320,
    apply(ui) {
      ui.selectTab('settings');
    },
  },
  {
    id: '04c_settings_master_off',
    title: 'Settings — SynclockMasterOff Dimmed State',
    resolutions: [{ width: 1280, height: 800, label: '1280x800' }],
    snapshotPatch: (snap) => ({
      ...snap,
      settings: {
        ...snap.settings,
        enabled: false,
      },
    }),
    apply(ui) {
      ui.selectTab('settings');
    },
  },
  {
    id: '05_offline_banner',
    title: 'Offline Banner — 1280x800 Vertical Budget Stress Check',
    offline: true,
    resolutions: [{ width: 1280, height: 800, label: '1280x800' }],
    apply(ui) {
      ui.selectTab('solo');
      ui.selectHeroDetail(null);
      ui.setHeroFilter('all');
    },
  },
];

function renderScenarioDom(runtime, snapshot, scenario, assets) {
  const env = createPreviewPanoramaEnv();
  const convar = new runtime.SoundGenDispatcher(() => {});
  const bridge = new runtime.SynclockBridge({ api: env.api });
  const ui = new runtime.SynclockEscapeUi({
    api: env.api,
    rootPanel: env.contextPanel,
    bridge,
    convar,
  });

  bridge.start(env.hudRoot);
  ui.start();

  const htmlPanel = env.hudRoot.FindChildTraverse('SynclockBridgeHtml');
  const scenarioSnap = scenario.snapshotPatch ? scenario.snapshotPatch(snapshot) : snapshot;
  env.emitHtmlTitle(htmlPanel, 'SYNCLOCK_READY:1');
  if (scenario.offline) {
    env.emitHtmlTitle(
      htmlPanel,
      'SYNCLOCK_STATUS:2:{"wsConnected":false,"transport":"offline","error":"Connection refused"}',
    );
    env.emitHtmlTitle(
      htmlPanel,
      `SYNCLOCK:1:3:${JSON.stringify({ ...scenarioSnap, connected: false })}`,
    );
  } else {
    env.emitHtmlTitle(
      htmlPanel,
      'SYNCLOCK_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}',
    );
    env.emitHtmlTitle(htmlPanel, `SYNCLOCK:1:3:${JSON.stringify(scenarioSnap)}`);
  }

  ui.open();
  scenario.apply(ui);

  const host = env.escapeMenu.FindChildTraverse('SynclockHost');
  const html = panelToHtml(host, assets);
  ui.stop();
  bridge.stop();
  return html;
}

function buildHtmlDocument({
  width,
  height,
  hostHtml,
  translatedCss,
  fontFacesCss,
  backdropPath,
  scrollBodiesTop = 0,
}) {
  const bgLayer = backdropPath
    ? `background-image: linear-gradient(125deg, rgba(16, 19, 14, 0.45) 0%, rgba(12, 14, 11, 0.72) 100%), url("file://${backdropPath}"); background-size: cover; background-position: center;`
    : 'background: radial-gradient(circle at 72% 35%, #2f3528 0%, #171a13 55%, #0c0e0a 100%);';

  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<style>
${fontFacesCss}
@property --vis { syntax: "*"; inherits: false; }
@property --flow { syntax: "*"; inherits: false; }
@property --ha { syntax: "*"; inherits: false; }
@property --va { syntax: "*"; inherits: false; }
@property --ipf { syntax: "*"; inherits: false; }
@property --fill-w { syntax: "*"; inherits: false; }
@property --fill-h { syntax: "*"; inherits: false; }
@property --fit-w { syntax: "*"; inherits: false; }
@property --fit-h { syntax: "*"; inherits: false; }
@property --pct-w { syntax: "*"; inherits: false; }
@property --text-shrink { syntax: "*"; inherits: false; }

* { box-sizing: border-box; }
html, body {
  margin: 0;
  padding: 0;
  width: ${width}px;
  height: ${height}px;
  overflow: hidden;
  background-color: #0e100c;
  color: #FFEFD7;
  -webkit-font-smoothing: antialiased;
}
span { display: block; line-height: 1.2; }
img { display: block; }

/* Simulated Deadlock in-game Escape Menu scene behind #SynclockHost */
#DeadlockScene {
  position: absolute;
  inset: 0;
  ${bgLayer}
}
#DeadlockScene::after {
  content: "";
  position: absolute;
  inset: 0;
  backdrop-filter: blur(11px) brightness(0.55);
}
#FakeEscLeft {
  position: absolute;
  left: 56px;
  bottom: 94px;
  display: flex;
  flex-direction: column;
  gap: 14px;
  opacity: 0.42;
  font-family: "DeadlockOracle", "Impact", sans-serif;
  text-transform: uppercase;
  letter-spacing: 2px;
  color: #FFEFD7;
  z-index: 1;
}
#FakeEscLeft .major { font-size: 46px; line-height: 1; }
#FakeEscLeft .minor { font-size: 26px; line-height: 1.1; color: #FFEFD7BB; }
#FakeEscLeft .activeItem { color: #D4B475; }
#FakeTopBar {
  position: absolute;
  top: 16px;
  left: 50%;
  transform: translateX(-50%);
  display: flex;
  align-items: center;
  gap: 18px;
  padding: 6px 24px;
  border-radius: 3px;
  background: rgba(14, 16, 12, 0.58);
  border: 1px solid rgba(212, 180, 117, 0.22);
  font-family: "DeadlockBlock", sans-serif;
  font-size: 13px;
  letter-spacing: 2px;
  color: rgba(255, 239, 215, 0.65);
  z-index: 1;
}
#FakeSocialRight {
  position: absolute;
  top: 0;
  right: 0;
  width: 340px;
  height: 100%;
  background: linear-gradient(to left, rgba(4, 4, 2, 0.85), rgba(4, 4, 2, 0.05));
  padding: 28px 24px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  z-index: 1;
}
#FakeSocialRight .hdr {
  font-family: "DeadlockBlock", sans-serif;
  font-size: 13px;
  letter-spacing: 2px;
  text-transform: uppercase;
  color: rgba(255, 239, 215, 0.55);
  border-bottom: 1px solid rgba(255, 239, 215, 0.12);
  padding-bottom: 8px;
}
#FakeSocialRight .row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 10px;
  background: rgba(24, 23, 22, 0.55);
  border-radius: 2px;
  font-family: "DeadlockSans", sans-serif;
  font-size: 12px;
  color: rgba(255, 239, 215, 0.58);
}
#FakeSocialRight .dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: #4DC280;
}

/* Panorama host overlay container */
#EscapeMenu {
  position: absolute;
  inset: 0;
  z-index: 10;
}
.SynclockOverlayRoot {
  width: 100%;
  height: 100%;
}

/* Subtle Panorama-style scrollbar inside #SynclockBodies */
#SynclockBodies::-webkit-scrollbar {
  width: 6px;
}
#SynclockBodies::-webkit-scrollbar-track {
  background: rgba(14, 16, 12, 0.45);
}
#SynclockBodies::-webkit-scrollbar-thumb {
  background: rgba(212, 180, 117, 0.35);
  border-radius: 2px;
}

/* Live translated synclock_drawer.css */
${translatedCss}
</style>
</head>
<body${scrollBodiesTop > 0 ? ` data-scroll-bodies-top="${scrollBodiesTop}"` : ''}>
  <div id="DeadlockScene"></div>
  <div id="FakeTopBar"><span>14:32</span><span>AMBER HAND 48.2K</span><span>SAPPHIRE FLAME 46.9K</span></div>
  <div id="FakeEscLeft">
    <div class="major">RESUME</div>
    <div class="minor activeItem">SYNCLOCK</div>
    <div class="minor">SETTINGS</div>
    <div class="minor">DISCONNECT</div>
    <div class="minor">QUIT</div>
  </div>
  <div id="FakeSocialRight">
    <div class="hdr">PLAYERS IN MATCH</div>
    <div class="row"><div class="dot"></div><span>Kestrel — Calico</span></div>
    <div class="row"><div class="dot"></div><span>MothmanTV — Paradox</span></div>
    <div class="row"><div class="dot"></div><span>Vex_99 — Infernus</span></div>
  </div>
  <div id="EscapeMenu" class="ShowEscapeMenu">${hostHtml}</div>
  <script id="__qa_metrics" type="application/json">{}</script>
  <script>${PANORAMA_LAYOUT_SCRIPT}</script>
</body>
</html>`;
}

function renderWithChromium(browserBin, htmlPath, outPng, width, height) {
  const baseArgs = [
    '--headless',
    '--no-sandbox',
    '--disable-gpu',
    '--disable-dev-shm-usage',
    '--force-device-scale-factor=1',
    `--window-size=${width},${height}`,
    '--run-all-compositor-stages-before-draw',
    '--virtual-time-budget=3000',
  ];

  execFileSync(
    browserBin,
    [...baseArgs, `--screenshot=${outPng}`, `file://${htmlPath}`],
    { stdio: ['ignore', 'ignore', 'pipe'] },
  );

  let metrics = null;
  try {
    const dom = execFileSync(
      browserBin,
      [...baseArgs, '--dump-dom', `file://${htmlPath}`],
      { encoding: 'utf8', maxBuffer: 8 * 1024 * 1024, stdio: ['ignore', 'pipe', 'ignore'] },
    );
    const m = /<script id="__qa_metrics" type="application\/json">([\s\S]*?)<\/script>/.exec(dom);
    if (m && m[1]) {
      metrics = JSON.parse(m[1]);
    }
  } catch {
    // metrics capture is advisory
  }
  return metrics;
}

function parseCliArgs(argv) {
  const getVal = (flag) => {
    const i = argv.indexOf(flag);
    if (i < 0) return undefined;
    const next = argv[i + 1];
    if (next === undefined || next.startsWith('--')) {
      throw new Error(`Flag ${flag} requires a value`);
    }
    return next;
  };
  return {
    outDir: path.resolve(getVal('--out') || path.join(HERE, 'out')),
    gameArg: getVal('--game'),
    noGame: argv.includes('--no-game'),
    keepHtml: argv.includes('--keep-html'),
    strict: argv.includes('--strict'),
    only: getVal('--only') || null,
  };
}

async function main() {
  const opts = parseCliArgs(process.argv.slice(2));
  const browserBin = findHeadlessBrowser();
  const cacheDir = path.join(os.tmpdir(), 'synclock-panorama-preview');
  fs.mkdirSync(opts.outDir, { recursive: true });
  fs.mkdirSync(cacheDir, { recursive: true });

  const runtime = await loadRealPanoramaRuntime(cacheDir);
  const snapshot = buildPreviewSnapshot(runtime);

  const gameDir = opts.noGame ? null : findDeadlockDir(opts.gameArg);
  const portraitSpecs = snapshot.localHeroes.map((h) => ({
    slug: h.slug,
    displayName: h.displayName,
    s2rUri: h.portraitImage || runtime.portraitImageForHero(h.slug),
  }));
  const iconUris = ['s2r://panorama/images/icons/icon_x.vsvg'];

  const { assets, stats } = extractPreviewAssets({
    gameDir,
    cacheDir,
    portraitSpecs,
    iconUris,
  });

  const rawCss = fs.readFileSync(path.join(PANORAMA_ROOT, 'styles', 'synclock_drawer.css'), 'utf8');
  const translatedCss = translatePanoramaCss(rawCss, assets);
  const fontFacesCss = buildDeadlockFontFaces(stats.fontsDir);

  console.log(
    `[preview] browser=${browserBin} gameDir=${stats.gameDir || 'none'} portraits=${stats.vpkExtracted} real VPK + ${stats.fallbacks} fallback fonts=${stats.fontsDir ? 'Deadlock real' : 'system fallback'}`,
  );

  const htmlDir = opts.keepHtml ? path.join(opts.outDir, 'html') : path.join(cacheDir, 'html');
  fs.mkdirSync(htmlDir, { recursive: true });

  const selectedScenarios = opts.only
    ? SCENARIOS.filter((s) => s.id.includes(opts.only))
    : SCENARIOS;

  const report = [];
  const hardFailures = [];
  const strictFailures = [];
  for (const scenario of selectedScenarios) {
    const hostHtml = renderScenarioDom(runtime, snapshot, scenario, assets);
    const resList = scenario.resolutions || RESOLUTIONS;
    for (const res of resList) {
      const fileBase = `${scenario.id}_${res.label}`;
      const htmlPath = path.join(htmlDir, `${fileBase}.html`);
      const pngPath = path.join(opts.outDir, `${fileBase}.png`);
      const doc = buildHtmlDocument({
        width: res.width,
        height: res.height,
        hostHtml,
        translatedCss,
        fontFacesCss,
        backdropPath: stats.backdropPath,
        scrollBodiesTop: scenario.scrollBodiesTop || 0,
      });
      fs.writeFileSync(htmlPath, doc, 'utf8');
      const metrics = renderWithChromium(browserBin, htmlPath, pngPath, res.width, res.height);
      report.push({ scenario: scenario.id, resolution: res.label, pngPath, metrics });

      const d = metrics?.drawer;
      const b = metrics?.bodies;
      const flags = [];
      if (d && d.bottomOverflowPx > 0) {
        flags.push(`BOTTOM_CLIP:+${d.bottomOverflowPx}px`);
        hardFailures.push(`${fileBase}: BOTTOM_CLIP +${d.bottomOverflowPx}px`);
      } else if (d && d.bottomWithCorner > res.height) {
        flags.push(`CORNER_CLIP:+${d.bottomWithCorner - res.height}px`);
        hardFailures.push(`${fileBase}: CORNER_CLIP +${d.bottomWithCorner - res.height}px`);
      }
      if (d && d.rightOverflowPx > 0) {
        flags.push(`RIGHT_CLIP:+${d.rightOverflowPx}px`);
        hardFailures.push(`${fileBase}: RIGHT_CLIP +${d.rightOverflowPx}px`);
      }
      if (b && b.overflowY > 0) flags.push(`scrollY:+${b.overflowY}px`);
      if (metrics?.clippedTexts?.length) {
        flags.push(`clippedText:${metrics.clippedTexts.length}`);
        hardFailures.push(
          `${fileBase}: ${metrics.clippedTexts.length} clipped text(s): ${metrics.clippedTexts.map((c) => `${c.id}="${c.text}"`).join(', ')}`,
        );
      }
      if (metrics?.crampedButtons?.length) {
        flags.push(`crampedBtn:${metrics.crampedButtons.length}`);
        strictFailures.push(`${fileBase}: ${metrics.crampedButtons.length} cramped button(s)`);
      }
      if (metrics?.tightSiblingGaps?.length) {
        flags.push(`tightGap:${metrics.tightSiblingGaps.length}`);
        strictFailures.push(`${fileBase}: ${metrics.tightSiblingGaps.length} tight sibling gap(s)`);
      }
      if (metrics?.shrunkLabels?.length) flags.push(`shrunkLbl:${metrics.shrunkLabels.length}`);

      console.log(
        `  wrote ${pngPath}  drawer=${d ? `${d.width}x${d.height}@(${d.left},${d.top})..y=${d.bottom}` : 'n/a'}  ${flags.length ? `[${flags.join(', ')}]` : '[clean]'}`,
      );
      if (metrics?.clippedTexts?.length) {
        console.log('    clippedTexts:', JSON.stringify(metrics.clippedTexts));
      }
      if (metrics?.crampedButtons?.length) {
        console.log('    crampedButtons:', JSON.stringify(metrics.crampedButtons));
      }
      if (metrics?.tightSiblingGaps?.length) {
        console.log('    tightSiblingGaps:', JSON.stringify(metrics.tightSiblingGaps));
      }
      if (metrics?.shrunkLabels?.length) {
        console.log('    shrunkLabels:', JSON.stringify(metrics.shrunkLabels));
      }
    }
  }

  if (opts.keepHtml) {
    fs.writeFileSync(path.join(opts.outDir, 'qa_metrics.json'), `${JSON.stringify(report, null, 2)}\n`, 'utf8');
  }

  const failures = opts.strict ? [...hardFailures, ...strictFailures] : hardFailures;
  if (failures.length > 0) {
    console.error(`[preview] QA regression(s) detected:\n  - ${failures.join('\n  - ')}`);
    process.exit(1);
  }
}

main().catch((err) => {
  console.error(`[preview] failed: ${err.stack || err.message}`);
  process.exit(1);
});
