import { describe, expect, it } from 'vitest';
import { SoundGenDispatcher } from '../src/convar';
import { bootstrapGlamour } from '../src/index';
import { GlamourBridge } from '../src/glamour_bridge';
import { GlamourEscapeUi } from '../src/glamour_ui';
import { MockPanel, type MockPanoramaEnv, createMockPanoramaEnv } from './mock_panorama';

function drainBridgeOutbound(env: MockPanoramaEnv): void {
  let ran = true;
  while (ran) {
    ran = false;
    for (let i = 0; i < env.scheduled.length; ) {
      const job = env.scheduled[i];
      if (job.delay === 0.05) {
        env.scheduled.splice(i, 1);
        if (!job.cancelled) {
          ran = true;
          job.cb();
        }
      } else {
        i += 1;
      }
    }
  }
}

function setupUiEnv() {
  const env = createMockPanoramaEnv();
  const convar = new SoundGenDispatcher(env.api.DispatchEvent);
  const bridge = new GlamourBridge({
    api: env.api,
    config: { bridgeUrl: 'https://glamour.example/bridge.html', port: 47821, token: 't' },
  });
  bridge.onSoundGen((gen) => convar.sync(gen));
  bridge.start(env.contextPanel);

  const ui = new GlamourEscapeUi({
    api: env.api,
    rootPanel: env.contextPanel,
    bridge,
    convar,
  });
  ui.start();

  const htmlPanel = env.contextPanel.FindChildTraverse('GlamourBridgeHtml') as MockPanel;
  return { env, bridge, convar, ui, htmlPanel };
}

function lastSentCommand(htmlPanel: MockPanel): Record<string, unknown> | null {
  for (let i = htmlPanel.urls.length - 1; i >= 0; i--) {
    const match = /cmd=([^&]+)/.exec(htmlPanel.urls[i]);
    if (match) return JSON.parse(decodeURIComponent(match[1]));
  }
  return null;
}

