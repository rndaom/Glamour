import { describe, expect, it } from 'vitest';
import { SoundGenDispatcher } from '../src/convar';
import { SynclockBridge } from '../src/synclock_bridge';
import { SynclockEscapeUi } from '../src/synclock_ui';
import { MockPanel, createMockPanoramaEnv } from './mock_panorama';

function setupUiEnv() {
  const env = createMockPanoramaEnv();
  const convar = new SoundGenDispatcher(env.api.DispatchEvent);
  const bridge = new SynclockBridge({
    api: env.api,
    config: { bridgeUrl: 'https://synclock.example/bridge.html', port: 47821, token: 't' },
  });
  bridge.onSoundGen((gen) => convar.sync(gen));
  bridge.start(env.contextPanel);

  const ui = new SynclockEscapeUi({
    api: env.api,
    rootPanel: env.contextPanel,
    bridge,
    convar,
  });
  ui.start();

  const htmlPanel = env.contextPanel.FindChildTraverse('SynclockBridgeHtml') as MockPanel;
  return { env, bridge, convar, ui, htmlPanel };
}

function lastSentCommand(htmlPanel: MockPanel): Record<string, unknown> | null {
  for (let i = htmlPanel.urls.length - 1; i >= 0; i--) {
    const match = /cmd=([^&]+)/.exec(htmlPanel.urls[i]);
    if (match) return JSON.parse(decodeURIComponent(match[1]));
  }
  return null;
}

