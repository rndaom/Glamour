import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { buildLayoutResource } from '../tools/lib/kv3.mjs';
import { parseVpkBuffer, vpkWrite } from '../tools/lib/vpk.mjs';
import { buildSynclockPanorama } from '../tools/build.mjs';
import {
  DEFAULT_HOST_REQUIRED_ANCHORS,
  DEFAULT_WATCHED_LAYOUT_ANCHORS,
  ESCAPE_MENU_LAYOUT_PATH,
  HOST_LAYOUT_PATH,
  HOST_PANEL_NAME,
  HUD_LAYOUT_PATH,
  TOP_BAR_LAYOUT_PATH,
  TOP_BAR_PLAYER_LAYOUT_PATH,
  checkDrift,
  checkVpkDrift,
  createBaselineFromVpk,
  sha256Hex,
  verifyLayoutAnchors,
} from '../tools/check_drift.mjs';

const TESTS_DIR = path.dirname(fileURLToPath(import.meta.url));
const CHECK_DRIFT_CLI = path.resolve(TESTS_DIR, '../tools/check_drift.mjs');

function attr(name: string, value: string) {
  return {
    eType: 'PANEL_ATTRIBUTE',
    name,
    child: { eType: 'PANEL_ATTRIBUTE_VALUE', name: value },
  };
}

function makeHostLayout({
  panelName = HOST_PANEL_NAME,
  includeStyles = true,
  extraChildren = [] as unknown[],
  existingScript = null as string | null,
} = {}) {
  const rootChildren: unknown[] = [];
  if (includeStyles) {
    rootChildren.push({
      eType: 'STYLES',
      vecChildren: [
        {
          eType: 'INCLUDE',
          child: { eType: 'REFERENCE_COMPILED', name: 'panorama/styles/citadel_base_styles.vcss' },
        },
      ],
    });
  }
  if (existingScript) {
    rootChildren.push({
      eType: 'SCRIPTS',
      child: {
        eType: 'INCLUDE',
        child: { eType: 'REFERENCE_COMPILED', name: existingScript },
      },
    });
  }
  rootChildren.push({
    eType: 'PANEL',
    name: panelName,
    vecChildren: [attr('hittest', 'false'), ...extraChildren],
  });
  return buildLayoutResource('hud_personal_best', {
    eType: 'ROOT',
    vecChildren: rootChildren,
  });
}

function makeEscapeMenuLayout({
  includeSubOptions = true,
  extraButtonText = null as string | null,
} = {}) {
  const subChildren: unknown[] = [
    attr('id', 'SubOptions'),
    {
      eType: 'PANEL',
      name: 'Panel',
      vecChildren: [attr('class', 'FeedbackRow')],
    },
    {
      eType: 'PANEL',
      name: 'Panel',
      vecChildren: [
        attr('class', 'SettingsRow'),
        {
          eType: 'PANEL',
          name: 'Button',
          vecChildren: [
            attr('id', 'settings'),
            attr('class', 'nav_menu_item minor'),
            {
              eType: 'PANEL',
              name: 'Label',
              vecChildren: [attr('class', 'menuButtonLabel'), attr('text', 'Settings')],
            },
          ],
        },
      ],
    },
    {
      eType: 'PANEL',
      name: 'Button',
      vecChildren: [attr('id', 'quit'), attr('class', 'nav_menu_item minor')],
    },
  ];

  if (extraButtonText) {
    subChildren.push({
      eType: 'PANEL',
      name: 'Button',
      vecChildren: [
        attr('id', 'extraButton'),
        {
          eType: 'PANEL',
          name: 'Label',
          vecChildren: [attr('text', extraButtonText)],
        },
      ],
    });
  }

  const menuChildren: unknown[] = [
    { eType: 'PANEL', name: 'Button', child: attr('id', 'changehero') },
    { eType: 'PANEL', name: 'Button', child: attr('id', 'EscapeButton') },
  ];
  if (includeSubOptions) {
    menuChildren.push({
      eType: 'PANEL',
      name: 'Panel',
      vecChildren: subChildren,
    });
  }

  return buildLayoutResource('hud_escape_menu', {
    eType: 'ROOT',
    vecChildren: [
      {
        eType: 'STYLES',
        vecChildren: [
          {
            eType: 'INCLUDE',
            child: { eType: 'REFERENCE_COMPILED', name: 'panorama/styles/hud_escape_menu.vcss' },
          },
        ],
      },
      {
        eType: 'PANEL',
        name: 'CitadelHudEscapeMenu',
        vecChildren: menuChildren,
      },
    ],
  });
}

