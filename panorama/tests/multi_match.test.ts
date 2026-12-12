import { afterEach, describe, expect, it } from 'vitest';
import { bootstrapGlamour } from '../src/index';
import type { GlamourSettings } from '../src/protocol';
import { MockPanel, type MockPanoramaEnv, createMockPanoramaEnv } from './mock_panorama';

function addTopBarPlayer(
  team: MockPanel,
  opts: { heroId: number; playerName: string; isLocal?: boolean },
): MockPanel {
  const player = team.appendChild(new MockPanel('CitadelHudTopBarPlayer'));
  if (opts.isLocal) player.AddClass('LocalPlayer');

  const badge = player.appendChild(new MockPanel('CitadelHeroImage', 'HeroBadge'));
  badge.heroid = opts.heroId;

  const pName = player.appendChild(new MockPanel('Label'));
  pName.AddClass('PlayerName');
  pName.text = opts.playerName;
  return player;
}

function extractSentCommands(htmlPanel: MockPanel): Array<Record<string, unknown>> {
  const cmds: Array<Record<string, unknown>> = [];
  for (const url of htmlPanel.urls) {
    const match = /cmd=([^&]+)/.exec(url);
    if (match) {
      cmds.push(JSON.parse(decodeURIComponent(match[1])));
    }
  }
  return cmds;
}

function extractCommandsOfType(
  htmlPanel: MockPanel,
  cmdName: string,
): Array<Record<string, unknown>> {
  return extractSentCommands(htmlPanel).filter((c) => c.cmd === cmdName);
}

function runScheduledByDelay(env: MockPanoramaEnv, delay: number): number {
  let ran = 0;
  for (let i = 0; i < env.scheduled.length; ) {
    const job = env.scheduled[i];
    if (job.delay === delay) {
      env.scheduled.splice(i, 1);
      if (!job.cancelled) {
        ran += 1;
        job.cb();
      }
    } else {
      i += 1;
    }
  }
  return ran;
}

function activeTimerCountForDelay(env: MockPanoramaEnv, delay: number): number {
  return env.scheduled.filter((job) => !job.cancelled && job.delay === delay).length;
}

function makeMatchSnapshot(opts: {
  inMatch: boolean;
  matchId: string | null;
  soundGen?: number;
  settings?: Partial<GlamourSettings>;
}) {
  return {
    type: 'state_snapshot',
    connected: true,
    soundGen: opts.soundGen ?? 0,
    settings: {
      enabled: true,
      hideNsfw: true,
      streamerSfwOnly: false,
      allowStrangerUploads: false,
      vanillaWhenPeerUnmodded: false,
      maxDownloadWaitMs: 3500,
      cacheCapMb: 2048,
      perHeroShare: {},
      perHeroPreferLocal: {},
      ...(opts.settings ?? {}),
    },
    localHeroes: [
      {
        slug: 'atlas',
        heroId: 6,
        displayName: 'Abrams',
        installedMods: [],
        activeModId: null,
        activeSkinModId: null,
        activeAudioModId: null,
        shareEnabled: true,
        preferLocal: false,
      },
      {
        slug: 'nano',
        heroId: 16,
        displayName: 'Calico',
        installedMods: [],
        activeModId: null,
        activeSkinModId: null,
        activeAudioModId: null,
        shareEnabled: true,
        preferLocal: false,
      },
    ],
    globalPacks: [],
    matchState: {
      inMatch: opts.inMatch,
      matchId: opts.matchId,
      localHeroSlug: 'atlas',
      currentMap: opts.inMatch ? 'street_test' : 'dl_hideout',
      canQuickReloadSkin: !opts.inMatch,
      pendingSkinReload: false,
      peers: [],
    },
    heroIdMap: {
      '6': 'atlas',
      '16': 'nano',
    },
  };
}