describe('SynclockEscapeUi CompLock-safe Escape menu and 3-tab drawer', () => {
  it('injects SYNCLOCK before SettingsRow in #SubOptions and shows offline banner gracefully', () => {
    const { env, ui } = setupUiEnv();

    const menuRow = env.subOptions.FindChildTraverse('SynclockMenuRow') as MockPanel;
    expect(menuRow).not.toBeNull();
    expect(env.subOptions.children.indexOf(menuRow)).toBeLessThan(
      env.subOptions.children.indexOf(env.settingsRow),
    );

    const offlineBadge = env.subOptions.FindChildTraverse('SynclockMenuOfflineBadge') as MockPanel;
    expect(offlineBadge.style.visibility).toBe('visible');

    // Open Escape menu and click SYNCLOCK while offline
    env.hudRoot.AddClass('ShowEscapeMenu');
    const menuBtn = env.subOptions.FindChildTraverse('SynclockMenuButton') as MockPanel;
    menuBtn.trigger('onactivate');
    expect(ui.isOpen()).toBe(true);

    const drawer = env.escapeMenu.FindChildTraverse('SynclockDrawer') as MockPanel;
    expect(drawer.BHasClass('SynclockOffline')).toBe(true);
    const offlineText = drawer.FindChildTraverse('SynclockOfflineText') as MockPanel;
    expect(offlineText.text).toBe(
      "Synclock isn't running — launch Deadlock through Steam with Synclock's launch option.",
    );
  });

  it('supports Hero Portrait Grid -> Detail Skin/SFX picker, in-place updates, Match Trust/overrides, and Settings patches', () => {
    const { env, ui, htmlPanel } = setupUiEnv();

    const makeSnapshot = (
      activeSkinModId: string | null,
      activeAudioModId: string | null,
      soundGen = 0,
      peerTrusted = false,
      peerStatus = 'Blocked: Unverified Upload',
    ) => ({
      type: 'state_snapshot',
      connected: true,
      soundGen,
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
      },
      localHeroes: [
        {
          slug: 'atlas',
          heroId: 6,
          displayName: 'Abrams',
          portraitImage: 's2r://panorama/images/heroes/bull_card_psd.vtex',
          installedMods: [
            {
              id: 'abrams_skin',
              name: 'Detective Abrams',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: true,
              nsfw: false,
            },
            {
              id: 'ed_sfx',
              name: 'Ed Edd n Eddy SFX',
              hasVisuals: false,
              hasAudio: true,
              safetyOk: true,
              nsfw: false,
            },
            {
              id: 'bad_mod',
              name: 'Broken Skin',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: false,
              nsfw: false,
            },
          ],
          activeModId: activeSkinModId ?? activeAudioModId,
          activeSkinModId,
          activeAudioModId,
          shareEnabled: true,
          preferLocal: false,
        },
        {
          slug: 'chrono',
          heroId: 10,
          displayName: 'Paradox',
          portraitImage: 's2r://panorama/images/heroes/chrono_card_psd.vtex',
          installedMods: [],
          activeModId: null,
          activeSkinModId: null,
          activeAudioModId: null,
          shareEnabled: true,
          preferLocal: false,
        },
      ],
      matchState: {
        inMatch: true,
        matchId: '9001',
        localHeroSlug: 'atlas',
        peers: [
          {
            peerId: 'peer_1',
            heroSlug: 'nano',
            playerName: 'RivalPlayer',
            modName: 'Cyber Calico',
            sliceSha256: 'deadbeef01',
            status: peerStatus,
            hidden: false,
            muted: false,
            trusted: peerTrusted,
            nsfw: false,
            missedWindow: true,
          },
        ],
      },
    });

    env.emitHtmlTitle(htmlPanel, 'SYNCLOCK_READY:1');
    env.emitHtmlTitle(
      htmlPanel,
      'SYNCLOCK_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}',
    );
    env.emitHtmlTitle(htmlPanel, 'SYNCLOCK:1:3:' + JSON.stringify(makeSnapshot(null, null, 0)));

    const offlineBadge = env.subOptions.FindChildTraverse('SynclockMenuOfflineBadge') as MockPanel;
    expect(offlineBadge.style.visibility).toBe('collapse');

    env.hudRoot.AddClass('ShowEscapeMenu');
    ui.open();

    // 1a. Live Switcher starts in Hero Portrait Grid with "Modded" filter active by default
    const atlasTile = env.escapeMenu.FindChildTraverse('SynclockHeroTile_atlas') as MockPanel;
    expect(atlasTile).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('SynclockHeroTile_chrono')).toBeNull();

    const atlasImg = env.escapeMenu.FindChildTraverse('SynclockHeroImg_atlas') as MockPanel;
    expect(atlasImg.imageSrc).toBe('s2r://panorama/images/heroes/bull_card_psd.vtex');
    expect(atlasImg.imageScaling).toBe('stretch-to-cover-preserve-aspect');

    // Rescan button sits in the My Mods filter bar, shows plain-English tooltip, and sends rescan_library
    const rescanBtn = env.escapeMenu.FindChildTraverse('SynclockRescanBtn') as MockPanel;
    expect(rescanBtn).not.toBeNull();
    rescanBtn.trigger('onmouseover');
    expect(env.dispatched).toContainEqual({
      eventName: 'CitadelUIShowTextTooltip',
      args: [rescanBtn, 'Check your addons and library folders for newly added mods.'],
    });
    rescanBtn.trigger('onmouseout');
    expect(env.dispatched).toContainEqual({
      eventName: 'CitadelUIHideTextTooltip',
      args: [rescanBtn],
    });
    rescanBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({ cmd: 'rescan_library' });

    // Switching filter to "All" shows unmodded hero portraits too
    const allFilterBtn = env.escapeMenu.FindChildTraverse('SynclockFilterBtn_all') as MockPanel;
    allFilterBtn.trigger('onactivate');
    const chronoTile = env.escapeMenu.FindChildTraverse('SynclockHeroTile_chrono') as MockPanel;
    expect(chronoTile).not.toBeNull();
    const chronoImg = env.escapeMenu.FindChildTraverse('SynclockHeroImg_chrono') as MockPanel;
    expect(chronoImg.imageSrc).toBe('s2r://panorama/images/heroes/chrono_card_psd.vtex');

    // 1b. Click Abrams's portrait -> opens Abrams Detail Picker with separate Skin + SFX sections
    const atlasTileAll = env.escapeMenu.FindChildTraverse('SynclockHeroTile_atlas') as MockPanel;
    atlasTileAll.trigger('onactivate');
    expect(ui.getSelectedHeroSlug()).toBe('atlas');

    const skinBtn = env.escapeMenu.FindChildTraverse('SynclockSkinBtn_atlas_abrams_skin') as MockPanel;
    const audioBtn = env.escapeMenu.FindChildTraverse('SynclockAudioBtn_atlas_ed_sfx') as MockPanel;
    expect(skinBtn).not.toBeNull();
    expect(audioBtn).not.toBeNull();

    // Select skin mod -> sends slot: "skin"
    skinBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_local_mod',
      heroSlug: 'atlas',
      modId: 'abrams_skin',
      slot: 'skin',
    });

    // Select audio mod -> sends slot: "audio"
    audioBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_local_mod',
      heroSlug: 'atlas',
      modId: 'ed_sfx',
      slot: 'audio',
    });

    // Live state_snapshot push updates selected state IN PLACE without destroying buttons (preserves scroll!)
    env.emitHtmlTitle(
      htmlPanel,
      'SYNCLOCK:1:4:' + JSON.stringify(makeSnapshot('abrams_skin', 'ed_sfx', 1)),
    );
    expect(skinBtn.valid).toBe(true);
    expect(audioBtn.valid).toBe(true);
    expect(skinBtn.BHasClass('SynclockSelected')).toBe(true);
    expect(audioBtn.BHasClass('SynclockSelected')).toBe(true);
    const resetHeroBtn = env.escapeMenu.FindChildTraverse('SynclockResetHero_atlas') as MockPanel;
    expect(resetHeroBtn.style.visibility).toBe('visible');
    const genLabel = env.escapeMenu.FindChildTraverse('SynclockGenLabel') as MockPanel;
    expect(genLabel.text).not.toContain('AUDIO GEN');
    expect(env.dispatched).toContainEqual({
      eventName: 'CitadelConCommand',
      args: ['citadel_fake_number_of_games_played 1'],
    });

    // Unsafe mod click is blocked locally and does not replace last command
    const unsafeBtn = env.escapeMenu.FindChildTraverse('SynclockSkinBtn_atlas_bad_mod') as MockPanel;
    const urlCountBeforeUnsafe = htmlPanel.urls.length;
    unsafeBtn.trigger('onactivate');
    expect(htmlPanel.urls.length).toBe(urlCountBeforeUnsafe);

    // Back button returns cleanly to the Hero Portrait Grid
    const backBtn = env.escapeMenu.FindChildTraverse('SynclockBackBtn') as MockPanel;
    backBtn.trigger('onactivate');
    expect(ui.getSelectedHeroSlug()).toBeNull();
    expect(env.escapeMenu.FindChildTraverse('SynclockHeroTile_atlas')).not.toBeNull();

    // 2. Current Match tab: Hero portrait, Trust Peer, Mute SFX, Hide Skin, Flag NSFW, 2-step Reconnect
    ui.selectTab('match');
    const peerImg = env.escapeMenu.FindChildTraverse('SynclockPeerImg_peer_1') as MockPanel;
    expect(peerImg.imageSrc).toBe('s2r://panorama/images/heroes/nano_card_psd.vtex');

    const trustBtn = env.escapeMenu.FindChildTraverse('SynclockTrust_peer_1') as MockPanel;
    expect(trustBtn.BHasClass('SynclockActionTrustPrompt')).toBe(true);
    trustBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'peer_1',
      trusted: true,
    });

    const muteBtn = env.escapeMenu.FindChildTraverse('SynclockMute_peer_1') as MockPanel;
    muteBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'peer_1',
      muted: true,
    });

    const hideBtn = env.escapeMenu.FindChildTraverse('SynclockHide_peer_1') as MockPanel;
    hideBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'peer_1',
      hidden: true,
    });

    const flagBtn = env.escapeMenu.FindChildTraverse('SynclockFlag_peer_1') as MockPanel;
    flagBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'flag_mod',
      sliceSha256: 'deadbeef01',
      reason: 'nsfw',
    });

    // 3. Settings tab: toggle Allow Stranger Uploads, Streamer Mode, Cache Cap 4096, Per-Hero Prefer Local
    ui.selectTab('settings');
    const strangerToggle = env.escapeMenu.FindChildTraverse(
      'SynclockSet_allowStrangerUploads',
    ) as MockPanel;
    strangerToggle.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: { allowStrangerUploads: true },
    });

    const streamerToggle = env.escapeMenu.FindChildTraverse(
      'SynclockSet_streamerSfwOnly',
    ) as MockPanel;
    streamerToggle.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: { streamerSfwOnly: true },
    });

    const cache4gb = env.escapeMenu.FindChildTraverse('SynclockSet_cacheCapMb_4096') as MockPanel;
    cache4gb.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: { cacheCapMb: 4096 },
    });

    const preferLocalBtn = env.escapeMenu.FindChildTraverse(
      'SynclockHeroPreferLocal_atlas',
    ) as MockPanel;
    preferLocalBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: {
        perHeroPreferLocal: { atlas: true },
      },
    });

    // 4. Reconnect to Load requires 2 clicks so stray clicks never disconnect mid-match
    ui.selectTab('match');
    const reconBtn1 = env.escapeMenu.FindChildTraverse('SynclockReconnectBtn') as MockPanel;
    reconBtn1.trigger('onactivate');
    expect(
      env.dispatched.some(
        (d) => d.eventName === 'CitadelConCommand' && d.args[0] === 'disconnect',
      ),
    ).toBe(false);

    const reconBtn2 = env.escapeMenu.FindChildTraverse('SynclockReconnectBtn') as MockPanel;
    reconBtn2.trigger('onactivate');
    expect(env.dispatched).toContainEqual({
      eventName: 'CitadelConCommand',
      args: ['disconnect'],
    });
    expect(ui.isOpen()).toBe(false);
  });

  it('supports Global universal packs view with 1-click Enable All / Disable All / partial toggles and in-place updates', () => {
    const { env, ui, htmlPanel } = setupUiEnv();

    const makeGlobalSnap = (edActive: number, clothActive: number) => ({
      type: 'state_snapshot',
      connected: true,
      soundGen: 0,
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
      },
      localHeroes: [
        {
          slug: 'nano',
          heroId: 16,
          displayName: 'Calico',
          installedMods: [
            {
              id: 'nano:calico1',
              name: 'Swedish Calico',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: true,
              nsfw: false,
              packId: 'pack:calico',
              packHeroCount: 1,
            },
            {
              id: 'nano:ed1',
              name: 'Ed, Edd n Eddy Full SFX Pack',
              hasVisuals: false,
              hasAudio: true,
              safetyOk: true,
              nsfw: false,
              packId: 'pack:ed44',
              packHeroCount: 44,
            },
          ],
          activeModId: 'nano:calico1',
          activeSkinModId: 'nano:calico1',
          activeAudioModId: edActive > 0 ? 'nano:ed1' : null,
          shareEnabled: true,
          preferLocal: false,
        },
      ],
      globalPacks: [
        {
          packId: 'pack:ed44',
          name: 'Ed, Edd n Eddy Full SFX Pack',
          heroCount: 44,
          activeHeroCount: edActive,
          activeSkinCount: 0,
          activeAudioCount: edActive,
          hasVisuals: false,
          hasAudio: true,
          safetyOk: true,
          unsafeHeroCount: 0,
          nsfw: false,
          sourceKind: 'library',
        },
        {
          packId: 'pack:cloth38',
          name: 'Low Detail Textures',
          heroCount: 38,
          activeHeroCount: clothActive,
          activeSkinCount: clothActive,
          activeAudioCount: 0,
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          unsafeHeroCount: 0,
          nsfw: false,
          sourceKind: 'addons',
        },
      ],
      matchState: {
        inMatch: false,
        matchId: null,
        localHeroSlug: 'nano',
        peers: [],
      },
    });

    env.emitHtmlTitle(htmlPanel, 'SYNCLOCK_READY:1');
    env.emitHtmlTitle(htmlPanel, 'SYNCLOCK_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `SYNCLOCK:1:3:${JSON.stringify(makeGlobalSnap(44, 0))}`);
    ui.open();

    // Jump banner appears on Hero Grid and switches into Global Packs view
    const jumpBanner = env.escapeMenu.FindChildTraverse('SynclockGlobalJumpBanner') as MockPanel;
    expect(jumpBanner).not.toBeNull();
    jumpBanner.trigger('onactivate');
    expect(ui.getHeroFilter()).toBe('global');

    // Ed Edd n Eddy is ALL ON -> Disable All is visible, Enable All collapsed
    const edOnBtn = env.escapeMenu.FindChildTraverse('SynclockGlobalOn_pack:ed44') as MockPanel;
    const edOffBtn = env.escapeMenu.FindChildTraverse('SynclockGlobalOff_pack:ed44') as MockPanel;
    expect(edOnBtn.style.visibility).toBe('collapse');
    expect(edOffBtn.style.visibility).toBe('visible');

    // Clicking Disable All emits select_global_pack { packId: 'pack:ed44', enabled: false }
    edOffBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_global_pack',
      packId: 'pack:ed44',
      enabled: false,
    });

    // Clicking Enable All on turned-off visual pack emits enabled: true
    const clothOnBtn = env.escapeMenu.FindChildTraverse('SynclockGlobalOn_pack:cloth38') as MockPanel;
    expect(clothOnBtn.style.visibility).toBe('visible');
    clothOnBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_global_pack',
      packId: 'pack:cloth38',
      enabled: true,
    });

    // Partial update patches card in-place without rebuilding DOM: both All On and All Off visible
    env.emitHtmlTitle(htmlPanel, `SYNCLOCK:1:4:${JSON.stringify(makeGlobalSnap(43, 38))}`);
    const edStatus = env.escapeMenu.FindChildTraverse('SynclockGlobalStatus_pack:ed44') as MockPanel;
    expect(edStatus.text).toBe('43/44 ON');
    expect(edOnBtn.style.visibility).toBe('visible');
    expect(edOffBtn.style.visibility).toBe('visible');
  });

  it('shows Apply Skin Now only in solo Hideout/Sandbox when pending and triggers clean local reload', () => {
    const { env, ui, htmlPanel } = setupUiEnv();

    const makeReloadSnap = (
      currentMap: string | null,
      canQuickReloadSkin: boolean,
      pendingSkinReload: boolean,
      inMatch = false,
    ) => ({
      type: 'state_snapshot',
      connected: true,
      soundGen: 0,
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
      },
      localHeroes: [
        {
          slug: 'nano',
          heroId: 16,
          displayName: 'Calico',
          installedMods: [
            {
              id: 'nano:calico1',
              name: 'Swedish Calico',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: true,
              nsfw: false,
            },
          ],
          activeModId: 'nano:calico1',
          activeSkinModId: 'nano:calico1',
          activeAudioModId: null,
          shareEnabled: true,
          preferLocal: false,
        },
      ],
      globalPacks: [],
      matchState: {
        inMatch,
        matchId: inMatch ? '151038107' : null,
        localHeroSlug: 'nano',
        currentMap,
        canQuickReloadSkin,
        pendingSkinReload,
        peers: [],
      },
    });

    env.emitHtmlTitle(htmlPanel, 'SYNCLOCK_READY:1');
    env.emitHtmlTitle(htmlPanel, 'SYNCLOCK_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `SYNCLOCK:1:3:${JSON.stringify(makeReloadSnap('dl_hideout', true, false))}`);
    ui.open();
    ui.selectHeroDetail('nano');

    // Hidden before any skin change
    const banner = env.escapeMenu.FindChildTraverse('SynclockSkinReloadBanner') as MockPanel;
    expect(banner.style.visibility).toBe('collapse');

    // Visible once pendingSkinReload turns true in solo Hideout
    env.emitHtmlTitle(htmlPanel, `SYNCLOCK:1:4:${JSON.stringify(makeReloadSnap('dl_hideout', true, true))}`);
    expect(banner.style.visibility).toBe('visible');
    const txt = env.escapeMenu.FindChildTraverse('SynclockSkinReloadText') as MockPanel;
    expect(txt.text).toContain('Hideout');

    const applyBtn = env.escapeMenu.FindChildTraverse('SynclockApplySkinNowBtn') as MockPanel;
    applyBtn.trigger('onactivate');
    expect(ui.isOpen()).toBe(false);
    expect(env.dispatched).toContainEqual({ eventName: 'CitadelConCommand', args: ['gameui_hide'] });
    expect(env.dispatched).toContainEqual({ eventName: 'CitadelConCommand', args: ['map dl_hideout'] });

    // In Hero Sandbox, triggers native CitadelStartHeroTesting(false)
    env.dispatched.length = 0;
    ui.open();
    env.emitHtmlTitle(
      htmlPanel,
      `SYNCLOCK:1:5:${JSON.stringify(makeReloadSnap('new_player_basics', true, true))}`,
    );
    expect(txt.text).toContain('Sandbox');
    applyBtn.trigger('onactivate');
    expect(env.dispatched).toContainEqual({ eventName: 'CitadelStartHeroTesting', args: [false] });

    // Never visible in a live match
    ui.open();
    env.emitHtmlTitle(htmlPanel, `SYNCLOCK:1:6:${JSON.stringify(makeReloadSnap('start', false, true, true))}`);
    expect(banner.style.visibility).toBe('collapse');
  });

  it('keeps universal-only heroes out of Modded filter, distinguishes LOCAL ONLY vs BLOCKED, and shows direct mount hint', () => {
    const { env, ui, htmlPanel } = setupUiEnv();

    const snap = {
      type: 'state_snapshot',
      connected: true,
      soundGen: 0,
      mountMode: 'direct',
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
      },
      localHeroes: [
        {
          slug: 'atlas',
          heroId: 1,
          displayName: 'Abrams',
          installedMods: [
            {
              id: 'global:ed44:atlas',
              name: 'Ed Edd n Eddy SFX',
              hasVisuals: false,
              hasAudio: true,
              safetyOk: true,
              skinSafetyOk: true,
              audioSafetyOk: true,
              localOnly: false,
              corrupt: false,
              nsfw: false,
              packId: 'pack:ed44',
              packHeroCount: 44,
            },
          ],
          activeModId: 'global:ed44:atlas',
          activeSkinModId: null,
          activeAudioModId: 'global:ed44:atlas',
          shareEnabled: true,
          preferLocal: false,
        },
        {
          slug: 'forge',
          heroId: 7,
          displayName: 'McGinnis',
          installedMods: [
            {
              id: 'pak09_big',
              name: 'Oversized Skin',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: false,
              skinSafetyOk: false,
              audioSafetyOk: true,
              localOnly: true,
              corrupt: false,
              safetyReason: 'Slice 48.0 MiB exceeds 40 MiB online sync cap',
              nsfw: false,
              packHeroCount: 1,
            },
            {
              id: 'corrupt_skin',
              name: 'Broken Mesh',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: false,
              skinSafetyOk: false,
              audioSafetyOk: true,
              localOnly: false,
              corrupt: true,
              safetyReason: 'Corrupt VRF payload',
              nsfw: false,
              packHeroCount: 1,
            },
          ],
          activeModId: 'pak09_big',
          activeSkinModId: 'pak09_big',
          activeAudioModId: null,
          shareEnabled: true,
          preferLocal: false,
        },
      ],
      globalPacks: [
        {
          packId: 'pack:ed44',
          name: 'Ed Edd n Eddy SFX',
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
      ],
      matchState: {
        inMatch: false,
        matchId: null,
        localHeroSlug: 'forge',
        currentMap: 'dl_hideout',
        canQuickReloadSkin: true,
        pendingSkinReload: false,
        peers: [],
      },
    };

    env.emitHtmlTitle(htmlPanel, 'SYNCLOCK_READY:1');
    env.emitHtmlTitle(htmlPanel, 'SYNCLOCK_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `SYNCLOCK:1:3:${JSON.stringify(snap)}`);
    ui.open();

    // Abrams (only active universal pack) is NOT counted under Modded; only McGinnis is.
    expect(ui.getHeroFilter()).toBe('modded');
    expect(env.escapeMenu.FindChildTraverse('SynclockHeroTile_atlas')).toBeNull();
    expect(env.escapeMenu.FindChildTraverse('SynclockHeroTile_forge')).not.toBeNull();

    // Open McGinnis detail -> direct mount hint, LOCAL ONLY clickable badge, BLOCKED non-clickable badge.
    ui.selectHeroDetail('forge');
    const skinHint = env.escapeMenu.FindChildTraverse('SynclockSlotHint_skin') as MockPanel;
    expect(skinHint.text).toContain('restarting Deadlock');

    const localOnlyTag = env.escapeMenu.FindChildTraverse('SynclockSkinBtn_loc_forge_pak09_big') as MockPanel;
    expect(localOnlyTag).not.toBeNull();
    expect(localOnlyTag.text).toBe('LOCAL ONLY');

    const localOnlyBtn = env.escapeMenu.FindChildTraverse('SynclockSkinBtn_forge_pak09_big') as MockPanel;
    localOnlyBtn.trigger('onactivate');
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_local_mod',
      heroSlug: 'forge',
      modId: 'pak09_big',
      slot: 'skin',
    });

    const corruptTag = env.escapeMenu.FindChildTraverse('SynclockSkinBtn_blk_forge_corrupt_skin') as MockPanel;
    expect(corruptTag).not.toBeNull();
    expect(corruptTag.text).toBe('BLOCKED');

    const sentCountBefore = htmlPanel.urls.length;
    const corruptBtn = env.escapeMenu.FindChildTraverse('SynclockSkinBtn_forge_corrupt_skin') as MockPanel;
    corruptBtn.trigger('onactivate');
    expect(htmlPanel.urls.length).toBe(sentCountBefore);
  });
});