describe('GlamourEscapeUi CompLock-safe Escape menu and 3-tab drawer', () => {
  it('injects GLAMOUR before SettingsRow in #SubOptions and shows offline banner gracefully', () => {
    const { env, ui } = setupUiEnv();

    const menuRow = env.subOptions.FindChildTraverse('GlamourMenuRow') as MockPanel;
    expect(menuRow).not.toBeNull();
    expect(env.subOptions.children.indexOf(menuRow)).toBeLessThan(
      env.subOptions.children.indexOf(env.settingsRow),
    );

    const offlineBadge = env.subOptions.FindChildTraverse('GlamourMenuOfflineBadge') as MockPanel;
    expect(offlineBadge.style.visibility).toBe('visible');

    // Open Escape menu and click GLAMOUR while offline
    env.hudRoot.AddClass('ShowEscapeMenu');
    const menuBtn = env.subOptions.FindChildTraverse('GlamourMenuButton') as MockPanel;
    menuBtn.trigger('onactivate');
    expect(ui.isOpen()).toBe(true);

    const drawer = env.escapeMenu.FindChildTraverse('GlamourDrawer') as MockPanel;
    expect(drawer.BHasClass('GlamourOffline')).toBe(true);
    const offlineText = drawer.FindChildTraverse('GlamourOfflineText') as MockPanel;
    expect(offlineText.text).toBe(
      "Glamour isn't running — launch Deadlock through Steam with Glamour's launch option.",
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

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(
      htmlPanel,
      'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}',
    );
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR:1:3:' + JSON.stringify(makeSnapshot(null, null, 0)));

    const offlineBadge = env.subOptions.FindChildTraverse('GlamourMenuOfflineBadge') as MockPanel;
    expect(offlineBadge.style.visibility).toBe('collapse');

    env.hudRoot.AddClass('ShowEscapeMenu');
    ui.open();

    // 1a. Live Switcher starts in Hero Portrait Grid with "Modded" filter active by default
    const atlasTile = env.escapeMenu.FindChildTraverse('GlamourHeroTile_atlas') as MockPanel;
    expect(atlasTile).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_chrono')).toBeNull();

    const atlasImg = env.escapeMenu.FindChildTraverse('GlamourHeroImg_atlas') as MockPanel;
    expect(atlasImg.imageSrc).toBe('s2r://panorama/images/heroes/bull_card_psd.vtex');
    expect(atlasImg.imageScaling).toBe('stretch-to-cover-preserve-aspect');

    // Rescan button sits in the My Mods filter bar, shows plain-English tooltip, and sends rescan_library
    const rescanBtn = env.escapeMenu.FindChildTraverse('GlamourRescanBtn') as MockPanel;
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
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({ cmd: 'rescan_library' });

    // Switching filter to "All" shows unmodded hero portraits too
    const allFilterBtn = env.escapeMenu.FindChildTraverse('GlamourFilterBtn_all') as MockPanel;
    allFilterBtn.trigger('onactivate');
    const chronoTile = env.escapeMenu.FindChildTraverse('GlamourHeroTile_chrono') as MockPanel;
    expect(chronoTile).not.toBeNull();
    const chronoImg = env.escapeMenu.FindChildTraverse('GlamourHeroImg_chrono') as MockPanel;
    expect(chronoImg.imageSrc).toBe('s2r://panorama/images/heroes/chrono_card_psd.vtex');

    // 1b. Click Abrams's portrait -> opens Abrams Detail Picker with separate Skin + SFX sections
    const atlasTileAll = env.escapeMenu.FindChildTraverse('GlamourHeroTile_atlas') as MockPanel;
    atlasTileAll.trigger('onactivate');
    expect(ui.getSelectedHeroSlug()).toBe('atlas');

    const skinBtn = env.escapeMenu.FindChildTraverse('GlamourSkinBtn_atlas_abrams_skin') as MockPanel;
    const audioBtn = env.escapeMenu.FindChildTraverse('GlamourAudioBtn_atlas_ed_sfx') as MockPanel;
    expect(skinBtn).not.toBeNull();
    expect(audioBtn).not.toBeNull();

    // Select skin mod -> sends slot: "skin"
    skinBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_local_mod',
      heroSlug: 'atlas',
      modId: 'abrams_skin',
      slot: 'skin',
    });

    // Select audio mod -> sends slot: "audio"
    audioBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_local_mod',
      heroSlug: 'atlas',
      modId: 'ed_sfx',
      slot: 'audio',
    });

    // Live state_snapshot push updates selected state IN PLACE without destroying buttons (preserves scroll!)
    env.emitHtmlTitle(
      htmlPanel,
      'GLAMOUR:1:4:' + JSON.stringify(makeSnapshot('abrams_skin', 'ed_sfx', 1)),
    );
    expect(skinBtn.valid).toBe(true);
    expect(audioBtn.valid).toBe(true);
    expect(skinBtn.BHasClass('GlamourSelected')).toBe(true);
    expect(audioBtn.BHasClass('GlamourSelected')).toBe(true);
    const resetHeroBtn = env.escapeMenu.FindChildTraverse('GlamourResetHero_atlas') as MockPanel;
    expect(resetHeroBtn.style.visibility).toBe('visible');
    const genLabel = env.escapeMenu.FindChildTraverse('GlamourGenLabel') as MockPanel;
    expect(genLabel.text).not.toContain('AUDIO GEN');
    expect(env.dispatched).toContainEqual({
      eventName: 'CitadelConCommand',
      args: ['citadel_fake_number_of_games_played 1'],
    });

    // Unsafe mod click is blocked locally and does not replace last command
    const unsafeBtn = env.escapeMenu.FindChildTraverse('GlamourSkinBtn_atlas_bad_mod') as MockPanel;
    const urlCountBeforeUnsafe = htmlPanel.urls.length;
    unsafeBtn.trigger('onactivate');
    expect(htmlPanel.urls.length).toBe(urlCountBeforeUnsafe);

    // Back button returns cleanly to the Hero Portrait Grid
    const backBtn = env.escapeMenu.FindChildTraverse('GlamourBackBtn') as MockPanel;
    backBtn.trigger('onactivate');
    expect(ui.getSelectedHeroSlug()).toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_atlas')).not.toBeNull();

    // 2. Current Match tab: Hero portrait, Trust Peer, Mute SFX, Hide Skin, Flag NSFW, 2-step Reconnect
    ui.selectTab('match');
    const peerImg = env.escapeMenu.FindChildTraverse('GlamourPeerImg_peer_1__nano') as MockPanel;
    expect(peerImg.imageSrc).toBe('s2r://panorama/images/heroes/nano_card_psd.vtex');

    // Blocked peer with missedWindow=true must NOT show LATE or ReconnectBox!
    const blockedReconBox = env.escapeMenu.FindChildTraverse('GlamourReconnectBox') as MockPanel;
    expect(blockedReconBox.style.visibility).toBe('collapse');
    const blockedMissedTag = env.escapeMenu.FindChildTraverse('GlamourPeerMissed_peer_1__nano') as MockPanel;
    expect(blockedMissedTag.style.visibility).toBe('collapse');

    const trustBtn = env.escapeMenu.FindChildTraverse('GlamourTrust_peer_1__nano') as MockPanel;
    expect(trustBtn.BHasClass('GlamourActionTrustPrompt')).toBe(true);
    trustBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'peer_1',
      trusted: true,
    });

    const muteBtn = env.escapeMenu.FindChildTraverse('GlamourMute_peer_1__nano') as MockPanel;
    muteBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'peer_1',
      muted: true,
    });

    const hideBtn = env.escapeMenu.FindChildTraverse('GlamourHide_peer_1__nano') as MockPanel;
    hideBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'peer_1',
      hidden: true,
    });

    const flagBtn = env.escapeMenu.FindChildTraverse('GlamourFlag_peer_1__nano') as MockPanel;
    flagBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'flag_mod',
      sliceSha256: 'deadbeef01',
      reason: 'nsfw',
    });

    // 3. Settings tab: toggle split stranger Custom Skins & Custom Audio, Streamer Mode, Cache Cap 4096
    ui.selectTab('settings');
    expect(env.escapeMenu.FindChildTraverse('GlamourSet_allowStrangerUploads')).toBeNull();
    const strangerSkinsToggle = env.escapeMenu.FindChildTraverse(
      'GlamourSet_allowStrangerCustomSkins',
    ) as MockPanel;
    strangerSkinsToggle.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: { allowStrangerCustomSkins: true },
    });

    const strangerAudioToggle = env.escapeMenu.FindChildTraverse(
      'GlamourSet_allowStrangerCustomAudio',
    ) as MockPanel;
    strangerAudioToggle.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: { allowStrangerCustomAudio: true },
    });

    const streamerToggle = env.escapeMenu.FindChildTraverse(
      'GlamourSet_streamerSfwOnly',
    ) as MockPanel;
    streamerToggle.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: { streamerSfwOnly: true },
    });

    const cache4gb = env.escapeMenu.FindChildTraverse('GlamourSet_cacheCapMb_4096') as MockPanel;
    cache4gb.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: { cacheCapMb: 4096 },
    });

    // Per-hero sharing lives strictly inside each hero's page under My Mods (not Settings)
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroPrefsHeader')).toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroPreferLocal_atlas')).toBeNull();

    ui.selectTab('solo');
    ui.selectHeroDetail('atlas');
    const detailShareBtn = env.escapeMenu.FindChildTraverse(
      'GlamourDetailShare_atlas',
    ) as MockPanel;
    const seeOthersBtn = env.escapeMenu.FindChildTraverse(
      'GlamourDetailSeeOthers_atlas',
    ) as MockPanel;
    expect(detailShareBtn.BHasClass('GlamourOn')).toBe(true);
    expect(seeOthersBtn.BHasClass('GlamourOn')).toBe(true);

    seeOthersBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: {
        perHeroPreferLocal: { atlas: true },
      },
    });

    detailShareBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: {
        perHeroShare: { atlas: false },
      },
    });

    // 4. Reconnect to Load requires 2 clicks so stray clicks never disconnect mid-match
    env.emitHtmlTitle(
      htmlPanel,
      'GLAMOUR:1:5:' + JSON.stringify(makeSnapshot('abrams_skin', 'ed_sfx', 1, true, 'Loaded')),
    );
    ui.selectTab('match');
    expect(blockedReconBox.style.visibility).toBe('visible');
    const reconBtn1 = env.escapeMenu.FindChildTraverse('GlamourReconnectBtn') as MockPanel;
    reconBtn1.trigger('onactivate');
    expect(
      env.dispatched.some(
        (d) => d.eventName === 'CitadelConCommand' && d.args[0] === 'disconnect',
      ),
    ).toBe(false);

    const reconBtn2 = env.escapeMenu.FindChildTraverse('GlamourReconnectBtn') as MockPanel;
    reconBtn2.trigger('onactivate');
    expect(env.dispatched).toContainEqual({
      eventName: 'CitadelConCommand',
      args: ['disconnect'],
    });
    expect(ui.isOpen()).toBe(false);
  });

  it('supports Global universal packs view with 1-click Enable All / Disable All / partial toggles and in-place updates', () => {
    const { env, ui, htmlPanel } = setupUiEnv();

    const makeGlobalSnap = (edActive: number, clothActive: number, globalAudioActive?: boolean) => ({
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
          globalAudioActive,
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

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:3:${JSON.stringify(makeGlobalSnap(44, 0))}`);
    ui.open();

    // Jump banner appears on Hero Grid and switches into Global Packs view
    const jumpBanner = env.escapeMenu.FindChildTraverse('GlamourGlobalJumpBanner') as MockPanel;
    expect(jumpBanner).not.toBeNull();
    jumpBanner.trigger('onactivate');
    expect(ui.getHeroFilter()).toBe('global');

    // Ed Edd n Eddy is ALL ON -> Disable All is visible, Enable All collapsed
    const edOnBtn = env.escapeMenu.FindChildTraverse('GlamourGlobalOn_pack:ed44') as MockPanel;
    const edOffBtn = env.escapeMenu.FindChildTraverse('GlamourGlobalOff_pack:ed44') as MockPanel;
    expect(edOnBtn.style.visibility).toBe('collapse');
    expect(edOffBtn.style.visibility).toBe('visible');

    // Clicking Disable All emits select_global_pack { packId: 'pack:ed44', enabled: false }
    edOffBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_global_pack',
      packId: 'pack:ed44',
      enabled: false,
    });

    // Clicking Enable All on turned-off visual pack emits enabled: true
    const clothOnBtn = env.escapeMenu.FindChildTraverse('GlamourGlobalOn_pack:cloth38') as MockPanel;
    expect(clothOnBtn.style.visibility).toBe('visible');
    clothOnBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_global_pack',
      packId: 'pack:cloth38',
      enabled: true,
    });

    // Partial update patches card in-place without rebuilding DOM: both All On and All Off visible
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:4:${JSON.stringify(makeGlobalSnap(43, 38))}`);
    const edStatus = env.escapeMenu.FindChildTraverse('GlamourGlobalStatus_pack:ed44') as MockPanel;
    expect(edStatus.text).toBe('43/44 ON');
    expect(edOnBtn.style.visibility).toBe('visible');
    expect(edOffBtn.style.visibility).toBe('visible');

    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:5:${JSON.stringify(makeGlobalSnap(0, 38, true))}`);
    expect(edStatus.text).toBe('GLOBAL AUDIO ON');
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

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:3:${JSON.stringify(makeReloadSnap('dl_hideout', true, false))}`);
    ui.open();
    ui.selectHeroDetail('nano');

    // Hidden before any skin change
    const banner = env.escapeMenu.FindChildTraverse('GlamourSkinReloadBanner') as MockPanel;
    expect(banner.style.visibility).toBe('collapse');

    // Visible once pendingSkinReload turns true in solo Hideout
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:4:${JSON.stringify(makeReloadSnap('dl_hideout', true, true))}`);
    expect(banner.style.visibility).toBe('visible');
    const txt = env.escapeMenu.FindChildTraverse('GlamourSkinReloadText') as MockPanel;
    expect(txt.text).toContain('Hideout');

    const applyBtn = env.escapeMenu.FindChildTraverse('GlamourApplySkinNowBtn') as MockPanel;
    applyBtn.trigger('onactivate');
    expect(ui.isOpen()).toBe(false);
    expect(env.dispatched).toContainEqual({ eventName: 'CitadelConCommand', args: ['gameui_hide'] });
    expect(env.dispatched).toContainEqual({ eventName: 'CitadelConCommand', args: ['map dl_hideout'] });

    // In Hero Sandbox, triggers native CitadelStartHeroTesting(false)
    env.dispatched.length = 0;
    ui.open();
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:5:${JSON.stringify(makeReloadSnap('new_player_basics', true, true))}`,
    );
    expect(txt.text).toContain('Sandbox');
    applyBtn.trigger('onactivate');
    expect(env.dispatched).toContainEqual({ eventName: 'CitadelStartHeroTesting', args: [false] });

    // Never visible in a live match
    ui.open();
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:6:${JSON.stringify(makeReloadSnap('start', false, true, true))}`);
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

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:3:${JSON.stringify(snap)}`);
    ui.open();

    // Abrams (only active universal pack) is NOT counted under Modded; only McGinnis is.
    expect(ui.getHeroFilter()).toBe('modded');
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_atlas')).toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_forge')).not.toBeNull();

    // A hero with a mod on and sharing off says so on its tile.
    const forgeBadge = env.escapeMenu.FindChildTraverse('GlamourTileBadge_forge') as MockPanel;
    const sharedText = forgeBadge.text;
    expect(sharedText).not.toBe('NOT SHARED');
    snap.settings.perHeroShare = { forge: false } as Record<string, boolean>;
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:4:${JSON.stringify(snap)}`);
    expect(forgeBadge.text).toBe('NOT SHARED');
    snap.settings.perHeroShare = {};
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:5:${JSON.stringify(snap)}`);
    expect(forgeBadge.text).toBe(sharedText);

    // Open McGinnis detail -> direct mount hint, LOCAL ONLY clickable badge, BLOCKED non-clickable badge.
    ui.selectHeroDetail('forge');
    const skinHint = env.escapeMenu.FindChildTraverse('GlamourSlotHint_skin') as MockPanel;
    expect(skinHint.text).toContain('restarting Deadlock');

    const localOnlyTag = env.escapeMenu.FindChildTraverse('GlamourSkinBtn_loc_forge_pak09_big') as MockPanel;
    expect(localOnlyTag).not.toBeNull();
    expect(localOnlyTag.text).toBe('LOCAL ONLY · 48 MiB');
    const localOnlyReason = env.escapeMenu.FindChildTraverse(
      'GlamourSkinBtn_reason_forge_pak09_big',
    ) as MockPanel;
    expect(localOnlyReason).not.toBeNull();
    expect(localOnlyReason.text).toContain('48.0 MiB');
    expect(localOnlyReason.text).toContain('locally for you');

    const localOnlyBtn = env.escapeMenu.FindChildTraverse('GlamourSkinBtn_forge_pak09_big') as MockPanel;
    localOnlyBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_local_mod',
      heroSlug: 'forge',
      modId: 'pak09_big',
      slot: 'skin',
    });

    // Settings stays uncluttered (no per-hero sharing list)
    ui.selectTab('settings');
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroPref_forge')).toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroPref_atlas')).toBeNull();
    ui.selectTab('solo');

    const corruptTag = env.escapeMenu.FindChildTraverse('GlamourSkinBtn_blk_forge_corrupt_skin') as MockPanel;
    expect(corruptTag).not.toBeNull();
    expect(corruptTag.text).toBe('BLOCKED');

    const sentCountBefore = htmlPanel.urls.length;
    const corruptBtn = env.escapeMenu.FindChildTraverse('GlamourSkinBtn_forge_corrupt_skin') as MockPanel;
    corruptBtn.trigger('onactivate');
    expect(htmlPanel.urls.length).toBe(sentCountBefore);
  });

  it('patches Settings toggles in-place and renders Waiting/No-mod peers with working Allow button', () => {
    const { env, ui, htmlPanel } = setupUiEnv();
    const mkSnap = (hideNsfw: boolean, trusted: boolean) => ({
      connected: true,
      soundGen: 0,
      settings: {
        enabled: true,
        hideNsfw,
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
        inMatch: true,
        matchId: '151110530',
        localHeroSlug: 'atlas',
        currentMap: 'street_test',
        canQuickReloadSkin: false,
        pendingSkinReload: false,
        peers: [
          {
            peerId: 'win_friend',
            heroSlug: '',
            playerName: 'Player win_fr',
            modName: '',
            sliceSha256: '',
            status: 'Waiting',
            hidden: false,
            muted: false,
            trusted,
            nsfw: false,
            missedWindow: false,
          },
        ],
      },
    });

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:3:${JSON.stringify(mkSnap(true, false))}`);
    ui.open();

    // 1. Settings toggle preserves panel identity across snapshots and toggles live state cleanly.
    ui.selectTab('settings');
    const nsfwBtnBefore = env.escapeMenu.FindChildTraverse('GlamourSet_hideNsfw') as MockPanel;
    expect(nsfwBtnBefore).not.toBeNull();
    expect(nsfwBtnBefore.BHasClass('GlamourOn')).toBe(true);

    nsfwBtnBefore.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: { hideNsfw: false },
    });

    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:4:${JSON.stringify(mkSnap(false, false))}`);
    const nsfwBtnAfter = env.escapeMenu.FindChildTraverse('GlamourSet_hideNsfw') as MockPanel;
    expect(nsfwBtnAfter).toBe(nsfwBtnBefore); // patched in-place, not recreated!
    expect(nsfwBtnAfter.BHasClass('GlamourOn')).toBe(false);

    // Second click must read live value (false -> true), never stale closure!
    nsfwBtnAfter.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: { hideNsfw: true },
    });

    // 2. Waiting unconfirmed peer renders in This Match with Allow button working.
    ui.selectTab('match');
    const trustBtn = env.escapeMenu.FindChildTraverse('GlamourTrust_win_friend__') as MockPanel;
    expect(trustBtn).not.toBeNull();
    trustBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'win_friend',
      trusted: true,
    });
  });

  it('patches Match tab peers in-place without recreating DOM nodes and reads live click state', () => {
    const { env, ui, htmlPanel } = setupUiEnv();
    const baseSettings = {
      enabled: true,
      hideNsfw: true,
      streamerSfwOnly: false,
      allowStrangerUploads: false,
      vanillaWhenPeerUnmodded: false,
      maxDownloadWaitMs: 3500,
      cacheCapMb: 2048,
      perHeroShare: {},
      perHeroPreferLocal: {},
    };
    const mkMatchSnap = (
      peers: Array<Record<string, unknown>>,
      inMatch = true,
      matchId: string | null = '9001',
    ) => ({
      type: 'state_snapshot',
      connected: true,
      soundGen: 0,
      settings: baseSettings,
      localHeroes: [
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
      ],
      globalPacks: [],
      matchState: {
        inMatch,
        matchId,
        localHeroSlug: 'atlas',
        currentMap: 'street_test',
        canQuickReloadSkin: false,
        pendingSkinReload: false,
        peers,
      },
    });

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:3:${JSON.stringify(
        mkMatchSnap([
          {
            peerId: 'peer_1',
            heroSlug: 'nano',
            playerName: 'RivalPlayer',
            modName: 'Cyber Calico',
            sliceSha256: '',
            status: 'Blocked: Unverified Upload',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: false,
          },
        ]),
      )}`,
    );

    ui.open();
    ui.selectTab('match');

    const peerCard = env.escapeMenu.FindChildTraverse('GlamourPeer_peer_1__nano') as MockPanel;
    const statusBadge = env.escapeMenu.FindChildTraverse('GlamourPeerStatus_peer_1__nano') as MockPanel;
    const modLbl = env.escapeMenu.FindChildTraverse('GlamourPeerMod_peer_1__nano') as MockPanel;
    const missedTag = env.escapeMenu.FindChildTraverse('GlamourPeerMissed_peer_1__nano') as MockPanel;
    const hintLbl = env.escapeMenu.FindChildTraverse('GlamourPeerHint_peer_1__nano') as MockPanel;
    const reconBox = env.escapeMenu.FindChildTraverse('GlamourReconnectBox') as MockPanel;
    const trustBtn = env.escapeMenu.FindChildTraverse('GlamourTrust_peer_1__nano') as MockPanel;
    const trustLbl = env.escapeMenu.FindChildTraverse('GlamourTrustLbl_peer_1__nano') as MockPanel;
    const hideBtn = env.escapeMenu.FindChildTraverse('GlamourHide_peer_1__nano') as MockPanel;
    const hideLbl = env.escapeMenu.FindChildTraverse('GlamourHideLbl_peer_1__nano') as MockPanel;
    const muteBtn = env.escapeMenu.FindChildTraverse('GlamourMute_peer_1__nano') as MockPanel;
    const muteLbl = env.escapeMenu.FindChildTraverse('GlamourMuteLbl_peer_1__nano') as MockPanel;
    const flagBtn = env.escapeMenu.FindChildTraverse('GlamourFlag_peer_1__nano') as MockPanel;
    const flagLbl = env.escapeMenu.FindChildTraverse('GlamourFlagLbl_peer_1__nano') as MockPanel;

    expect(statusBadge.text).toBe('Custom Skin');
    expect(statusBadge.BHasClass('GlamourStatusInfo')).toBe(true);
    expect(statusBadge.BHasClass('GlamourStatusWarn')).toBe(false);
    expect(statusBadge.BHasClass('GlamourStatusBlocked')).toBe(false);
    expect(missedTag.style.visibility).toBe('collapse');
    expect(reconBox.style.visibility).toBe('collapse');
    expect(hintLbl.style.visibility).toBe('visible');
    expect(hintLbl.text).toBe('Custom Skin · Safety checked · 0 reports');
    expect(trustLbl.text).toBe('Load & Trust');
    expect(flagBtn.BHasClass('GlamourDisabled')).toBe(true);

    // Push updated peer state with same structural key (inMatch, matchId, peerId + heroSlug).
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:4:${JSON.stringify(
        mkMatchSnap([
          {
            peerId: 'peer_1',
            heroSlug: 'nano',
            playerName: 'RivalPlayer',
            modName: 'Cyber Calico v2',
            sliceSha256: 'cafebabe99',
            status: 'Loaded',
            hidden: true,
            muted: true,
            trusted: true,
            nsfw: false,
            missedWindow: true,
          },
        ]),
      )}`,
    );

    // DOM nodes must be preserved in-place (not destroyed/recreated).
    expect(env.escapeMenu.FindChildTraverse('GlamourPeer_peer_1__nano')).toBe(peerCard);
    expect(env.escapeMenu.FindChildTraverse('GlamourTrust_peer_1__nano')).toBe(trustBtn);
    expect(env.escapeMenu.FindChildTraverse('GlamourHide_peer_1__nano')).toBe(hideBtn);
    expect(env.escapeMenu.FindChildTraverse('GlamourMute_peer_1__nano')).toBe(muteBtn);
    expect(env.escapeMenu.FindChildTraverse('GlamourFlag_peer_1__nano')).toBe(flagBtn);
    expect(peerCard.valid).toBe(true);

    // All badges, labels, classes, and hints updated in-place.
    expect(statusBadge.text).toBe('Active');
    expect(statusBadge.BHasClass('GlamourStatusLoaded')).toBe(true);
    expect(statusBadge.BHasClass('GlamourStatusInfo')).toBe(false);
    expect(statusBadge.BHasClass('GlamourStatusWarn')).toBe(false);
    expect(modLbl.text).toBe('Cyber Calico v2');
    expect(missedTag.style.visibility).toBe('visible');
    expect(reconBox.style.visibility).toBe('visible');
    expect(hintLbl.style.visibility).toBe('collapse');
    expect(trustBtn.BHasClass('GlamourActionTrusted')).toBe(true);
    expect(trustBtn.BHasClass('GlamourActionTrustPrompt')).toBe(false);
    expect(trustLbl.text).toBe('Allowed');
    expect(hideBtn.BHasClass('GlamourActionActive')).toBe(true);
    expect(hideLbl.text).toBe('Show Skin');
    expect(muteBtn.BHasClass('GlamourActionActive')).toBe(true);
    expect(muteLbl.text).toBe('Unmute SFX');
    expect(flagBtn.BHasClass('GlamourDisabled')).toBe(false);

    // Click handlers must read LIVE peer state (not stale closure values from initial build).
    trustBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'peer_1',
      trusted: false,
    });
    hideBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'peer_1',
      hidden: false,
    });
    muteBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'peer_1',
      muted: false,
    });
    flagBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'flag_mod',
      sliceSha256: 'cafebabe99',
      reason: 'nsfw',
    });
    expect(env.escapeMenu.FindChildTraverse('GlamourPeer_peer_1__nano')).toBe(peerCard);
    expect(flagLbl.text).toBe('Reported');
    expect(flagBtn.BHasClass('GlamourDisabled')).toBe(true);

    // Adding a second peer changes structural key and rebuilds peer container cleanly.
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:5:${JSON.stringify(
        mkMatchSnap([
          {
            peerId: 'peer_1',
            heroSlug: 'nano',
            playerName: 'RivalPlayer',
            modName: 'Cyber Calico v2',
            sliceSha256: 'cafebabe99',
            status: 'Loaded',
            hidden: false,
            muted: false,
            trusted: true,
            nsfw: false,
            missedWindow: false,
          },
          {
            peerId: 'peer_2',
            heroSlug: 'atlas',
            playerName: 'SecondPeer',
            modName: 'Detective Abrams',
            sliceSha256: '11223344',
            status: 'Downloading',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: false,
          },
        ]),
      )}`,
    );
    expect(peerCard.valid).toBe(false);
    expect(env.escapeMenu.FindChildTraverse('GlamourPeer_peer_1__nano')).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourPeer_peer_2__atlas')).not.toBeNull();

    const quarantined = mkMatchSnap([{
      peerId: 'peer_1',
      heroSlug: 'nano',
      playerName: 'RivalPlayer',
      sliceSha256: 'cafebabe99',
      status: 'Blocked: Crash Quarantine',
      missedWindow: true,
    }]);
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:6:${JSON.stringify(quarantined)}`);
    const blocked = env.escapeMenu.FindChildTraverse('GlamourPeerMod_peer_1__nano') as MockPanel;
    expect(blocked.text).toContain('cafebabe');
    expect(blocked.text).toContain('Blocked mods');
    const reloadBox = env.escapeMenu.FindChildTraverse('GlamourReconnectBox') as MockPanel;
    expect(reloadBox.style.visibility).toBe('collapse');
    quarantined.matchState.pendingSkinReload = true;
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:7:${JSON.stringify(quarantined)}`);
    expect(reloadBox.style.visibility).toBe('visible');
    const reloadText = env.escapeMenu.FindChildTraverse('GlamourReconnectText') as MockPanel;
    expect(reloadText.text).toContain('Your skin');
  });

  it('displays concise LOCAL ONLY reasons from sliceByteSize and safetyReason with inline local explanation', () => {
    const { env, ui, htmlPanel } = setupUiEnv();
    const snap = {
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
          slug: 'forge',
          heroId: 7,
          displayName: 'McGinnis',
          installedMods: [
            {
              id: 'oversized_91',
              name: 'Mega Mecha Skin',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: false,
              skinSafetyOk: false,
              audioSafetyOk: true,
              localOnly: true,
              corrupt: false,
              sliceByteSize: 91 * 1024 * 1024,
              safetyReason: 'Slice 91.0 MiB exceeds 40 MiB online sync cap',
              nsfw: false,
            },
            {
              id: 'size_only_mod',
              name: 'Huge Model',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: false,
              localOnly: true,
              corrupt: false,
              sliceByteSize: 172 * 1024 * 1024,
              nsfw: false,
            },
            {
              id: 'tiny_no_reason',
              name: 'Tiny Local Mod',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: false,
              localOnly: true,
              corrupt: false,
              sliceByteSize: 2 * 1024 * 1024,
              nsfw: false,
            },
            {
              id: 'vram_heavy',
              name: '4K PBR Skin',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: false,
              localOnly: true,
              corrupt: false,
              sliceByteSize: 14 * 1024 * 1024,
              safetyReason: 'estimated hero texture VRAM 280 MiB exceeds 256 MiB cap',
              nsfw: false,
            },
            {
              id: 'raw_bytes_limit',
              name: 'Raw Byte Limit Skin',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: false,
              localOnly: true,
              corrupt: false,
              safetyReason: 'bundle size 180000000 bytes exceeds 167772160 byte limit',
              nsfw: false,
            },
            {
              id: 'long_audio',
              name: 'Extended Voice Pack',
              hasVisuals: false,
              hasAudio: true,
              safetyOk: false,
              skinSafetyOk: true,
              audioSafetyOk: false,
              localOnly: true,
              corrupt: false,
              safetyReason: 'audio loop 22s exceeds 15s cap',
              nsfw: false,
            },
          ],
          activeModId: null,
          activeSkinModId: null,
          activeAudioModId: null,
          shareEnabled: true,
          preferLocal: false,
        },
      ],
      globalPacks: [],
      matchState: {
        inMatch: false,
        matchId: null,
        localHeroSlug: 'forge',
        peers: [],
      },
    };

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:3:${JSON.stringify(snap)}`);

    ui.open();
    ui.selectHeroDetail('forge');

    const badge91 = env.escapeMenu.FindChildTraverse(
      'GlamourSkinBtn_loc_forge_oversized_91',
    ) as MockPanel;
    expect(badge91.text).toBe('LOCAL ONLY · 91 MiB');
    const reason91 = env.escapeMenu.FindChildTraverse(
      'GlamourSkinBtn_reason_forge_oversized_91',
    ) as MockPanel;
    expect(reason91.text).toContain('Slice 91.0 MiB exceeds 40 MiB online sync cap');
    expect(reason91.text).toContain('locally for you');

    const btn91 = env.escapeMenu.FindChildTraverse('GlamourSkinBtn_forge_oversized_91') as MockPanel;
    btn91.trigger('onmouseover');
    expect(env.dispatched).toContainEqual({
      eventName: 'CitadelUIShowTextTooltip',
      args: [btn91, reason91.text],
    });

    const badge172 = env.escapeMenu.FindChildTraverse(
      'GlamourSkinBtn_loc_forge_size_only_mod',
    ) as MockPanel;
    expect(badge172.text).toBe('LOCAL ONLY · 172 MiB');

    // Tiny sliceByteSize with missing safetyReason must NOT falsely claim exceeding 160 MiB cap!
    const badgeTiny = env.escapeMenu.FindChildTraverse(
      'GlamourSkinBtn_loc_forge_tiny_no_reason',
    ) as MockPanel;
    expect(badgeTiny.text).toBe('LOCAL ONLY');
    const reasonTiny = env.escapeMenu.FindChildTraverse(
      'GlamourSkinBtn_reason_forge_tiny_no_reason',
    ) as MockPanel;
    expect(reasonTiny.text).toBe('Not synced online · Still works locally for you.');

    // VRAM safety reason must NOT be misformatted as the 14 MiB compressed file size!
    const badgeVram = env.escapeMenu.FindChildTraverse(
      'GlamourSkinBtn_loc_forge_vram_heavy',
    ) as MockPanel;
    expect(badgeVram.text).toBe('LOCAL ONLY · VRAM 280 MiB');

    // validator.rs:205 raw byte limit reason formats cleanly as MiB!
    const badgeBytes = env.escapeMenu.FindChildTraverse(
      'GlamourSkinBtn_loc_forge_raw_bytes_limit',
    ) as MockPanel;
    expect(badgeBytes.text).toBe('LOCAL ONLY · 172 MiB');
    const reasonBytes = env.escapeMenu.FindChildTraverse(
      'GlamourSkinBtn_reason_forge_raw_bytes_limit',
    ) as MockPanel;
    expect(reasonBytes.text).toContain('Bundle 172 MiB exceeds 160 MiB');

    const audioBadge = env.escapeMenu.FindChildTraverse(
      'GlamourAudioBtn_loc_forge_long_audio',
    ) as MockPanel;
    expect(audioBadge.text).toBe('LOCAL ONLY · audio loop 22s exceeds 15s cap');
    const audioReason = env.escapeMenu.FindChildTraverse(
      'GlamourAudioBtn_reason_forge_long_audio',
    ) as MockPanel;
    expect(audioReason.text).toContain('audio loop 22s exceeds 15s cap');
    expect(audioReason.text).toContain('locally for you');
  });

  it('filters heroes and installed mods live in My Mods -> All and preserves TextEntry across snapshots', () => {
    const { env, ui, htmlPanel } = setupUiEnv();
    const mkSnap = (extraHeroes: Array<Record<string, unknown>> = []) => ({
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
          slug: 'atlas',
          heroId: 6,
          displayName: 'Abrams',
          installedMods: [
            {
              id: 'detective',
              name: 'Detective Abrams',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: true,
              nsfw: false,
            },
          ],
          activeModId: 'detective',
          activeSkinModId: 'detective',
          activeAudioModId: null,
          shareEnabled: true,
          preferLocal: false,
        },
        {
          slug: 'nano',
          heroId: 16,
          displayName: 'Calico',
          installedMods: [
            {
              id: 'cyber',
              name: 'Cyber Calico',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: true,
              nsfw: false,
            },
          ],
          activeModId: null,
          activeSkinModId: null,
          activeAudioModId: null,
          shareEnabled: true,
          preferLocal: false,
        },
        {
          slug: 'chrono',
          heroId: 10,
          displayName: 'Paradox',
          installedMods: [],
          activeModId: null,
          activeSkinModId: null,
          activeAudioModId: null,
          shareEnabled: true,
          preferLocal: false,
        },
        ...extraHeroes,
      ],
      globalPacks: [],
      matchState: { inMatch: false, matchId: null, localHeroSlug: null, peers: [] },
    });

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:3:${JSON.stringify(mkSnap())}`);
    ui.open();

    // Search bar only appears in My Mods -> All, not Modded
    expect(ui.getHeroFilter()).toBe('modded');
    expect(env.escapeMenu.FindChildTraverse('GlamourAllSearchInput')).toBeNull();

    ui.setHeroFilter('all');
    const searchInput = env.escapeMenu.FindChildTraverse('GlamourAllSearchInput') as MockPanel;
    const clearBtn = env.escapeMenu.FindChildTraverse('GlamourAllSearchClear') as MockPanel;
    const placeholder = env.escapeMenu.FindChildTraverse('GlamourAllSearchPlaceholder') as MockPanel;
    expect(searchInput).not.toBeNull();
    expect(searchInput.paneltype).toBe('TextEntry');
    expect(searchInput.acceptsinput).toBe(true);
    expect(searchInput.maxChars).toBe(64);
    expect(clearBtn.style.visibility).toBe('collapse');
    expect(placeholder.style.visibility).toBe('visible');

    // Filter by installed mod name (case-insensitive)
    searchInput.text = 'CyBeR';
    searchInput.trigger('ontextentrychange');
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_nano')).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_atlas')).toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_chrono')).toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourSearchMod_nano_cyber')).not.toBeNull();
    expect(clearBtn.style.visibility).toBe('visible');
    expect(placeholder.style.visibility).toBe('collapse');

    // Snapshot refresh preserves TextEntry instance (no blur/recreate) and keeps filter active
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:4:${JSON.stringify(
        mkSnap([
          {
            slug: 'wraith',
            heroId: 20,
            displayName: 'Wraith',
            installedMods: [
              {
                id: 'cyber_wraith',
                name: 'Cyber Wraith',
                hasVisuals: true,
                hasAudio: false,
                safetyOk: true,
                nsfw: false,
              },
            ],
            activeModId: null,
            activeSkinModId: null,
            activeAudioModId: null,
            shareEnabled: true,
            preferLocal: false,
          },
        ]),
      )}`,
    );
    expect(env.escapeMenu.FindChildTraverse('GlamourAllSearchInput')).toBe(searchInput);
    expect(searchInput.valid).toBe(true);
    expect(searchInput.text).toBe('CyBeR');
    expect(ui.getAllSearchQuery()).toBe('CyBeR');
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_nano')).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_wraith')).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_atlas')).toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourSearchMod_wraith_cyber_wraith')).not.toBeNull();

    // Filter by hero slug ("chrono" -> Paradox)
    searchInput.text = 'chrono';
    searchInput.trigger('ontextentrychange');
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_chrono')).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_nano')).toBeNull();

    // Filter by hero display name ("abrams")
    searchInput.text = 'abrams';
    searchInput.trigger('ontextentrychange');
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_atlas')).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_chrono')).toBeNull();

    // Clear button resets query and restores full roster while preserving TextEntry node
    clearBtn.trigger('onactivate');
    expect(env.escapeMenu.FindChildTraverse('GlamourAllSearchInput')).toBe(searchInput);
    expect(searchInput.text).toBe('');
    expect(ui.getAllSearchQuery()).toBe('');
    expect(clearBtn.style.visibility).toBe('collapse');
    expect(placeholder.style.visibility).toBe('visible');
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_atlas')).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_nano')).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_chrono')).not.toBeNull();
    expect(env.escapeMenu.FindChildTraverse('GlamourHeroTile_wraith')).not.toBeNull();
  });

  it('allows only the blocked layer and updates the same card without changing trust', () => {
    const { env, ui, bridge, htmlPanel } = setupUiEnv();
    const skin = 'a'.repeat(64);
    const audio = 'b'.repeat(64);
    const blocked = 'Blocked: Crash Quarantine';
    const show = (seq: number, status: string, audioStatus: string, hashes: string[], audioHash = audio) => {
      const peer = {
        peerId: 'player', heroSlug: 'nano', trusted: true, status, audioStatus,
        sliceSha256: skin, audioLayerHash: audioHash, audioLayerName: 'Bell',
      };
      const snapshot = {
        type: 'state_snapshot', data: {
          connected: true, settings: { quarantinedHashes: hashes },
          matchState: { inMatch: true, peers: [peer] },
        },
      };
      env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:${seq}:${JSON.stringify(snapshot)}`);
    };
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    show(2, blocked, blocked, [skin, audio]);
    ui.open();
    ui.selectTab('match');
    const button = env.escapeMenu.FindChildTraverse('GlamourTrust_player__nano') as MockPanel;
    const label = env.escapeMenu.FindChildTraverse('GlamourTrustLbl_player__nano') as MockPanel;
    expect(label.text).toBe('Allow again');
    button.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({ cmd: 'unquarantine_hash', hash: skin });
    show(3, 'Loaded', blocked, [audio.toUpperCase()]);
    expect(label.text).toBe('Allow again');
    button.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({ cmd: 'unquarantine_hash', hash: audio });
    show(4, 'Loaded', 'Loaded', []);
    expect(env.escapeMenu.FindChildTraverse('GlamourTrust_player__nano')).toBe(button);
    expect(label.text).toBe('Allowed');
    expect(bridge.sendCommand({ cmd: 'unquarantine_hash', hash: audio })).toBe(false);
    const before = htmlPanel.urls.length;
    show(5, 'Loaded', blocked, [skin]);
    expect(label.text).toBe('Blocked');
    button.trigger('onactivate');
    show(6, 'Loaded', blocked, ['short'], 'short');
    button.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(htmlPanel.urls).toHaveLength(before);

    show(7, 'Loaded', blocked, [audio]);
    bridge.sendCommand({ cmd: 'request_state' });
    button.trigger('onactivate');
    show(8, 'Loaded', 'Loaded', []);
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({ cmd: 'request_state' });
  });

  it('explains partial, late and unnamed audio states on the same card', () => {
    const { env, ui, htmlPanel } = setupUiEnv();
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    const show = (seq: number, status: string, audioStatus?: string, missedWindow = false) => {
      const peer = { peerId: 'player', heroSlug: 'familiar', modName: 'Moon', status, audioStatus, missedWindow };
      const snapshot = { type: 'state_snapshot', connected: true, matchState: { inMatch: true, peers: [peer] } };
      env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:${seq}:${JSON.stringify(snapshot)}`);
    };
    show(2, 'Loaded (partial)', 'Blocked: Hash Mismatch');
    ui.open();
    ui.selectTab('match');
    const panel = (id: string) => env.escapeMenu.FindChildTraverse(`GlamourPeer${id}_player__familiar`) as MockPanel;
    const badge = panel('Status');
    const hint = panel('Hint');
    expect(badge.text).toBe('Partly loaded');
    expect(badge.BHasClass('GlamourStatusWarn')).toBe(true);
    expect(hint.text).toBe('Some files didn’t fit.');
    expect(hint.style.visibility).toBe('visible');
    expect(panel('Mod').text).toBe('Moon + Audio (File did not match)');
    show(3, 'Vanilla fallback', undefined, true);
    expect(badge.text).toBe('Ready next match');
    expect(hint.style.visibility).toBe('collapse');
    show(4, 'Loaded', 'future_status');
    expect(panel('Mod').text).toBe('Moon + Audio (Unavailable)');
    show(5, 'Blocked: Oversized');
    expect(badge.text).toBe('Too large to share');
    show(6, 'Static Mode (Needs WinFsp)');
    expect(badge.text).toBe('Needs WinFsp');
  });

  it('shows upload failures by hero and offers retry only for a failed upload', () => {
    const { env, ui, htmlPanel } = setupUiEnv();
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    const show = (seq: number, label: string, active = false) => {
      const syncProgress = { active, completed: 0, total: 2, label };
      const snapshot = { type: 'state_snapshot', connected: true, syncProgress };
      env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:${seq}:${JSON.stringify(snapshot)}`);
    };
    show(2, 'Sync failed for familiar — Layer exceeds 160 MiB.');
    ui.open();
    const status = env.escapeMenu.FindChildTraverse('GlamourStatusText') as MockPanel;
    const retry = env.escapeMenu.FindChildTraverse('GlamourRetrySync') as MockPanel;
    expect(status.text).toBe('Rem · Too large to share');
    expect(retry.style.visibility).toBe('collapse');
    show(3, 'Sync failed for familiar — Upload rate limited. Retry later.');
    expect(status.text).toBe('Rem · Too many uploads. Try later.');
    expect(retry.style.visibility).toBe('collapse');
    show(4, 'Sync failed for familiar — Upload failed. Retry sync., nano — Blocked by the server.');
    expect(status.text).toBe('Rem · Upload failed (+1)');
    status.trigger('onmouseover');
    expect(env.dispatched).toContainEqual({
      eventName: 'CitadelUIShowTextTooltip', args: [status, 'Rem · Upload failed\nCalico · Server blocked upload'],
    });
    expect(retry.style.visibility).toBe('visible');
    retry.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({ cmd: 'rescan_library' });
    expect(status.text).toBe('Retrying upload...');
    expect(retry.style.visibility).toBe('collapse');
  });

  it('updates the audio restart note in place for packs, hero audio and match sound controls', () => {
    const { env, ui, htmlPanel } = setupUiEnv();
    const note = 'Some sounds will switch after you restart Deadlock.';
    const send = (seq: number, audioRestartPending?: boolean, empty = false) => {
      const snapshot = {
        type: 'state_snapshot',
        audioRestartPending,
        localHeroes: empty ? [] : [{ slug: 'familiar', displayName: 'Rem' }],
        globalPacks: empty ? [] : [{ packId: 'sfx', name: 'Sounds', heroCount: 2, hasAudio: true }],
        matchState: { inMatch: true, peers: [] },
      };
      env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:${seq}:${JSON.stringify(snapshot)}`);
    };
    send(1);
    ui.open();
    ui.setHeroFilter('global');
    const packs = env.escapeMenu.FindChildTraverse('GlamourSoloAudioRestart') as MockPanel;
    const match = env.escapeMenu.FindChildTraverse('GlamourMatchAudioRestart') as MockPanel;
    const settings = env.escapeMenu.FindChildTraverse('GlamourSettingsAudioRestart') as MockPanel;
    expect(packs.style.visibility).toBe('collapse');
    expect(match.style.visibility).toBe('collapse');
    expect(settings.style.visibility).toBe('collapse');
    send(2, true);
    expect(packs.style.visibility).toBe('visible');
    expect(packs.text).toBe(note);
    expect(match.style.visibility).toBe('visible');
    expect(match.text).toBe(note);
    expect(settings.style.visibility).toBe('visible');
    expect(settings.text).toBe(note);

    ui.selectHeroDetail('familiar');
    const hint = env.escapeMenu.FindChildTraverse('GlamourSlotHint_audio') as MockPanel;
    expect(hint.text).toBe(note);
    expect(env.escapeMenu.FindChildTraverse('GlamourSoloAudioRestart')).toBeNull();
    send(3, false);
    expect(hint.text).not.toBe(note);
    expect(match.style.visibility).toBe('collapse');
    send(4, true);
    expect(hint.text).toBe(note);
    send(5);
    expect(hint.text).not.toBe(note);
    expect(match.style.visibility).toBe('collapse');
    expect(settings.style.visibility).toBe('collapse');
    send(6, true, true);
    const empty = env.escapeMenu.FindChildTraverse('GlamourSoloAudioRestart') as MockPanel;
    expect(empty.text).toBe(note);
    send(7, false, true);
    expect(empty.style.visibility).toBe('collapse');
  });

  it('shows live syncProgress in footer and toggles Windows direct-mount banner by mountMode', () => {
    const { env, ui, htmlPanel } = setupUiEnv();
    const mkSnap = (opts: {
      mountMode?: string | null;
      syncProgress?: { active: boolean; completed: number; total: number; label?: string | null } | null;
      enabled?: boolean;
    }) => ({
      type: 'state_snapshot',
      connected: true,
      soundGen: 0,
      ...(opts.mountMode !== undefined ? { mountMode: opts.mountMode } : {}),
      ...(opts.syncProgress !== undefined ? { syncProgress: opts.syncProgress } : {}),
      settings: {
        enabled: opts.enabled ?? true,
        hideNsfw: true,
        streamerSfwOnly: false,
        allowStrangerUploads: false,
        vanillaWhenPeerUnmodded: false,
        maxDownloadWaitMs: 3500,
        cacheCapMb: 2048,
        perHeroShare: {},
        perHeroPreferLocal: {},
      },
      localHeroes: [],
      globalPacks: [],
      matchState: { inMatch: false, matchId: null, localHeroSlug: null, peers: [] },
    });

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:3:${JSON.stringify(
        mkSnap({
          mountMode: 'direct',
          syncProgress: { active: true, completed: 2, total: 5, label: 'Freddy Fazbear' },
        }),
      )}`,
    );
    ui.open();

    const statusText = env.escapeMenu.FindChildTraverse('GlamourStatusText') as MockPanel;
    const foot = env.escapeMenu.FindChildTraverse('GlamourFoot') as MockPanel;
    const directBanner = env.escapeMenu.FindChildTraverse('GlamourDirectMountBanner') as MockPanel;
    const directText = env.escapeMenu.FindChildTraverse('GlamourDirectMountText') as MockPanel;

    // Active sync progress with label + direct mount banner visible
    expect(statusText.text).toBe('Syncing 2/5 · Freddy Fazbear');
    expect(foot.BHasClass('GlamourFootSyncing')).toBe(true);
    expect(directBanner.style.visibility).toBe('visible');
    expect(directText.text).toBe(
      'Static mount mode (WinFsp driver inactive): live hot-swap & peer mods require WinFsp. Re-run the Glamour Windows installer (-setup.exe) or install WinFsp from Glamour Health.',
    );

    // Active sync progress without label + fuse hides direct banner
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:4:${JSON.stringify(
        mkSnap({
          mountMode: 'fuse',
          syncProgress: { active: true, completed: 3, total: 5, label: null },
        }),
      )}`,
    );
    expect(statusText.text).toBe('Syncing 3/5');
    expect(directBanner.style.visibility).toBe('collapse');

    // Sync progress inactive restores normal footer status; webdav hides direct banner
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:5:${JSON.stringify(
        mkSnap({
          mountMode: 'webdav',
          syncProgress: { active: false, completed: 5, total: 5, label: 'Done' },
        }),
      )}`,
    );
    expect(statusText.text).toBe('Ready · Live Sync On');
    expect(foot.BHasClass('GlamourFootSyncing')).toBe(false);
    expect(directBanner.style.visibility).toBe('collapse');

    // mountMode 'none' and omitted hide banner; total=0 or null syncProgress keeps normal footer
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:6:${JSON.stringify(
        mkSnap({
          mountMode: 'none',
          syncProgress: { active: true, completed: 0, total: 0, label: 'Empty' },
        }),
      )}`,
    );
    expect(statusText.text).toBe('Ready · Live Sync On');
    expect(directBanner.style.visibility).toBe('collapse');

    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:7:${JSON.stringify(mkSnap({ syncProgress: null, enabled: false }))}`,
    );
    expect(statusText.text).toBe('Ready · Sync Paused');
    expect(directBanner.style.visibility).toBe('collapse');

    // Rust pre-formatted syncProgress labels must NOT duplicate "Syncing X/Y · Syncing X/Y..."
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:8:${JSON.stringify(
        mkSnap({
          mountMode: 'fuse',
          syncProgress: {
            active: true,
            completed: 2,
            total: 44,
            label: 'Synced 2/44 (Detective Abrams)',
          },
        }),
      )}`,
    );
    expect(statusText.text).toBe('Synced 2/44 (Detective Abrams)');
  });

  it('survives same-tick hot-reload when DeleteAsync(0) is deferred to the next frame (PAN-C2)', () => {
    const env = createMockPanoramaEnv({ deferDeleteAsync: true });
    const g = globalThis as Record<string, unknown>;
    g.$ = env.api;
    g.GlamourConfig = {
      bridgeUrl: 'https://glamour.example/bridge.html',
      port: 38471,
      token: 'tok-hot',
    };

    try {
      const first = bootstrapGlamour();
      env.hudRoot.AddClass('ShowEscapeMenu');
      first.ui.open();

      const oldRow = env.subOptions.FindChildTraverse('GlamourMenuRow') as MockPanel;
      const oldHost = env.escapeMenu.FindChildTraverse('GlamourHost') as MockPanel;
      const oldBridge = env.hudRoot.FindChildTraverse('GlamourBridgeHtml') as MockPanel;
      expect(oldRow).not.toBeNull();
      expect(oldHost).not.toBeNull();
      expect(oldBridge).not.toBeNull();

      // Hot-reload on the same frame BEFORE Source 2 executes DeleteAsync(0)!
      const second = bootstrapGlamour();
      second.ui.open();

      const newBtn = env.subOptions.FindChildTraverse('GlamourMenuButton') as MockPanel;
      const newHost = env.escapeMenu.FindChildTraverse('GlamourHost') as MockPanel;
      const newDrawer = env.escapeMenu.FindChildTraverse('GlamourDrawer') as MockPanel;
      const newBridge = env.hudRoot.FindChildTraverse('GlamourBridgeHtml') as MockPanel;
      expect(newBtn).not.toBeNull();
      expect(newHost).not.toBe(oldHost);
      expect(newBridge).not.toBe(oldBridge);

      // Next frame: Source 2 flushes deferred DeleteAsync(0) calls.
      env.flushDeferredDeletes();

      // Old panels are destroyed, while ALL new panels remain valid and bound!
      expect(oldRow.valid).toBe(false);
      expect(oldHost.valid).toBe(false);
      expect(oldBridge.valid).toBe(false);
      expect(newBtn.valid).toBe(true);
      expect(newHost.valid).toBe(true);
      expect(newDrawer.valid).toBe(true);
      expect(newBridge.valid).toBe(true);
      expect(env.subOptions.FindChildTraverse('GlamourMenuButton')).toBe(newBtn);
      expect(env.escapeMenu.FindChildTraverse('GlamourHost')).toBe(newHost);
      expect(env.hudRoot.FindChildTraverse('GlamourBridgeHtml')).toBe(newBridge);

      second.cleanup();
      env.flushDeferredDeletes();
    } finally {
      delete g.$;
      delete g.GlamourConfig;
    }
  });

  it('handles speculative multi-slot peers, Blocked: Streamer SFW, cmd_ack Saving->Saved notices, Global Pack mini-toggles, direct-mode Apply Skin Now hiding, Matching Mods global active pill, and tooltip cleanup', () => {
    const { env, ui, htmlPanel } = setupUiEnv();
    const snap = {
      type: 'state_snapshot',
      connected: true,
      soundGen: 0,
      mountMode: 'direct',
      settings: {
        enabled: true,
        hideNsfw: true,
        streamerSfwOnly: true,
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
          installedMods: [
            {
              id: 'global:overhaul:atlas',
              name: 'Noir Cell-Shaded Hero Pack',
              hasVisuals: true,
              hasAudio: true,
              safetyOk: true,
              nsfw: false,
              packId: 'pack:overhaul18',
              packHeroCount: 18,
            },
          ],
          // Abrams locally overrides the pack -> not active on Abrams, but pack IS active on 15 other heroes!
          activeModId: null,
          activeSkinModId: null,
          activeAudioModId: null,
          shareEnabled: true,
          preferLocal: false,
        },
      ],
      globalPacks: [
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
          safetyOk: false,
          unsafeHeroCount: 2,
          nsfw: false,
          sourceKind: 'addons',
        },
      ],
      matchState: {
        inMatch: true,
        matchId: '555',
        localHeroSlug: 'atlas',
        currentMap: 'dl_hideout',
        canQuickReloadSkin: true,
        pendingSkinReload: true,
        peers: [
          {
            peerId: 'peer_spec',
            heroSlug: 'atlas',
            playerName: 'SpeculativePlayer',
            modName: 'Abrams Spec Mod',
            sliceSha256: 'aaaa1111',
            status: 'Loaded',
            hidden: false,
            muted: false,
            trusted: true,
            nsfw: false,
            missedWindow: false,
          },
          {
            peerId: 'peer_spec',
            heroSlug: 'nano',
            playerName: 'SpeculativePlayer',
            modName: 'Calico Spec Mod',
            sliceSha256: 'bbbb2222',
            status: 'Loaded',
            hidden: false,
            muted: false,
            trusted: true,
            nsfw: false,
            missedWindow: false,
          },
          {
            peerId: 'peer_sfw',
            heroSlug: 'haze',
            playerName: 'UnverifiedPlayer',
            modName: 'Sketchy Haze',
            sliceSha256: 'cccc3333',
            status: 'Blocked: Streamer SFW',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: true,
          },
        ],
      },
    };

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:3:${JSON.stringify(snap)}`);
    drainBridgeOutbound(env);

    ui.open();
    drainBridgeOutbound(env);

    // 1. PAN-M2: passive cmd_ack from request_state on open() MUST NOT flash "Saved"!
    const statusText = env.escapeMenu.FindChildTraverse('GlamourStatusText') as MockPanel;
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR:1:4:{"type":"cmd_ack","ok":true,"soundGen":0}');
    expect(statusText.text).toBe('Ready · Live Sync On');

    // 2. PAN-L3: footer counts unique Loaded peers ("1 Player Synced", not 3 raw speculative rows!)
    const genLabel = env.escapeMenu.FindChildTraverse('GlamourGenLabel') as MockPanel;
    expect(genLabel.text).toBe('1 Player Synced');

    // 3. PAN-M5 effective getHeroFilter(): with only universal packs, defaults cleanly to 'global'
    expect(ui.getHeroFilter()).toBe('global');

    // 4. PAN-M4: Apply Skin Now banner stays collapsed in mountMode === 'direct'
    const reloadBanner = env.escapeMenu.FindChildTraverse('GlamourSkinReloadBanner') as MockPanel;
    expect(reloadBanner.style.visibility).toBe('collapse');

    // 5. PAN-M3 + PAN-H8: Global Pack LOCAL ONLY tag has hittest=true and Visuals/Audio mini-toggles
    //    display accurate asymmetric totals (15/18, 12/12) and toggle OFF cleanly when > 0 active!
    const localOnlyBadge = env.escapeMenu.FindChildTraverse(
      'GlamourGlobalLocalOnly_pack:overhaul18',
    ) as MockPanel;
    expect(localOnlyBadge).not.toBeNull();
    expect(localOnlyBadge.hittest).toBe(true);
    localOnlyBadge.trigger('onmouseover');
    expect(
      env.dispatched.some(
        (d) =>
          d.eventName === 'CitadelUIShowTextTooltip' &&
          d.args[0] === localOnlyBadge &&
          String(d.args[1]).includes('2 hero slice(s)'),
      ),
    ).toBe(true);

    const skinLbl = env.escapeMenu.FindChildTraverse('GlamourGlobalSkinLbl_pack:overhaul18') as MockPanel;
    const audioLbl = env.escapeMenu.FindChildTraverse('GlamourGlobalAudioLbl_pack:overhaul18') as MockPanel;
    expect(skinLbl.text).toBe('Visuals: 15/18');
    expect(audioLbl.text).toBe('Audio: 12/12');

    const skinToggle = env.escapeMenu.FindChildTraverse('GlamourGlobalSkin_pack:overhaul18') as MockPanel;
    skinToggle.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_global_pack',
      packId: 'pack:overhaul18',
      enabled: false,
      slot: 'skin',
    });

    const audioToggle = env.escapeMenu.FindChildTraverse('GlamourGlobalAudio_pack:overhaul18') as MockPanel;
    audioToggle.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'select_global_pack',
      packId: 'pack:overhaul18',
      enabled: false,
      slot: 'audio',
    });

    // 6. PAN-M5 Matching Mods universal pack shows ACTIVE from state.globalPacks even when hero overrides it
    ui.setHeroFilter('all');
    const searchInput = env.escapeMenu.FindChildTraverse('GlamourAllSearchInput') as MockPanel;
    searchInput.text = 'noir';
    searchInput.trigger('ontextentrychange');
    const matchedBtn = env.escapeMenu.FindChildTraverse(
      'GlamourSearchMod_atlas_global:overhaul:atlas',
    ) as MockPanel;
    expect(matchedBtn).not.toBeNull();
    expect(matchedBtn.BHasClass('GlamourSelected')).toBe(true);

    // 7. PAN-H6 + PAN-H4 + PAN-H7: Multi-slot speculative peers get distinct IDs & exact Report NSFW hash,
    //    and Blocked: Streamer SFW renders warn badge without LATE/ReconnectBox!
    ui.selectTab('match');
    const matchCount = env.escapeMenu.FindChildTraverse('GlamourMatchCount') as MockPanel;
    expect(matchCount.text).toBe('2 Players'); // unique peerIds: peer_spec + peer_sfw

    const sfwStatus = env.escapeMenu.FindChildTraverse('GlamourPeerStatus_peer_sfw__haze') as MockPanel;
    expect(sfwStatus.text).toBe('Blocked (Streamer SFW)');
    expect(sfwStatus.BHasClass('GlamourStatusWarn')).toBe(true);
    const sfwMissed = env.escapeMenu.FindChildTraverse('GlamourPeerMissed_peer_sfw__haze') as MockPanel;
    expect(sfwMissed.style.visibility).toBe('collapse');
    const reconBox = env.escapeMenu.FindChildTraverse('GlamourReconnectBox') as MockPanel;
    expect(reconBox.style.visibility).toBe('collapse');

    const flagNano = env.escapeMenu.FindChildTraverse('GlamourFlag_peer_spec__nano') as MockPanel;
    flagNano.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'flag_mod',
      sliceSha256: 'bbbb2222',
      reason: 'nsfw',
    });

    // 8. PAN-M2: user settings edit transitions "Saving..." -> "Saved" on cmd_ack { ok: true }!
    ui.selectTab('settings');
    const hideNsfwBtn = env.escapeMenu.FindChildTraverse('GlamourSet_hideNsfw') as MockPanel;
    hideNsfwBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(statusText.text).toBe('Saving...');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR:1:5:{"type":"cmd_ack","ok":true,"soundGen":0}');
    expect(statusText.text).toBe('Saved');

    // 9. PAN-L5: closing drawer dispatches CitadelUIHideTextTooltip
    env.dispatched.length = 0;
    ui.close();
    expect(env.dispatched.some((d) => d.eventName === 'CitadelUIHideTextTooltip')).toBe(true);
  });

  it('renders calm Custom Audio/Skin/Mod badges, metadata, Load Audio actions, and decoupled + Load Custom Audio button', () => {
    const { env, ui, htmlPanel } = setupUiEnv();
    const mkSnap = (opts: {
      audioPendingApproval?: boolean;
      audioStatus?: string;
      audioLayerName?: string | null;
      audioLayerBytes?: number | null;
      allowSkins?: boolean;
      allowAudio?: boolean;
    } = {}) => ({
      type: 'state_snapshot',
      connected: true,
      soundGen: 0,
      settings: {
        enabled: true,
        hideNsfw: true,
        streamerSfwOnly: false,
        allowStrangerUploads: Boolean(opts.allowSkins && opts.allowAudio),
        allowStrangerCustomSkins: Boolean(opts.allowSkins),
        allowStrangerCustomAudio: Boolean(opts.allowAudio),
        vanillaWhenPeerUnmodded: false,
        maxDownloadWaitMs: 3500,
        cacheCapMb: 2048,
        perHeroShare: {},
        perHeroPreferLocal: {},
      },
      localHeroes: [],
      globalPacks: [],
      matchState: {
        inMatch: true,
        matchId: '7777',
        localHeroSlug: 'atlas',
        peers: [
          {
            peerId: 'p_audio',
            heroSlug: 'wraith',
            playerName: 'SoundPlayer',
            modName: 'Jazz Ability SFX',
            sliceSha256: '1111aaaa',
            status: 'Blocked: Unverified Upload',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: false,
            source: 'r2',
            hasVisuals: false,
            hasAudio: true,
            byteSize: 2_202_009,
            reportCount: 0,
          },
          {
            peerId: 'p_skin',
            heroSlug: 'haze',
            playerName: 'SkinPlayer',
            modName: 'Custom Noir Haze',
            sliceSha256: '2222bbbb',
            status: 'Blocked: Unverified Upload',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: false,
            source: 'r2',
            hasVisuals: true,
            hasAudio: false,
            byteSize: 14_680_064,
            reportCount: 1,
          },
          {
            peerId: 'p_combo',
            heroSlug: 'nano',
            playerName: 'ComboPlayer',
            modName: 'Full Custom Overhaul',
            sliceSha256: '3333cccc',
            status: 'Blocked: Unverified Upload',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: false,
            source: 'r2',
            hasVisuals: true,
            hasAudio: true,
            byteSize: 8_808_038,
            reportCount: 3,
          },
          {
            peerId: 'p_decoupled',
            heroSlug: 'lash',
            playerName: 'MixedPlayer',
            modName: 'GameBanana Ringmaster',
            sliceSha256: '4444dddd',
            status: 'Loaded',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: false,
            source: 'gamebanana',
            hasVisuals: true,
            hasAudio: false,
            byteSize: 16_000_000,
            reportCount: 0,
            audioPendingApproval: opts.audioPendingApproval ?? true,
            audioStatus: opts.audioStatus,
            audioLayerName: opts.audioLayerName ?? null,
            audioLayerBytes: opts.audioLayerBytes ?? 2_202_009,
          },
        ],
      },
    });

    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:3:${JSON.stringify(mkSnap())}`);

    ui.open();
    ui.selectTab('match');

    // Audio-only custom mod: calm Custom Audio badge, metadata, and Load Audio button
    const audioBadge = env.escapeMenu.FindChildTraverse('GlamourPeerStatus_p_audio__wraith') as MockPanel;
    const audioHint = env.escapeMenu.FindChildTraverse('GlamourPeerHint_p_audio__wraith') as MockPanel;
    const audioTrustLbl = env.escapeMenu.FindChildTraverse('GlamourTrustLbl_p_audio__wraith') as MockPanel;
    expect(audioBadge.text).toBe('Custom Audio');
    expect(audioBadge.BHasClass('GlamourStatusInfo')).toBe(true);
    expect(audioBadge.BHasClass('GlamourStatusWarn')).toBe(false);
    expect(audioBadge.BHasClass('GlamourStatusBlocked')).toBe(false);
    expect(audioHint.style.visibility).toBe('visible');
    expect(audioHint.text).toBe('Custom Sound Pack · 2.1 MB · Safety checked · 0 reports');
    expect(audioTrustLbl.text).toBe('Load Audio');

    // Skin-only custom mod: calm Custom Skin badge, metadata with singular report, Load & Trust button
    const skinBadge = env.escapeMenu.FindChildTraverse('GlamourPeerStatus_p_skin__haze') as MockPanel;
    const skinHint = env.escapeMenu.FindChildTraverse('GlamourPeerHint_p_skin__haze') as MockPanel;
    const skinTrustLbl = env.escapeMenu.FindChildTraverse('GlamourTrustLbl_p_skin__haze') as MockPanel;
    expect(skinBadge.text).toBe('Custom Skin');
    expect(skinBadge.BHasClass('GlamourStatusInfo')).toBe(true);
    expect(skinHint.text).toBe('Custom Skin · 14 MB · Safety checked · 1 report');
    expect(skinTrustLbl.text).toBe('Load & Trust');

    // Skin + audio custom mod: calm Custom Mod badge, plural reports, Load & Trust button
    const comboBadge = env.escapeMenu.FindChildTraverse('GlamourPeerStatus_p_combo__nano') as MockPanel;
    const comboHint = env.escapeMenu.FindChildTraverse('GlamourPeerHint_p_combo__nano') as MockPanel;
    const comboTrustLbl = env.escapeMenu.FindChildTraverse('GlamourTrustLbl_p_combo__nano') as MockPanel;
    expect(comboBadge.text).toBe('Custom Mod');
    expect(comboBadge.BHasClass('GlamourStatusInfo')).toBe(true);
    expect(comboHint.text).toBe('Custom Mod · 8.4 MB · Safety checked · 3 reports');
    expect(comboTrustLbl.text).toBe('Load & Trust');

    // Decoupled GameBanana skin + custom audio: skin badge stays green Active, inline + Load Custom Audio button
    const decBadge = env.escapeMenu.FindChildTraverse('GlamourPeerStatus_p_decoupled__lash') as MockPanel;
    const decAudioRow = env.escapeMenu.FindChildTraverse('GlamourAudioRow_p_decoupled__lash') as MockPanel;
    const decAudioBtn = env.escapeMenu.FindChildTraverse('GlamourLoadAudio_p_decoupled__lash') as MockPanel;
    const decAudioLbl = env.escapeMenu.FindChildTraverse('GlamourLoadAudioLbl_p_decoupled__lash') as MockPanel;
    expect(decBadge.text).toBe('Active');
    expect(decBadge.BHasClass('GlamourStatusLoaded')).toBe(true);
    expect(decAudioRow.style.visibility).toBe('visible');
    expect(decAudioLbl.text).toBe('+ Load Custom Audio (2.1 MB)');

    // Clicking + Load Custom Audio sends set_peer_override { peerId, trusted: true }
    decAudioBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'set_peer_override',
      peerId: 'p_decoupled',
      trusted: true,
    });

    // Named audio layer patches label in-place without destroying button
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:4:${JSON.stringify(mkSnap({ audioPendingApproval: true, audioLayerName: 'Harbor Bell SFX' }))}`,
    );
    expect(env.escapeMenu.FindChildTraverse('GlamourLoadAudio_p_decoupled__lash')).toBe(decAudioBtn);
    expect(decAudioLbl.text).toBe('+ Load Harbor Bell SFX (2.1 MB)');

    // Once approved (audioPendingApproval: false), button collapses in-place
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:5:${JSON.stringify(mkSnap({ audioPendingApproval: false, audioLayerName: 'Harbor Bell SFX', audioStatus: 'Download error', allowSkins: true, allowAudio: false }))}`,
    );
    expect(decAudioRow.style.visibility).toBe('collapse');
    const mod = env.escapeMenu.FindChildTraverse('GlamourPeerMod_p_decoupled__lash') as MockPanel;
    expect(mod.text).toBe('GameBanana Ringmaster + Harbor Bell SFX (Download error)');
    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:6:${JSON.stringify(mkSnap({ audioPendingApproval: false, audioLayerName: 'Harbor Bell SFX', audioStatus: 'Blocked: Crash Quarantine', allowSkins: true, allowAudio: false }))}`,
    );
    expect(mod.text).toContain('Harbor Bell SFX blocked');
    expect(mod.text).toContain('Blocked mods');
    const late = mkSnap({ audioPendingApproval: true, allowSkins: true, allowAudio: false });
    const latePeer = late.matchState.peers.find((p) => p.peerId === 'p_decoupled')!;
    latePeer.status = 'Vanilla fallback';
    latePeer.missedWindow = true;
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:7:${JSON.stringify(late)}`);
    expect(decAudioRow.style.visibility).toBe('visible');
    latePeer.muted = true;
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:8:${JSON.stringify(late)}`);
    expect(decAudioRow.style.visibility).toBe('collapse');

    // Settings tab reflects split toggles independently in-place
    ui.selectTab('settings');
    const skinsBtn = env.escapeMenu.FindChildTraverse('GlamourSet_allowStrangerCustomSkins') as MockPanel;
    const audioBtn = env.escapeMenu.FindChildTraverse('GlamourSet_allowStrangerCustomAudio') as MockPanel;
    expect(skinsBtn.BHasClass('GlamourOn')).toBe(true);
    expect(audioBtn.BHasClass('GlamourOn')).toBe(false);

    audioBtn.trigger('onactivate');
    drainBridgeOutbound(env);
    expect(lastSentCommand(htmlPanel)).toEqual({
      cmd: 'update_settings',
      patch: { allowStrangerCustomAudio: true },
    });

    env.emitHtmlTitle(
      htmlPanel,
      `GLAMOUR:1:6:${JSON.stringify(mkSnap({ audioPendingApproval: false, allowSkins: true, allowAudio: true }))}`,
    );
    expect(env.escapeMenu.FindChildTraverse('GlamourSet_allowStrangerCustomAudio')).toBe(audioBtn);
    expect(audioBtn.BHasClass('GlamourOn')).toBe(true);
  });

  it('does not cache pre-#EscapeMenu ancestor in findHud and marks hybrid SKIN+SFX packs PARTIAL when only one slot is active', () => {
    // 1. Early start before #EscapeMenu exists must attach once #EscapeMenu mounts later.
    const env = createMockPanoramaEnv();
    env.hudRoot.children = env.hudRoot.children.filter((c) => c !== env.escapeMenu);
    const convar = new SoundGenDispatcher(env.api.DispatchEvent);
    const bridge = new GlamourBridge({
      api: env.api,
      config: { bridgeUrl: 'https://glamour.example/bridge.html', port: 47821, token: 't' },
    });
    bridge.start(env.contextPanel);
    const ui = new GlamourEscapeUi({
      api: env.api,
      rootPanel: env.contextPanel,
      bridge,
      convar,
    });
    ui.start();
    expect(env.escapeMenu.FindChildTraverse('GlamourDrawer')).toBeNull();

    // Now mount #EscapeMenu under #Hud and let the poll tick run.
    env.hudRoot.children.push(env.escapeMenu);
    env.flushScheduled();
    expect(env.subOptions.FindChildTraverse('GlamourMenuRow')).not.toBeNull();

    // 2. Hybrid SKIN + SFX global pack with only audio active across all heroes must show PARTIAL (not ACTIVE)
    //    and keep the All On button visible so the user can finish enabling skins too.
    const htmlPanel = env.contextPanel.FindChildTraverse('GlamourBridgeHtml') as MockPanel;
    const hybridSnap = {
      type: 'state_snapshot',
      connected: true,
      soundGen: 0,
      settings: {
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
      ],
      globalPacks: [
        {
          packId: 'pack:hybrid',
          name: 'Hybrid Mega Pack',
          heroCount: 10,
          activeHeroCount: 10,
          visualHeroCount: 10,
          audioHeroCount: 10,
          activeSkinCount: 0,
          activeAudioCount: 10,
          hasVisuals: true,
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
        localHeroSlug: null,
        currentMap: 'dl_hideout',
        canQuickReloadSkin: false,
        pendingSkinReload: false,
        peers: [],
      },
    };
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_READY:1');
    env.emitHtmlTitle(htmlPanel, 'GLAMOUR_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}');
    env.emitHtmlTitle(htmlPanel, `GLAMOUR:1:3:${JSON.stringify(hybridSnap)}`);
    ui.open();
    ui.setHeroFilter('global');

    const status = env.escapeMenu.FindChildTraverse('GlamourGlobalStatus_pack:hybrid') as MockPanel;
    const onBtn = env.escapeMenu.FindChildTraverse('GlamourGlobalOn_pack:hybrid') as MockPanel;
    expect(status.text).toBe('PARTIAL');
    expect(onBtn.style.visibility).toBe('visible');
  });
});