function makeLarge60KiBSnapshot(
  rev: number,
  settings: Partial<GlamourSettings>,
  inMatch = true,
) {
  const localHeroes = Array.from({ length: 46 }, (_, i) => {
    const slug = i === 0 ? 'atlas' : i === 1 ? 'nano' : `hero_${i}`;
    const displayName = i === 0 ? 'Abrams' : i === 1 ? 'Calico' : `Hero ${i}`;
    return {
      slug,
      heroId: i + 1,
      displayName,
      portraitImage: `s2r://panorama/images/heroes/${slug}_card_psd.vtex`,
      installedMods: [
        {
          id: `${slug}:skin_${i}`,
          name: `${displayName} Custom Skin Pack ${'X'.repeat(80)}`,
          sliceSha256: `${String(i).padStart(2, '0')}${'a'.repeat(62)}`,
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          nsfw: false,
          sourceKind: 'library',
          packId: `pack:${slug}`,
          packHeroCount: 1,
        },
        {
          id: `${slug}:sfx_${i}`,
          name: `${displayName} Universal Sound Effects ${'Y'.repeat(80)}`,
          sliceSha256: `${String(i).padStart(2, '0')}${'b'.repeat(62)}`,
          hasVisuals: false,
          hasAudio: true,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          nsfw: false,
          sourceKind: 'library',
          packId: 'pack:universal_sfx',
          packHeroCount: 46,
        },
        {
          id: `${slug}:alt_${i}`,
          name: `${displayName} Alternate Theme Variant ${'Z'.repeat(80)}`,
          sliceSha256: `${String(i).padStart(2, '0')}${'c'.repeat(62)}`,
          hasVisuals: true,
          hasAudio: true,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          nsfw: false,
          sourceKind: 'addons',
          packId: `pack:alt_${slug}`,
          packHeroCount: 1,
        },
      ],
      activeModId: `${slug}:skin_${i}`,
      activeSkinModId: `${slug}:skin_${i}`,
      activeAudioModId: `${slug}:sfx_${i}`,
      shareEnabled: true,
      preferLocal: false,
    };
  });

  return {
    type: 'state_snapshot',
    connected: true,
    soundGen: rev % 4,
    settings: {
      enabled: true,
      hideNsfw: true,
      streamerSfwOnly: false,
      allowStrangerUploads: false,
      vanillaWhenPeerUnmodded: false,
      maxDownloadWaitMs: 3500,
      cacheCapMb: 2048,
      perHeroShare: {},
      perHeroPreferLocal: {},
      ...settings,
    },
    localHeroes,
    globalPacks: [
      {
        packId: 'pack:universal_sfx',
        name: 'Universal Sound Effects',
        heroCount: 46,
        activeHeroCount: 46,
        activeSkinCount: 0,
        activeAudioCount: 46,
        hasVisuals: false,
        hasAudio: true,
        safetyOk: true,
        unsafeHeroCount: 0,
        nsfw: false,
        sourceKind: 'library',
      },
    ],
    matchState: {
      inMatch,
      matchId: inMatch ? `large-match-${rev}` : null,
      localHeroSlug: 'atlas',
      currentMap: inMatch ? 'street_test' : 'dl_hideout',
      canQuickReloadSkin: !inMatch,
      pendingSkinReload: false,
      peers: [
        {
          peerId: 'peer_heavy_1',
          heroSlug: 'nano',
          playerName: 'RivalPlayer',
          modName: `Cyber Calico Rev ${rev}`,
          sliceSha256: 'd'.repeat(64),
          status: 'Loaded',
          hidden: false,
          muted: false,
          trusted: true,
          nsfw: false,
          missedWindow: false,
        },
      ],
    },
  };
}

function splitIntoChunkTitles(seq: number, json: string, chunkSize = 2048): string[] {
  const parts: string[] = [];
  for (let offset = 0; offset < json.length; offset += chunkSize) {
    parts.push(json.slice(offset, offset + chunkSize));
  }
  const total = parts.length;
  return parts.map((slice, idx) => `GLAMOUR:C:${seq}:${idx}/${total}:${slice}`);
}