function makeHudLayout({
  includePersonalBest = true,
  includeEscapeMenu = true,
  includeTopBar = true,
} = {}) {
  const hudChildren: unknown[] = [];
  if (includePersonalBest) {
    hudChildren.push({ eType: 'PANEL', name: HOST_PANEL_NAME });
  }
  if (includeTopBar) {
    hudChildren.push({
      eType: 'PANEL',
      name: 'CitadelHudTopBar',
      vecChildren: [attr('id', 'TopBar'), attr('hittest', 'false')],
    });
  }
  if (includeEscapeMenu) {
    // Matches stock Deadlock KV3 single-child form on CitadelHudEscapeMenu.
    hudChildren.push({
      eType: 'PANEL',
      name: 'CitadelHudEscapeMenu',
      child: attr('id', 'EscapeMenu'),
    });
  }
  return buildLayoutResource('hud', {
    eType: 'ROOT',
    vecChildren: [
      {
        eType: 'STYLES',
        vecChildren: [
          {
            eType: 'INCLUDE',
            child: { eType: 'REFERENCE_COMPILED', name: 'panorama/styles/hud.vcss' },
          },
        ],
      },
      {
        eType: 'PANEL',
        name: 'CitadelHud',
        vecChildren: hudChildren,
      },
    ],
  });
}

function makeTopBarLayout({ includeEnemyTeam = true } = {}) {
  const children: unknown[] = [
    {
      eType: 'PANEL',
      name: 'CitadelHudTopBarTeam',
      child: attr('id', 'TeamFriendly'),
    },
  ];
  if (includeEnemyTeam) {
    children.push({
      eType: 'PANEL',
      name: 'CitadelHudTopBarTeam',
      child: attr('id', 'TeamEnemy'),
    });
  }
  return buildLayoutResource('citadel_hud_top_bar', {
    eType: 'ROOT',
    vecChildren: [
      {
        eType: 'STYLES',
        vecChildren: [
          {
            eType: 'INCLUDE',
            child: { eType: 'REFERENCE_COMPILED', name: 'panorama/styles/citadel_hud_top_bar.vcss' },
          },
        ],
      },
      {
        eType: 'PANEL',
        name: 'CitadelHudTopBar',
        vecChildren: children,
      },
    ],
  });
}

function makeTopBarPlayerLayout({ includeHeroBadge = true } = {}) {
  const children: unknown[] = [
    { eType: 'PANEL', name: 'Label', child: attr('class', 'PlayerName') },
    { eType: 'PANEL', name: 'Label', child: attr('class', 'HeroName') },
  ];
  if (includeHeroBadge) {
    children.push({
      eType: 'PANEL',
      name: 'CitadelHeroBadge',
      child: attr('id', 'HeroBadge'),
    });
  }
  return buildLayoutResource('citadel_hud_top_bar_player', {
    eType: 'ROOT',
    vecChildren: [
      {
        eType: 'STYLES',
        vecChildren: [
          {
            eType: 'INCLUDE',
            child: {
              eType: 'REFERENCE_COMPILED',
              name: 'panorama/styles/citadel_hud_top_bar_player.vcss',
            },
          },
        ],
      },
      {
        eType: 'PANEL',
        name: 'CitadelHudTopBarPlayer',
        vecChildren: children,
      },
    ],
  });
}

