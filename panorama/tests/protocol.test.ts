import { describe, expect, it } from 'vitest';
import { displayHeroName } from '../src/heroes';
import {
  DEFAULT_AGENT_PORT,
  DEFAULT_CACHE_CAP_MB,
  DEFAULT_MAP_LOAD_WAIT_MS,
  DEFAULT_SETTINGS,
  createOfflineSnapshot,
  normalizeHeroSlug,
  normalizeSettings,
  normalizeStateSnapshot,
  parseAgentMessage,
  serializeCommand,
} from '../src/protocol';

describe('protocol defaults and settings normalization', () => {
  it('uses the required safe defaults aligned with glamour-agent', () => {
    const s = normalizeSettings(null);
    expect(s).toEqual({
      enabled: true,
      hideNsfw: true,
      streamerSfwOnly: false,
      allowStrangerUploads: false,
      allowStrangerCustomSkins: false,
      allowStrangerCustomAudio: false,
      vanillaWhenPeerUnmodded: false,
      maxDownloadWaitMs: DEFAULT_MAP_LOAD_WAIT_MS,
      cacheCapMb: DEFAULT_CACHE_CAP_MB,
      perHeroShare: {},
      perHeroPreferLocal: {},
    });
    expect(DEFAULT_AGENT_PORT).toBe(38471);
    expect(DEFAULT_SETTINGS.hideNsfw).toBe(true);
    expect(DEFAULT_SETTINGS.streamerSfwOnly).toBe(false);
    expect(DEFAULT_SETTINGS.allowStrangerUploads).toBe(false);
    expect(DEFAULT_SETTINGS.allowStrangerCustomSkins).toBe(false);
    expect(DEFAULT_SETTINGS.allowStrangerCustomAudio).toBe(false);
    expect(DEFAULT_SETTINGS.vanillaWhenPeerUnmodded).toBe(false);
    expect(DEFAULT_SETTINGS.maxDownloadWaitMs).toBe(3500);
    expect(DEFAULT_SETTINGS.cacheCapMb).toBe(2048);
  });

  it('clamps map-load wait to 1000..10000ms and cache cap to 256..32768MB matching Rust snapshot.rs', () => {
    const low = normalizeSettings({
      maxDownloadWaitMs: 500,
      cacheCapMb: 64,
      vanillaWhenPeerUnmodded: true,
      hideNsfw: false,
      streamerSfwOnly: true,
    });
    expect(low.maxDownloadWaitMs).toBe(1000);
    expect(low.cacheCapMb).toBe(256);
    expect(low.vanillaWhenPeerUnmodded).toBe(true);
    expect(low.hideNsfw).toBe(false);
    expect(low.streamerSfwOnly).toBe(true);

    const high = normalizeSettings({
      maxMapLoadWaitMs: 99999,
      cacheCapMb: 99999,
      unmoddedPeerFallback: 'keep_local',
    });
    expect(high.maxDownloadWaitMs).toBe(10000);
    expect(high.cacheCapMb).toBe(32768);
    expect(high.vanillaWhenPeerUnmodded).toBe(false);
  });

  it('normalizes split custom skins/audio stranger controls, compat allowStrangerUploads, and optional trustedPeerNames', () => {
    // Legacy allowStrangerUploads: true propagates to both split booleans
    const legacy = normalizeSettings({ allowStrangerUploads: true });
    expect(legacy.allowStrangerCustomSkins).toBe(true);
    expect(legacy.allowStrangerCustomAudio).toBe(true);
    expect(legacy.allowStrangerUploads).toBe(true);

    // Skins only -> compat allowStrangerUploads is false
    const skinsOnly = normalizeSettings({
      allowStrangerCustomSkins: true,
      allowStrangerCustomAudio: false,
    });
    expect(skinsOnly.allowStrangerCustomSkins).toBe(true);
    expect(skinsOnly.allowStrangerCustomAudio).toBe(false);
    expect(skinsOnly.allowStrangerUploads).toBe(false);

    // Both true -> compat allowStrangerUploads is true
    const both = normalizeSettings({
      allowStrangerCustomSkins: true,
      allowStrangerCustomAudio: true,
      trustedPeerNames: { abc123: '  Marrow  ', '': 'ignored' },
    });
    expect(both.allowStrangerCustomSkins).toBe(true);
    expect(both.allowStrangerCustomAudio).toBe(true);
    expect(both.allowStrangerUploads).toBe(true);
    expect(both.trustedPeerNames).toEqual({ abc123: 'Marrow' });

    expect(
      JSON.parse(
        serializeCommand({
          cmd: 'update_settings',
          patch: { allowStrangerCustomSkins: true, allowStrangerCustomAudio: false },
        }),
      ),
    ).toEqual({
      cmd: 'update_settings',
      patch: { allowStrangerCustomSkins: true, allowStrangerCustomAudio: false },
    });
  });
});