const activeCleanups: Array<() => void> = [];

function bootTestRuntime(env: MockPanoramaEnv) {
  const g = globalThis as Record<string, unknown>;
  g.$ = env.api;
  g.GlamourConfig = {
    bridgeUrl: 'https://glamour.example/bridge.html',
    port: 47821,
    token: 'tok-multi',
  };

  const runtime = bootstrapGlamour();
  activeCleanups.push(() => {
    runtime.cleanup();
    delete g.$;
    delete g.GlamourConfig;
  });

  const htmlPanel = env.hudRoot.FindChildTraverse('GlamourBridgeHtml') as MockPanel;
  expect(htmlPanel).not.toBeNull();
  return { runtime, htmlPanel };
}

function drainBridgePacing(env: MockPanoramaEnv): void {
  while (runScheduledByDelay(env, 0.05) > 0) {
    // drained
  }
}

function connectInHideout(env: MockPanoramaEnv, htmlPanel: MockPanel) {
  env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
  env.emitHtmlTitle(
    htmlPanel,
    'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}',
  );
  env.emitHtmlTitle(
    htmlPanel,
    `GLAMOUR:1:3:${JSON.stringify(makeMatchSnapshot({ inMatch: false, matchId: null }))}`,
  );
  drainBridgePacing(env);
}

afterEach(() => {
  while (activeCleanups.length > 0) {
    const fn = activeCleanups.pop();
    fn?.();
  }
});