function makeBaseline(
  hostBuf: Buffer,
  escBuf: Buffer,
  hudBuf: Buffer,
  clientVersion = '6899',
  topBarBuf = makeTopBarLayout(),
  topBarPlayerBuf = makeTopBarPlayerLayout(),
) {
  return {
    schema_version: 1,
    client_version: clientVersion,
    stock_entry_path: HOST_LAYOUT_PATH,
    host_panel_name: HOST_PANEL_NAME,
    stock_host_layout_sha256: sha256Hex(hostBuf),
    required_anchors: [...DEFAULT_HOST_REQUIRED_ANCHORS],
    watched_layouts: {
      [ESCAPE_MENU_LAYOUT_PATH]: {
        sha256: sha256Hex(escBuf),
        required_anchors: [...DEFAULT_WATCHED_LAYOUT_ANCHORS[ESCAPE_MENU_LAYOUT_PATH]],
      },
      [HUD_LAYOUT_PATH]: {
        sha256: sha256Hex(hudBuf),
        required_anchors: [...DEFAULT_WATCHED_LAYOUT_ANCHORS[HUD_LAYOUT_PATH]],
      },
      [TOP_BAR_LAYOUT_PATH]: {
        sha256: sha256Hex(topBarBuf),
        required_anchors: [...DEFAULT_WATCHED_LAYOUT_ANCHORS[TOP_BAR_LAYOUT_PATH]],
      },
      [TOP_BAR_PLAYER_LAYOUT_PATH]: {
        sha256: sha256Hex(topBarPlayerBuf),
        required_anchors: [...DEFAULT_WATCHED_LAYOUT_ANCHORS[TOP_BAR_PLAYER_LAYOUT_PATH]],
      },
    },
  };
}

function writeSyntheticGameDir(
  rootDir: string,
  {
    clientVersion = '6899',
    hostBuf = makeHostLayout(),
    escBuf = makeEscapeMenuLayout(),
    hudBuf = makeHudLayout(),
    topBarBuf = makeTopBarLayout(),
    topBarPlayerBuf = makeTopBarPlayerLayout(),
  } = {},
) {
  const citadel = path.join(rootDir, 'game', 'citadel');
  fs.mkdirSync(citadel, { recursive: true });
  fs.writeFileSync(path.join(citadel, 'steam.inf'), `ClientVersion=${clientVersion}\n`, 'utf8');
  const vpkBuf = vpkWrite({
    [HOST_LAYOUT_PATH]: hostBuf,
    [ESCAPE_MENU_LAYOUT_PATH]: escBuf,
    [HUD_LAYOUT_PATH]: hudBuf,
    [TOP_BAR_LAYOUT_PATH]: topBarBuf,
    [TOP_BAR_PLAYER_LAYOUT_PATH]: topBarPlayerBuf,
  });
  fs.writeFileSync(path.join(citadel, 'pak01_dir.vpk'), vpkBuf);
  return { citadel, hostBuf, escBuf, hudBuf, topBarBuf, topBarPlayerBuf };
}