describe('protocol snapshot parsing and command serialization', () => {
  it('only accepts an explicit audio restart flag in live snapshots', () => {
    expect(normalizeStateSnapshot({ audioRestartPending: true }).audioRestartPending).toBe(true);
    expect(normalizeStateSnapshot({ audioRestartPending: false }).audioRestartPending).toBe(false);
    expect(normalizeStateSnapshot({}).audioRestartPending).toBe(false);
    expect(normalizeStateSnapshot({ audioRestartPending: 'false' }).audioRestartPending).toBe(false);
    expect(normalizeStateSnapshot({ data: { audio_restart_pending: true } }).audioRestartPending).toBe(true);
    expect(createOfflineSnapshot().audioRestartPending).toBe(false);
  });

  it('parses both wrapped { type, data } WS snapshots and flat HTTP snapshots', () => {
    const wrapped = JSON.stringify({
      type: 'state_snapshot',
      data: {
        connected: true,
        deviceId: 'dev_01',
        soundGen: 2,
        settings: {
          enabled: true,
          hideNsfw: true,
          streamerSfwOnly: false,
          vanillaWhenPeerUnmodded: false,
          maxDownloadWaitMs: 3500,
          cacheCapMb: 4096,
          perHeroShare: { hero_atlas: false },
          perHeroPreferLocal: { hero_atlas: true },
        },
        localHeroes: [
          {
            slug: 'hero_atlas',
            heroId: 6,
            displayName: 'Abrams',
            portraitImage: 's2r://panorama/images/heroes/bull_card_psd.vtex',
            installedMods: [
              {
                id: 'ed_edd_eddy',
                name: 'Ed, Edd n Eddy',
                hasVisuals: false,
                hasAudio: true,
                safetyOk: true,
                nsfw: false,
              },
            ],
            activeModId: 'ed_edd_eddy',
            activeSkinModId: null,
            activeAudioModId: 'ed_edd_eddy',
            shareEnabled: false,
            preferLocal: true,
          },
        ],
        matchState: {
          inMatch: true,
          matchId: '551234',
          localHeroSlug: 'hero_atlas',
          peers: [
            {
              peerId: 'steam_76561198000000001',
              heroSlug: 'nano',
              playerName: 'CalicoMain',
              modName: 'Cyber Calico',
              sliceSha256: 'abc123',
              status: 'Loaded',
              hidden: false,
              muted: false,
              trusted: true,
              nsfw: false,
              missedWindow: false,
            },
          ],
        },
      },
    });

    const msg = parseAgentMessage(wrapped);
    expect(msg?.type).toBe('state_snapshot');
    if (!msg || msg.type !== 'state_snapshot') throw new Error('unexpected type');
    expect(msg.connected).toBe(true);
    expect(msg.deviceId).toBe('dev_01');
    expect(msg.soundGen).toBe(2);
    expect(msg.localHeroes[0].slug).toBe('atlas');
    expect(msg.localHeroes[0].portraitImage).toBe('s2r://panorama/images/heroes/bull_card_psd.vtex');
    expect(msg.localHeroes[0].activeSkinModId).toBeNull();
    expect(msg.localHeroes[0].activeAudioModId).toBe('ed_edd_eddy');
    expect(msg.localHeroes[0].shareEnabled).toBe(false);
    expect(msg.localHeroes[0].preferLocal).toBe(true);
    expect(msg.heroIdMap).toEqual({ '6': 'atlas' });
    expect(msg.matchState.localHeroSlug).toBe('atlas');
    expect(msg.matchState.peers[0].status).toBe('Loaded');
    expect(msg.matchState.peers[0].trusted).toBe(true);

    // Flat snapshot from HTTP GET /api/state
    const flat = parseAgentMessage(
      JSON.stringify({
        connected: true,
        soundGen: 1,
        settings: {},
        localHeroes: [],
        matchState: { inMatch: false, matchId: null, localHeroSlug: null, peers: [] },
      }),
    );
    expect(flat?.type).toBe('state_snapshot');
  });

  it('serializes all 7 UI -> Agent commands cleanly and validates inputs', () => {
    expect(
      JSON.parse(serializeCommand({ cmd: 'select_local_mod', heroSlug: 'hero_atlas', modId: null })),
    ).toEqual({ cmd: 'select_local_mod', heroSlug: 'atlas', modId: null });

    expect(
      JSON.parse(
        serializeCommand({
          cmd: 'select_local_mod',
          heroSlug: 'hero_atlas',
          modId: 'ed_sfx',
          slot: 'audio',
        }),
      ),
    ).toEqual({ cmd: 'select_local_mod', heroSlug: 'atlas', modId: 'ed_sfx', slot: 'audio' });

    expect(
      JSON.parse(
        serializeCommand({
          cmd: 'set_peer_override',
          peerId: 'peer-1',
          hidden: true,
          muted: false,
          trusted: true,
        }),
      ),
    ).toEqual({
      cmd: 'set_peer_override',
      peerId: 'peer-1',
      hidden: true,
      muted: false,
      trusted: true,
    });

    expect(
      JSON.parse(serializeCommand({ cmd: 'flag_mod', sliceSha256: 'DEADBEEF', reason: 'nsfw' })),
    ).toEqual({ cmd: 'flag_mod', sliceSha256: 'deadbeef', reason: 'nsfw' });

    expect(
      JSON.parse(
        serializeCommand({
          cmd: 'update_settings',
          patch: {
            maxDownloadWaitMs: 15000,
            cacheCapMb: 128,
            hideNsfw: false,
            allowStrangerUploads: true,
            perHeroShare: { hero_atlas: false },
          },
        }),
      ),
    ).toEqual({
      cmd: 'update_settings',
      patch: {
        maxDownloadWaitMs: 10000,
        cacheCapMb: 256,
        hideNsfw: false,
        allowStrangerUploads: true,
        perHeroShare: { atlas: false },
      },
    });

    expect(
      JSON.parse(
        serializeCommand({
          cmd: 'report_roster',
          localHeroSlug: 'atlas',
          players: [{ heroSlug: 'hero_nano', playerName: 'Alice', isLocal: false, team: 'enemy' }],
        }),
      ),
    ).toEqual({
      cmd: 'report_roster',
      localHeroSlug: 'atlas',
      players: [{ heroSlug: 'nano', playerName: 'Alice', isLocal: false, team: 'enemy' }],
    });

    expect(JSON.parse(serializeCommand({ cmd: 'rescan_library' }))).toEqual({
      cmd: 'rescan_library',
    });

    expect(JSON.parse(serializeCommand({ cmd: 'request_state' }))).toEqual({
      cmd: 'request_state',
    });

    expect(() =>
      serializeCommand({ cmd: 'flag_mod', sliceSha256: '', reason: 'nsfw' }),
    ).toThrow();
    expect(parseAgentMessage('{not-json')).toBeNull();
    expect(createOfflineSnapshot().connected).toBe(false);
    expect(normalizeStateSnapshot(null).connected).toBe(false);
  });

  it('normalizes split skin/audio safety, localOnly, corrupt, safetyReason, and mountMode fields', () => {
    const snap = normalizeStateSnapshot({
      connected: true,
      soundGen: 2,
      mountMode: 'direct',
      settings: {},
      localHeroes: [
        {
          slug: 'forge',
          displayName: 'McGinnis',
          installedMods: [
            {
              id: 'pak03',
              name: 'Engineer as McGinnis',
              hasVisuals: true,
              hasAudio: true,
              safetyOk: false,
              skinSafetyOk: true,
              audioSafetyOk: false,
              localOnly: true,
              corrupt: false,
              safetyReason: 'audio loop 22s exceeds 15s cap',
              nsfw: false,
            },
            {
              id: 'broken',
              name: 'Broken Skin',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: false,
              skinSafetyOk: false,
              audioSafetyOk: true,
              localOnly: false,
              corrupt: true,
              safetyReason: 'Corrupt VRF header',
              nsfw: false,
            },
          ],
          activeModId: 'pak03',
          activeSkinModId: 'pak03',
          activeAudioModId: 'pak03',
        },
      ],
      matchState: { inMatch: false, matchId: null, localHeroSlug: null, peers: [] },
    });
    expect(snap.mountMode).toBe('direct');
    const mods = snap.localHeroes[0].installedMods;
    expect(mods[0].skinSafetyOk).toBe(true);
    expect(mods[0].audioSafetyOk).toBe(false);
    expect(mods[0].localOnly).toBe(true);
    expect(mods[0].corrupt).toBe(false);
    expect(mods[0].safetyReason).toBe('audio loop 22s exceeds 15s cap');
    expect(mods[1].corrupt).toBe(true);
    expect(mods[1].localOnly).toBe(false);
  });

  it('normalizes syncProgress and InstalledModInfo.sliceByteSize with backwards-compatible defaults', () => {
    const activeSnap = normalizeStateSnapshot({
      connected: true,
      soundGen: 0,
      syncProgress: {
        active: true,
        completed: 2,
        total: 5,
        label: '  Freddy Fazbear  ',
      },
      settings: {},
      localHeroes: [
        {
          slug: 'atlas',
          displayName: 'Abrams',
          installedMods: [
            {
              id: 'big_skin',
              name: 'Big Skin',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: false,
              localOnly: true,
              sliceByteSize: 95420416,
              nsfw: false,
            },
            {
              id: 'snake_mod',
              name: 'Snake Mod',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: true,
              slice_byte_size: 1024.9,
              nsfw: false,
            },
            {
              id: 'legacy_mod',
              name: 'Legacy Mod',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: true,
              nsfw: false,
            },
          ],
          activeModId: null,
          activeSkinModId: null,
          activeAudioModId: null,
        },
      ],
      matchState: { inMatch: false, matchId: null, localHeroSlug: null, peers: [] },
    });

    expect(activeSnap.syncProgress).toEqual({
      active: true,
      completed: 2,
      total: 5,
      label: 'Freddy Fazbear',
    });
    expect(activeSnap.localHeroes[0].installedMods[0].sliceByteSize).toBe(95420416);
    expect(activeSnap.localHeroes[0].installedMods[1].sliceByteSize).toBe(1024);
    expect(activeSnap.localHeroes[0].installedMods[2].sliceByteSize).toBeUndefined();

    // Snake_case sync_progress with clamped completed and blank label
    const clampedSnap = normalizeStateSnapshot({
      connected: true,
      soundGen: 0,
      sync_progress: {
        active: true,
        completed: 9,
        total: 4,
        label: '   ',
      },
      settings: {},
      localHeroes: [],
      matchState: { inMatch: false, matchId: null, localHeroSlug: null, peers: [] },
    });
    expect(clampedSnap.syncProgress).toEqual({
      active: true,
      completed: 4,
      total: 4,
      label: null,
    });

    // Omitted syncProgress and negative/invalid sliceByteSize degrade gracefully
    const legacySnap = normalizeStateSnapshot({
      connected: true,
      soundGen: 0,
      settings: {},
      localHeroes: [
        {
          slug: 'nano',
          displayName: 'Calico',
          installedMods: [
            {
              id: 'bad_size',
              name: 'Bad Size',
              hasVisuals: true,
              hasAudio: false,
              safetyOk: true,
              sliceByteSize: -10,
              nsfw: false,
            },
          ],
        },
      ],
      matchState: { inMatch: false, matchId: null, localHeroSlug: null, peers: [] },
    });
    expect(legacySnap.syncProgress).toBeNull();
    expect(legacySnap.localHeroes[0].installedMods[0].sliceByteSize).toBeUndefined();
  });

  it('preserves Blocked: Streamer SFW peer status and optional visualHeroCount/audioHeroCount on globalPacks', () => {
    const snap = normalizeStateSnapshot({
      connected: true,
      soundGen: 0,
      settings: {},
      localHeroes: [],
      globalPacks: [
        {
          packId: 'pack:asym',
          name: 'Asymmetric Pack',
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
          packId: 'pack:legacy',
          name: 'Legacy Pack',
          heroCount: 10,
          activeHeroCount: 5,
          activeSkinCount: 5,
          activeAudioCount: 5,
          hasVisuals: true,
          hasAudio: true,
          safetyOk: true,
          unsafeHeroCount: 0,
          nsfw: false,
          sourceKind: 'library',
        },
      ],
      matchState: {
        inMatch: true,
        matchId: '777',
        localHeroSlug: 'atlas',
        peers: [
          {
            peerId: 'p_sfw',
            heroSlug: 'haze',
            playerName: 'StreamerPeer',
            modName: 'Unverified Haze',
            sliceSha256: 'abc',
            status: 'Blocked: Streamer SFW',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: false,
          },
        ],
      },
    });

    expect(snap.matchState.peers[0].status).toBe('Blocked: Streamer SFW');
    expect(snap.globalPacks[0].visualHeroCount).toBe(18);
    expect(snap.globalPacks[0].audioHeroCount).toBe(12);
    expect(snap.globalPacks[1].visualHeroCount).toBeUndefined();
    expect(snap.globalPacks[1].audioHeroCount).toBeUndefined();
  });

  it('preserves numeric fallback hero_99 slugs and forwards optional gbModId on MatchPeerState and flag_mod', () => {
    expect(normalizeHeroSlug('hero_atlas')).toBe('atlas');
    expect(normalizeHeroSlug('hero_99')).toBe('hero_99');
    expect(displayHeroName('hero_99')).toBe('Hero 99');

    const snap = normalizeStateSnapshot({
      connected: true,
      soundGen: 0,
      settings: {},
      localHeroes: [],
      matchState: {
        inMatch: true,
        matchId: '888',
        localHeroSlug: 'hero_99',
        peers: [
          {
            peerId: 'p1',
            heroSlug: 'hero_99',
            playerName: 'NewHeroPlayer',
            modName: 'GB Skin',
            sliceSha256: 'a'.repeat(64),
            gbModId: 551234,
            status: 'Loaded',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: false,
          },
        ],
      },
    });
    expect(snap.matchState.localHeroSlug).toBe('hero_99');
    expect(snap.matchState.peers[0].heroSlug).toBe('hero_99');
    expect(snap.matchState.peers[0].gbModId).toBe(551234);

    expect(
      JSON.parse(
        serializeCommand({
          cmd: 'flag_mod',
          sliceSha256: 'ABCD',
          reason: 'nsfw',
          gbModId: 551234,
        }),
      ),
    ).toEqual({ cmd: 'flag_mod', sliceSha256: 'abcd', reason: 'nsfw', gbModId: 551234 });
  });

  it('normalizes MatchPeerState custom mod metadata and decoupled audio layer fields with defaults', () => {
    const snap = normalizeStateSnapshot({
      connected: true,
      soundGen: 0,
      settings: {},
      localHeroes: [],
      matchState: {
        inMatch: true,
        matchId: '999',
        localHeroSlug: 'atlas',
        peers: [
          {
            peerId: 'p_defaults',
            heroSlug: 'haze',
            playerName: 'DefaultsPeer',
            modName: 'Mystery Mod',
            status: 'Blocked: Unverified Upload',
            hidden: false,
            muted: false,
            trusted: false,
            nsfw: false,
            missedWindow: false,
          },
          {
            peerId: 'p_audio_layer',
            heroSlug: 'lash',
            playerName: 'DecoupledPeer',
            modName: 'Ringmaster Skin',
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
            reportCount: 2,
            audioPendingApproval: true,
            audioLayerName: 'Harbor Bell SFX',
            audioLayerBytes: 2_202_009,
          },
        ],
      },
    });

    const p0 = snap.matchState.peers[0];
    expect(p0.source).toBe('r2');
    expect(p0.hasVisuals).toBe(true);
    expect(p0.hasAudio).toBe(false);
    expect(p0.byteSize).toBe(0);
    expect(p0.reportCount).toBe(0);
    expect(p0.audioPendingApproval).toBe(false);
    expect(p0.audioLayerName).toBeNull();
    expect(p0.audioLayerBytes).toBeNull();

    const p1 = snap.matchState.peers[1];
    expect(p1.source).toBe('gamebanana');
    expect(p1.hasVisuals).toBe(true);
    expect(p1.hasAudio).toBe(false);
    expect(p1.byteSize).toBe(16_000_000);
    expect(p1.reportCount).toBe(2);
    expect(p1.audioPendingApproval).toBe(true);
    expect(p1.audioLayerName).toBe('Harbor Bell SFX');
    expect(p1.audioLayerBytes).toBe(2_202_009);
  });
});