describe('Panorama multi-match roster resync and rapid 60 KiB+ Settings resilience', () => {
  it('does not confirm the hideout hero while a new lobby is waiting for its map', () => {
    const env = createMockPanoramaEnv();
    const team = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));
    addTopBarPlayer(team, { heroId: 6, playerName: 'Local', isLocal: true });
    const { htmlPanel } = bootTestRuntime(env);
    connectInHideout(env, htmlPanel);
    const reports = () => extractCommandsOfType(htmlPanel, 'report_roster');
    const before = reports().length;
    const snapshot = makeMatchSnapshot({ inMatch: true, matchId: 'new-lobby' });
    snapshot.matchState.currentMap = 'dl_hideout';
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:4:${JSON.stringify(snapshot)}`);
    runScheduledByDelay(env, 0.3);
    drainBridgePacing(env);
    expect(reports()).toHaveLength(before);

    team.children.length = 0;
    addTopBarPlayer(team, { heroId: 16, playerName: 'Local', isLocal: true });
    env.emitGlobalClass('GameStateWaitingForPlayersToJoin');
    drainBridgePacing(env);
    expect(reports()).toHaveLength(before);

    snapshot.matchState.currentMap = 'start';
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:5:${JSON.stringify(snapshot)}`);
    drainBridgePacing(env);
    expect(reports()).toHaveLength(before + 1);
    expect(reports()[before].localHeroSlug).toBe('nano');
    expect(activeTimerCountForDelay(env, 0.3)).toBe(1);
  });

  it('forces report_roster on Hideout -> Match 1 -> Hideout -> Match 2 even when roster is identical, plus 2s/5s follow-up scans', () => {
    const env = createMockPanoramaEnv();
    const teamA = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));
    const teamB = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));
    addTopBarPlayer(teamA, { heroId: 6, playerName: 'LocalAbrams', isLocal: true });
    addTopBarPlayer(teamB, { heroId: 16, playerName: 'EnemyCalico' });

    const { htmlPanel } = bootTestRuntime(env);
    connectInHideout(env, htmlPanel);

    // Baseline Hideout update with identical roster should NOT emit another report_roster.
    const countBeforeM1 = extractCommandsOfType(htmlPanel, 'report_roster').length;
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:4:${JSON.stringify(makeMatchSnapshot({ inMatch: false, matchId: null }))}`,
    );
    expect(extractCommandsOfType(htmlPanel, 'report_roster')).toHaveLength(countBeforeM1);

    // 1. Hideout -> Match 1: forces immediate report_roster + schedules 2.0s & 5.0s follow-up scans.
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:5:${JSON.stringify(makeMatchSnapshot({ inMatch: true, matchId: 'match-1', soundGen: 1 }))}`,
    );
    drainBridgePacing(env);
    const reportsM1 = extractCommandsOfType(htmlPanel, 'report_roster');
    expect(reportsM1).toHaveLength(countBeforeM1 + 1);
    expect(reportsM1[reportsM1.length - 1]).toEqual({
      cmd: 'report_roster',
      localHeroSlug: 'atlas',
      players: [
        { heroSlug: 'atlas', heroId: 6, playerName: 'LocalAbrams', isLocal: true, team: 'ally' },
        { heroSlug: 'nano', heroId: 16, playerName: 'EnemyCalico', isLocal: false, team: 'enemy' },
      ],
    });
    expect(activeTimerCountForDelay(env, 2.0)).toBe(1);
    expect(activeTimerCountForDelay(env, 5.0)).toBe(1);

    // 2.0s follow-up timer scan forces another report_roster even with unchanged TopBar.
    expect(runScheduledByDelay(env, 2.0)).toBe(1);
    drainBridgePacing(env);
    expect(extractCommandsOfType(htmlPanel, 'report_roster')).toHaveLength(countBeforeM1 + 2);

    // 2. Return to Hideout BEFORE the 5.0s timer fires -> cancels pending Match 1 timer cleanly!
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:6:${JSON.stringify(makeMatchSnapshot({ inMatch: false, matchId: null, soundGen: 1 }))}`,
    );
    expect(activeTimerCountForDelay(env, 5.0)).toBe(0);
    expect(runScheduledByDelay(env, 5.0)).toBe(0);
    expect(extractCommandsOfType(htmlPanel, 'report_roster')).toHaveLength(countBeforeM1 + 2);

    // 3. Hideout -> Match 2 with the EXACT SAME hero/player roster:
    //    MUST force immediate report_roster AND schedule fresh 2.0s + 5.0s follow-up scans!
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:7:${JSON.stringify(makeMatchSnapshot({ inMatch: true, matchId: 'match-2', soundGen: 2 }))}`,
    );
    drainBridgePacing(env);
    expect(extractCommandsOfType(htmlPanel, 'report_roster')).toHaveLength(countBeforeM1 + 3);
    expect(activeTimerCountForDelay(env, 2.0)).toBe(1);
    expect(activeTimerCountForDelay(env, 5.0)).toBe(1);

    // Fire both Match 2 follow-up scans (2.0s and 5.0s) -> each forces report_roster!
    expect(runScheduledByDelay(env, 2.0)).toBe(1);
    drainBridgePacing(env);
    expect(extractCommandsOfType(htmlPanel, 'report_roster')).toHaveLength(countBeforeM1 + 4);
    expect(runScheduledByDelay(env, 5.0)).toBe(1);
    drainBridgePacing(env);
    expect(extractCommandsOfType(htmlPanel, 'report_roster')).toHaveLength(countBeforeM1 + 5);
  });

  it('forces report_roster on direct matchId change (match-A -> match-B) while inMatch stays true', () => {
    const env = createMockPanoramaEnv();
    const team = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));
    addTopBarPlayer(team, { heroId: 6, playerName: 'LocalAbrams', isLocal: true });

    const { htmlPanel } = bootTestRuntime(env);
    connectInHideout(env, htmlPanel);
    const baseline = extractCommandsOfType(htmlPanel, 'report_roster').length;

    // Enter match-A
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:10:${JSON.stringify(makeMatchSnapshot({ inMatch: true, matchId: 'match-A', soundGen: 1 }))}`,
    );
    drainBridgePacing(env);
    expect(extractCommandsOfType(htmlPanel, 'report_roster')).toHaveLength(baseline + 1);
    expect(activeTimerCountForDelay(env, 2.0)).toBe(1);
    expect(activeTimerCountForDelay(env, 5.0)).toBe(1);

    // Same match-A snapshot repeated while inMatch stays true -> must NOT spam report_roster
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:11:${JSON.stringify(makeMatchSnapshot({ inMatch: true, matchId: 'match-A', soundGen: 1 }))}`,
    );
    drainBridgePacing(env);
    expect(extractCommandsOfType(htmlPanel, 'report_roster')).toHaveLength(baseline + 1);

    // Direct match-A -> match-B transition while inMatch remains true -> forces report_roster,
    // replaces prior follow-up timers without duplicating them!
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:12:${JSON.stringify(makeMatchSnapshot({ inMatch: true, matchId: 'match-B', soundGen: 2 }))}`,
    );
    drainBridgePacing(env);
    expect(extractCommandsOfType(htmlPanel, 'report_roster')).toHaveLength(baseline + 2);
    expect(activeTimerCountForDelay(env, 2.0)).toBe(1);
    expect(activeTimerCountForDelay(env, 5.0)).toBe(1);

    // Firing both follow-up timers runs only match-B's 2.0s and 5.0s scans (not match-A's cancelled ones)
    expect(runScheduledByDelay(env, 2.0)).toBe(1);
    drainBridgePacing(env);
    expect(runScheduledByDelay(env, 5.0)).toBe(1);
    drainBridgePacing(env);
    expect(extractCommandsOfType(htmlPanel, 'report_roster')).toHaveLength(baseline + 4);
  });

  it('handles rapid 60 KiB+ chunked state snapshots while toggling Settings checkboxes without dropping clicks or corrupting state', () => {
    const env = createMockPanoramaEnv();
    const { runtime, htmlPanel } = bootTestRuntime(env);

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(
      htmlPanel,
      'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}',
    );

    const authoritativeSettings: Partial<GlamourSettings> = {
      enabled: true,
      hideNsfw: true,
      streamerSfwOnly: false,
      allowStrangerUploads: false,
      allowStrangerCustomSkins: false,
      allowStrangerCustomAudio: false,
      vanillaWhenPeerUnmodded: false,
      maxDownloadWaitMs: 3500,
      cacheCapMb: 2048,
      perHeroShare: {},
      perHeroPreferLocal: {},
    };

    const initialJson = JSON.stringify(makeLarge60KiBSnapshot(1, authoritativeSettings));
    expect(Buffer.byteLength(initialJson, 'utf8')).toBeGreaterThanOrEqual(60 * 1024);

    let seq = 100;
    for (const title of splitIntoChunkTitles(seq++, initialJson)) {
      env.emitHtmlTitle(htmlPanel, title);
    }
    while (runScheduledByDelay(env, 0.05) > 0) {
      // drained
    }

    env.hudRoot.AddClass('ShowEscapeMenu');
    runtime.ui.open();
    runtime.ui.selectTab('settings');

    const hideNsfwBtn = env.escapeMenu.FindChildTraverse('GlamourSet_hideNsfw') as MockPanel;
    const strangerSkinsBtn = env.escapeMenu.FindChildTraverse(
      'GlamourSet_allowStrangerCustomSkins',
    ) as MockPanel;
    const strangerAudioBtn = env.escapeMenu.FindChildTraverse(
      'GlamourSet_allowStrangerCustomAudio',
    ) as MockPanel;
    const streamerBtn = env.escapeMenu.FindChildTraverse(
      'GlamourSet_streamerSfwOnly',
    ) as MockPanel;
    const enabledBtn = env.escapeMenu.FindChildTraverse('GlamourSet_enabled') as MockPanel;
    const vanillaFallbackBtn = env.escapeMenu.FindChildTraverse(
      'GlamourSet_unmoddedPeerFallback_vanilla',
    ) as MockPanel;
    expect(hideNsfwBtn).not.toBeNull();
    expect(strangerSkinsBtn).not.toBeNull();
    expect(strangerAudioBtn).not.toBeNull();
    expect(streamerBtn).not.toBeNull();
    expect(enabledBtn).not.toBeNull();
    expect(vanillaFallbackBtn).not.toBeNull();

    // Interleave rapid 60 KiB+ chunked snapshot arrivals (even mid-chunk!) with Settings clicks.
    const steps: Array<{
      panel: MockPanel;
      expectedPatch: Record<string, unknown>;
      applyToAuthoritative: () => void;
    }> = [
      {
        panel: hideNsfwBtn,
        expectedPatch: { hideNsfw: false },
        applyToAuthoritative: () => {
          authoritativeSettings.hideNsfw = false;
        },
      },
      {
        panel: strangerSkinsBtn,
        expectedPatch: { allowStrangerCustomSkins: true },
        applyToAuthoritative: () => {
          authoritativeSettings.allowStrangerCustomSkins = true;
        },
      },
      {
        panel: strangerAudioBtn,
        expectedPatch: { allowStrangerCustomAudio: true },
        applyToAuthoritative: () => {
          authoritativeSettings.allowStrangerCustomAudio = true;
          authoritativeSettings.allowStrangerUploads = true;
        },
      },
      {
        panel: streamerBtn,
        expectedPatch: { streamerSfwOnly: true },
        applyToAuthoritative: () => {
          authoritativeSettings.streamerSfwOnly = true;
        },
      },
      {
        panel: vanillaFallbackBtn,
        expectedPatch: { vanillaWhenPeerUnmodded: true },
        applyToAuthoritative: () => {
          authoritativeSettings.vanillaWhenPeerUnmodded = true;
        },
      },
      {
        panel: hideNsfwBtn,
        expectedPatch: { hideNsfw: true },
        applyToAuthoritative: () => {
          authoritativeSettings.hideNsfw = true;
        },
      },
      {
        panel: enabledBtn,
        expectedPatch: { enabled: false },
        applyToAuthoritative: () => {
          authoritativeSettings.enabled = false;
        },
      },
    ];

    let rev = 2;
    for (const step of steps) {
      // Flood an unrelated 60 KiB+ chunked background snapshot halfway BEFORE the user clicks.
      const bgJson = JSON.stringify(makeLarge60KiBSnapshot(rev++, authoritativeSettings));
      expect(Buffer.byteLength(bgJson, 'utf8')).toBeGreaterThanOrEqual(60 * 1024);
      const bgChunks = splitIntoChunkTitles(seq++, bgJson);
      const mid = Math.floor(bgChunks.length / 2);
      for (let i = 0; i < mid; i++) {
        env.emitHtmlTitle(htmlPanel, bgChunks[i]);
      }

      // User clicks Settings toggle right in the middle of chunked 60 KiB+ snapshot delivery!
      step.panel.trigger('onactivate');
      drainBridgePacing(env);

      // Finish the in-flight background snapshot (still carries pre-click settings).
      for (let i = mid; i < bgChunks.length; i++) {
        env.emitHtmlTitle(htmlPanel, bgChunks[i]);
      }

      // Panel identity must NEVER be destroyed or recreated by incoming snapshots.
      expect(step.panel.valid).toBe(true);

      // Agent processes command and pushes the next 60 KiB+ authoritative snapshot.
      step.applyToAuthoritative();
      const ackJson = JSON.stringify(makeLarge60KiBSnapshot(rev++, authoritativeSettings));
      expect(Buffer.byteLength(ackJson, 'utf8')).toBeGreaterThanOrEqual(60 * 1024);
      for (const title of splitIntoChunkTitles(seq++, ackJson)) {
        env.emitHtmlTitle(htmlPanel, title);
      }
    }

    // Verify EVERY single click produced its exact update_settings command with zero drops.
    const sentSettingsCmds = extractCommandsOfType(htmlPanel, 'update_settings');
    expect(sentSettingsCmds).toEqual(
      steps.map((s) => ({
        cmd: 'update_settings',
        patch: s.expectedPatch,
      })),
    );

    // Verify every toggle panel kept exact DOM identity and matches the final Settings state.
    expect(env.escapeMenu.FindChildTraverse('GlamourSet_hideNsfw')).toBe(hideNsfwBtn);
    expect(env.escapeMenu.FindChildTraverse('GlamourSet_allowStrangerCustomSkins')).toBe(
      strangerSkinsBtn,
    );
    expect(env.escapeMenu.FindChildTraverse('GlamourSet_allowStrangerCustomAudio')).toBe(
      strangerAudioBtn,
    );
    expect(env.escapeMenu.FindChildTraverse('GlamourSet_streamerSfwOnly')).toBe(streamerBtn);
    expect(env.escapeMenu.FindChildTraverse('GlamourSet_enabled')).toBe(enabledBtn);

    expect(hideNsfwBtn.BHasClass('GlamourOn')).toBe(true);
    expect(strangerSkinsBtn.BHasClass('GlamourOn')).toBe(true);
    expect(strangerAudioBtn.BHasClass('GlamourOn')).toBe(true);
    expect(streamerBtn.BHasClass('GlamourOn')).toBe(true);
    expect(enabledBtn.BHasClass('GlamourOn')).toBe(false);
    expect(vanillaFallbackBtn.BHasClass('GlamourSelected')).toBe(true);

    const finalSettings = runtime.bridge.getState().settings;
    expect(finalSettings.hideNsfw).toBe(true);
    expect(finalSettings.allowStrangerCustomSkins).toBe(true);
    expect(finalSettings.allowStrangerCustomAudio).toBe(true);
    expect(finalSettings.allowStrangerUploads).toBe(true);
    expect(finalSettings.streamerSfwOnly).toBe(true);
    expect(finalSettings.vanillaWhenPeerUnmodded).toBe(true);
    expect(finalSettings.enabled).toBe(false);
  });

  it('deduplicates same-tick reconnect report_roster, rescans fallback hero_<id> when heroIdMap arrives, and cleans up GlobalClassChanged listeners across hot-reloads', () => {
    const env = createMockPanoramaEnv();
    const team = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));
    addTopBarPlayer(team, { heroId: 999, playerName: 'FutureHeroMain', isLocal: true });

    const { htmlPanel } = bootTestRuntime(env);
    expect(env.unhandledHandlerCount('GlobalClassChanged')).toBe(2);

    // Boot directly into an active match without prior heroIdMap -> initial scan queued hero_999.
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(
      htmlPanel,
      'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}',
    );
    drainBridgePacing(env);
    const reportsBeforeConnectSnap = extractCommandsOfType(htmlPanel, 'report_roster').length;

    // Initial state_snapshot with inMatch=true triggers BOTH onState(enteredMatch) and onStatus(connected):
    // must emit ONLY ONE forced report_roster on that tick (deduplicated!), resolved via heroIdMap!
    const snap = {
      ...makeMatchSnapshot({ inMatch: true, matchId: 'rejoin-42', soundGen: 1 }),
      heroIdMap: { '6': 'atlas', '999': 'hero_newblade' },
    };
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:3:${JSON.stringify(snap)}`);
    drainBridgePacing(env);

    const reportsAfterConnectSnap = extractCommandsOfType(htmlPanel, 'report_roster');
    expect(reportsAfterConnectSnap).toHaveLength(reportsBeforeConnectSnap + 1);
    expect(reportsAfterConnectSnap[reportsAfterConnectSnap.length - 1]).toMatchObject({
      cmd: 'report_roster',
      localHeroSlug: 'newblade',
    });

    // Hot-reload bootstrapGlamour(): old GlobalClassChanged listeners must be unregistered!
    const second = bootstrapGlamour();
    activeCleanups.push(() => second.cleanup());
    expect(env.unhandledHandlerCount('GlobalClassChanged')).toBe(2);
  });
});