describe('Deadlock Panorama stock layout drift detection', () => {
  it('classifies matching host and watched layouts as MATCH', () => {
    const hostBuf = makeHostLayout();
    const escBuf = makeEscapeMenuLayout();
    const hudBuf = makeHudLayout();
    const topBarBuf = makeTopBarLayout();
    const topBarPlayerBuf = makeTopBarPlayerLayout();
    const baseline = makeBaseline(hostBuf, escBuf, hudBuf, '6899', topBarBuf, topBarPlayerBuf);

    const result = checkDrift({
      stockBytes: hostBuf,
      baseline,
      clientVersion: '6899',
      watchedBuffers: {
        [ESCAPE_MENU_LAYOUT_PATH]: escBuf,
        [HUD_LAYOUT_PATH]: hudBuf,
        [TOP_BAR_LAYOUT_PATH]: topBarBuf,
        [TOP_BAR_PLAYER_LAYOUT_PATH]: topBarPlayerBuf,
      },
    });

    expect(result.status).toBe('MATCH');
    expect(result.exitCode).toBe(0);
    expect(result.anchorsVerified).toBe(true);
    expect(result.patchSimulationOk).toBe(true);
    expect(result.missingAnchors).toEqual([]);
    expect(result.changedLayouts).toEqual([]);
    expect(result.clientVersionChanged).toBe(false);

    const sameBytesNewVersion = checkDrift({
      stockBytes: hostBuf,
      baseline,
      clientVersion: '6905',
      watchedBuffers: {
        [ESCAPE_MENU_LAYOUT_PATH]: escBuf,
        [HUD_LAYOUT_PATH]: hudBuf,
        [TOP_BAR_LAYOUT_PATH]: topBarBuf,
        [TOP_BAR_PLAYER_LAYOUT_PATH]: topBarPlayerBuf,
      },
    });
    expect(sameBytesNewVersion.status).toBe('MATCH');
    expect(sameBytesNewVersion.clientVersionChanged).toBe(true);
  });

  it('classifies compatible Valve layout edits as DRIFT_COMPATIBLE with exit 0 and rebase guidance', () => {
    const baseHost = makeHostLayout();
    const baseEsc = makeEscapeMenuLayout();
    const baseHud = makeHudLayout();
    const baseTopBar = makeTopBarLayout();
    const baseTopBarPlayer = makeTopBarPlayerLayout();
    const baseline = makeBaseline(
      baseHost,
      baseEsc,
      baseHud,
      '6899',
      baseTopBar,
      baseTopBarPlayer,
    );

    // Valve adds a label and an existing stock script to hud_personal_best.vxml_c.
    const patchedByValveHost = makeHostLayout({
      existingScript: 'panorama/scripts/hud_personal_best_anim.vjs',
      extraChildren: [{ eType: 'PANEL', name: 'Label', child: attr('text', 'New Patch Text') }],
    });
    const hostDrift = checkDrift({
      stockBytes: patchedByValveHost,
      baseline,
      clientVersion: '6910',
      watchedBuffers: {
        [ESCAPE_MENU_LAYOUT_PATH]: baseEsc,
        [HUD_LAYOUT_PATH]: baseHud,
        [TOP_BAR_LAYOUT_PATH]: baseTopBar,
        [TOP_BAR_PLAYER_LAYOUT_PATH]: baseTopBarPlayer,
      },
    });

    expect(hostDrift.status).toBe('DRIFT_COMPATIBLE');
    expect(hostDrift.exitCode).toBe(0);
    expect(hostDrift.anchorsVerified).toBe(true);
    expect(hostDrift.patchSimulationOk).toBe(true);
    expect(hostDrift.changedLayouts).toEqual([HOST_LAYOUT_PATH]);
    expect(hostDrift.message).toContain('npm run rebase-stock');

    // Valve adds a button to hud_escape_menu.vxml_c while keeping #SubOptions and all hooked anchors.
    const patchedByValveEsc = makeEscapeMenuLayout({ extraButtonText: 'Patch Notes' });
    const escDrift = checkDrift({
      stockBytes: baseHost,
      baseline,
      clientVersion: '6910',
      watchedBuffers: {
        [ESCAPE_MENU_LAYOUT_PATH]: patchedByValveEsc,
        [HUD_LAYOUT_PATH]: baseHud,
        [TOP_BAR_LAYOUT_PATH]: baseTopBar,
        [TOP_BAR_PLAYER_LAYOUT_PATH]: baseTopBarPlayer,
      },
    });

    expect(escDrift.status).toBe('DRIFT_COMPATIBLE');
    expect(escDrift.exitCode).toBe(0);
    expect(escDrift.anchorsVerified).toBe(true);
    expect(escDrift.changedLayouts).toEqual([ESCAPE_MENU_LAYOUT_PATH]);
  });

  it('classifies missing host anchors, corrupt binary, or failed patch simulation as DRIFT_BREAKING (exit 2)', () => {
    const baseHost = makeHostLayout();
    const baseEsc = makeEscapeMenuLayout();
    const baseHud = makeHudLayout();
    const baseline = makeBaseline(baseHost, baseEsc, baseHud);

    const renamedPanel = checkDrift({
      stockBytes: makeHostLayout({ panelName: 'CitadelHudPersonalBestV2' }),
      baseline,
      clientVersion: '7000',
    });
    expect(renamedPanel.status).toBe('DRIFT_BREAKING');
    expect(renamedPanel.exitCode).toBe(2);
    expect(renamedPanel.anchorsVerified).toBe(false);
    expect(renamedPanel.missingAnchors).toContain(`top_panel:${HOST_PANEL_NAME}`);

    const missingStyles = checkDrift({
      stockBytes: makeHostLayout({ includeStyles: false }),
      baseline,
      clientVersion: '7000',
    });
    expect(missingStyles.status).toBe('DRIFT_BREAKING');
    expect(missingStyles.exitCode).toBe(2);
    expect(missingStyles.missingAnchors).toContain('top_section:STYLES');

    const corruptBuf = checkDrift({
      stockBytes: Buffer.from('not a compiled source 2 resource', 'utf8'),
      baseline,
      clientVersion: '7000',
    });
    expect(corruptBuf.status).toBe('DRIFT_BREAKING');
    expect(corruptBuf.exitCode).toBe(2);
    expect(corruptBuf.anchorsVerified).toBe(false);
    expect(corruptBuf.errors.length).toBeGreaterThan(0);

    const failedPatch = checkDrift({
      stockBytes: baseHost,
      baseline,
      clientVersion: '6899',
      patchSimulator: () => {
        throw new Error('simulated KV3 encode failure');
      },
    });
    expect(failedPatch.status).toBe('DRIFT_BREAKING');
    expect(failedPatch.exitCode).toBe(2);
    expect(failedPatch.patchSimulationOk).toBe(false);
    expect(failedPatch.errors.join(' ')).toContain('simulated KV3 encode failure');
  });

  it('classifies broken Escape menu, root HUD, TopBar, or omitted baseline watched layouts as DRIFT_BREAKING (exit 2)', () => {
    const baseHost = makeHostLayout();
    const baseEsc = makeEscapeMenuLayout();
    const baseHud = makeHudLayout();
    const baseTopBar = makeTopBarLayout();
    const baseTopBarPlayer = makeTopBarPlayerLayout();
    const baseline = makeBaseline(
      baseHost,
      baseEsc,
      baseHud,
      '6899',
      baseTopBar,
      baseTopBarPlayer,
    );

    const brokenEsc = checkDrift({
      stockBytes: baseHost,
      baseline,
      clientVersion: '7000',
      watchedBuffers: {
        [ESCAPE_MENU_LAYOUT_PATH]: makeEscapeMenuLayout({ includeSubOptions: false }),
        [HUD_LAYOUT_PATH]: baseHud,
        [TOP_BAR_LAYOUT_PATH]: baseTopBar,
        [TOP_BAR_PLAYER_LAYOUT_PATH]: baseTopBarPlayer,
      },
    });
    expect(brokenEsc.status).toBe('DRIFT_BREAKING');
    expect(brokenEsc.exitCode).toBe(2);
    expect(brokenEsc.anchorsVerified).toBe(false);
    expect(brokenEsc.missingAnchors).toContain(`${ESCAPE_MENU_LAYOUT_PATH} -> id:SubOptions`);

    const unmountedHostInHud = checkDrift({
      stockBytes: baseHost,
      baseline,
      clientVersion: '7000',
      watchedBuffers: {
        [ESCAPE_MENU_LAYOUT_PATH]: baseEsc,
        [HUD_LAYOUT_PATH]: makeHudLayout({ includePersonalBest: false }),
        [TOP_BAR_LAYOUT_PATH]: baseTopBar,
        [TOP_BAR_PLAYER_LAYOUT_PATH]: baseTopBarPlayer,
      },
    });
    expect(unmountedHostInHud.status).toBe('DRIFT_BREAKING');
    expect(unmountedHostInHud.exitCode).toBe(2);
    expect(unmountedHostInHud.missingAnchors).toContain(
      `${HUD_LAYOUT_PATH} -> panel:${HOST_PANEL_NAME}`,
    );

    const brokenTopBarPlayer = checkDrift({
      stockBytes: baseHost,
      baseline,
      clientVersion: '7000',
      watchedBuffers: {
        [ESCAPE_MENU_LAYOUT_PATH]: baseEsc,
        [HUD_LAYOUT_PATH]: baseHud,
        [TOP_BAR_LAYOUT_PATH]: baseTopBar,
        [TOP_BAR_PLAYER_LAYOUT_PATH]: makeTopBarPlayerLayout({ includeHeroBadge: false }),
      },
    });
    expect(brokenTopBarPlayer.status).toBe('DRIFT_BREAKING');
    expect(brokenTopBarPlayer.exitCode).toBe(2);
    expect(brokenTopBarPlayer.missingAnchors).toContain(
      `${TOP_BAR_PLAYER_LAYOUT_PATH} -> id:HeroBadge`,
    );

    // Omitting a baseline-watched layout key from watchedBuffers must NOT silently skip it!
    const omittedWatchedEntry = checkDrift({
      stockBytes: baseHost,
      baseline,
      clientVersion: '7000',
      watchedBuffers: {
        [ESCAPE_MENU_LAYOUT_PATH]: baseEsc,
        [HUD_LAYOUT_PATH]: baseHud,
        [TOP_BAR_LAYOUT_PATH]: baseTopBar,
      },
    });
    expect(omittedWatchedEntry.status).toBe('DRIFT_BREAKING');
    expect(omittedWatchedEntry.exitCode).toBe(2);
    expect(omittedWatchedEntry.missingAnchors).toContain(
      `${TOP_BAR_PLAYER_LAYOUT_PATH} -> vpk_entry:${TOP_BAR_PLAYER_LAYOUT_PATH}`,
    );

    const missingWatchedEntry = checkDrift({
      stockBytes: baseHost,
      baseline,
      clientVersion: '7000',
      watchedBuffers: {
        [ESCAPE_MENU_LAYOUT_PATH]: null,
        [HUD_LAYOUT_PATH]: baseHud,
        [TOP_BAR_LAYOUT_PATH]: baseTopBar,
        [TOP_BAR_PLAYER_LAYOUT_PATH]: baseTopBarPlayer,
      },
    });
    expect(missingWatchedEntry.status).toBe('DRIFT_BREAKING');
    expect(missingWatchedEntry.exitCode).toBe(2);
    expect(missingWatchedEntry.missingAnchors).toContain(
      `${ESCAPE_MENU_LAYOUT_PATH} -> vpk_entry:${ESCAPE_MENU_LAYOUT_PATH}`,
    );
  });

  it('handles missing baseline cleanly while still enforcing anchor verification', () => {
    const validHost = makeHostLayout();
    const validEsc = makeEscapeMenuLayout();
    const validHud = makeHudLayout();

    const noBaseOk = checkDrift({
      stockBytes: validHost,
      baseline: null,
      clientVersion: '6899',
      watchedBuffers: {
        [ESCAPE_MENU_LAYOUT_PATH]: validEsc,
        [HUD_LAYOUT_PATH]: validHud,
      },
    });
    expect(noBaseOk.status).toBe('NO_BASELINE');
    expect(noBaseOk.exitCode).toBe(0);
    expect(noBaseOk.anchorsVerified).toBe(true);
    expect(noBaseOk.message).toContain('npm run rebase-stock');

    const noBaseBroken = checkDrift({
      stockBytes: makeHostLayout({ includeStyles: false }),
      baseline: null,
      clientVersion: '6899',
    });
    expect(noBaseBroken.status).toBe('DRIFT_BREAKING');
    expect(noBaseBroken.exitCode).toBe(2);
    expect(noBaseBroken.anchorsVerified).toBe(false);
    expect(noBaseBroken.missingAnchors).toContain('top_section:STYLES');
  });

  it('verifies structured KV3 AST anchors (including single-child panel_id) and plain XML text anchors', () => {
    const hudBuf = makeHudLayout();
    const okHud = verifyLayoutAnchors({
      buf: hudBuf,
      requiredAnchors: [
        'block:LaCo',
        'block:DATA',
        'ast:ROOT',
        'top_panel:CitadelHud',
        `panel:${HOST_PANEL_NAME}`,
        'panel_id:CitadelHudEscapeMenu#EscapeMenu',
        'panel_id:CitadelHudTopBar#TopBar',
      ],
    });
    expect(okHud.ok).toBe(true);
    expect(okHud.missingAnchors).toEqual([]);

    const textCheck = verifyLayoutAnchors({
      xmlText: '<root><CitadelHudEscapeMenu><Panel id="SubOptions" /></CitadelHudEscapeMenu></root>',
      requiredAnchors: ['CitadelHudEscapeMenu', 'id="SubOptions"', 'MissingHook'],
    });
    expect(textCheck.ok).toBe(false);
    expect(textCheck.missingAnchors).toEqual(['MissingHook']);

    const vpkBuf = vpkWrite({
      [HOST_LAYOUT_PATH]: makeHostLayout(),
      [ESCAPE_MENU_LAYOUT_PATH]: makeEscapeMenuLayout(),
      [HUD_LAYOUT_PATH]: hudBuf,
      [TOP_BAR_LAYOUT_PATH]: makeTopBarLayout(),
      [TOP_BAR_PLAYER_LAYOUT_PATH]: makeTopBarPlayerLayout(),
    });
    const vpkIndex = parseVpkBuffer(vpkBuf, 'memory_dir.vpk');
    const createdBaseline = createBaselineFromVpk({ vpkIndex, clientVersion: '6899' });
    const roundTrip = checkVpkDrift({ vpkIndex, baseline: createdBaseline, clientVersion: '6899' });
    expect(roundTrip.status).toBe('MATCH');
    expect(roundTrip.anchorsVerified).toBe(true);
  });

  it('integrates buildSynclockPanorama manifest emission, rebase-stock, DRIFT_BREAKING abort, and --no-game CI mode', async () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'synclock-drift-test-'));
    try {
      const gameDir = path.join(tmpRoot, 'deadlock');
      const distMatch = path.join(tmpRoot, 'dist-match');
      const baselinePath = path.join(tmpRoot, 'stock_baseline.json');

      const { hostBuf, escBuf, hudBuf, topBarBuf, topBarPlayerBuf } = writeSyntheticGameDir(
        gameDir,
        { clientVersion: '6899' },
      );
      const initialBaseline = makeBaseline(
        hostBuf,
        escBuf,
        hudBuf,
        '6899',
        topBarBuf,
        topBarPlayerBuf,
      );
      fs.writeFileSync(baselinePath, `${JSON.stringify(initialBaseline, null, 2)}\n`, 'utf8');

      // 1. MATCH build
      const matchBuild = await buildSynclockPanorama({
        game: gameDir,
        distDir: distMatch,
        baselinePath,
      });
      const manifest = JSON.parse(fs.readFileSync(matchBuild.manifestOut, 'utf8'));
      expect(manifest.schema_version).toBe(1);
      expect(manifest.client_version).toBe('6899');
      expect(manifest.stock_entry_path).toBe(HOST_LAYOUT_PATH);
      expect(manifest.stock_host_layout_sha256).toBe(initialBaseline.stock_host_layout_sha256);
      expect(manifest.stock_escape_menu_sha256).toBe(sha256Hex(escBuf));
      expect(manifest.bundle_vpk_sha256).toBe(sha256Hex(fs.readFileSync(matchBuild.vpkOut)));
      expect(manifest.drift_status).toBe('MATCH');
      expect(manifest.anchors_verified).toBe(true);

      // 2. DRIFT_COMPATIBLE build + rebase-stock (--update-baseline)
      const compatHost = makeHostLayout({
        extraChildren: [{ eType: 'PANEL', name: 'Label', child: attr('text', 'Patch 6910') }],
      });
      writeSyntheticGameDir(gameDir, {
        clientVersion: '6910',
        hostBuf: compatHost,
        escBuf,
        hudBuf,
        topBarBuf,
        topBarPlayerBuf,
      });

      const distCompat = path.join(tmpRoot, 'dist-compat');
      const compatBuild = await buildSynclockPanorama({
        game: gameDir,
        distDir: distCompat,
        baselinePath,
      });
      expect(compatBuild.manifest.drift_status).toBe('DRIFT_COMPATIBLE');
      expect(compatBuild.manifest.anchors_verified).toBe(true);

      const distRebased = path.join(tmpRoot, 'dist-rebased');
      const rebasedBuild = await buildSynclockPanorama({
        game: gameDir,
        distDir: distRebased,
        baselinePath,
        updateBaseline: true,
      });
      expect(rebasedBuild.baselineUpdated).toBe(true);
      expect(rebasedBuild.manifest.drift_status).toBe('MATCH');
      expect(rebasedBuild.manifest.client_version).toBe('6910');
      const updatedBaseline = JSON.parse(fs.readFileSync(baselinePath, 'utf8'));
      expect(updatedBaseline.client_version).toBe('6910');
      expect(updatedBaseline.stock_host_layout_sha256).toBe(sha256Hex(compatHost));

      // 3. DRIFT_BREAKING aborts build cleanly and refuses to overwrite baseline
      const breakingEsc = makeEscapeMenuLayout({ includeSubOptions: false });
      writeSyntheticGameDir(gameDir, {
        clientVersion: '7000',
        hostBuf: compatHost,
        escBuf: breakingEsc,
        hudBuf,
        topBarBuf,
        topBarPlayerBuf,
      });
      const distBreaking = path.join(tmpRoot, 'dist-breaking');
      let caughtError: (Error & { exitCode?: number }) | null = null;
      try {
        await buildSynclockPanorama({
          game: gameDir,
          distDir: distBreaking,
          baselinePath,
          updateBaseline: true,
        });
      } catch (err) {
        caughtError = err as Error & { exitCode?: number };
      }
      expect(caughtError).not.toBeNull();
      expect(caughtError?.exitCode).toBe(2);
      expect(caughtError?.message).toContain('DRIFT_BREAKING');
      expect(fs.existsSync(path.join(distBreaking, 'manifest.json'))).toBe(false);
      // Baseline remains intact at 6910.
      expect(JSON.parse(fs.readFileSync(baselinePath, 'utf8')).client_version).toBe('6910');

      // 4. CLI exit codes (2 on DRIFT_BREAKING, 0 on MATCH)
      let cliExit = 0;
      try {
        execFileSync(process.execPath, [CHECK_DRIFT_CLI, '--game', gameDir, '--baseline', baselinePath], {
          stdio: 'pipe',
        });
      } catch (err) {
        cliExit = (err as { status?: number }).status ?? 1;
      }
      expect(cliExit).toBe(2);

      // 5. --no-game CI mode works cleanly without Deadlock installed
      const distNoGame = path.join(tmpRoot, 'dist-no-game');
      const noGameBuild = await buildSynclockPanorama({
        noGame: true,
        distDir: distNoGame,
        baselinePath,
      });
      expect(noGameBuild.hostLayoutPatched).toBe(false);
      expect(noGameBuild.manifest.drift_status).toBe('SKIPPED_NO_GAME');
      expect(noGameBuild.manifest.anchors_verified).toBe(false);
      expect(noGameBuild.manifest.stock_host_layout_sha256).toBeNull();
      expect(noGameBuild.manifest.bundle_vpk_sha256).toBe(
        sha256Hex(fs.readFileSync(noGameBuild.vpkOut)),
      );
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });
});
