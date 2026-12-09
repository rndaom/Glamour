import { describe, expect, it } from 'vitest';
import {
  DEFAULT_AGENT_PORT,
  DEFAULT_CACHE_CAP_MB,
  DEFAULT_MAP_LOAD_WAIT_MS,
  DEFAULT_SETTINGS,
  createOfflineSnapshot,
  normalizeSettings,
  normalizeStateSnapshot,
  parseAgentMessage,
  serializeCommand,
} from '../src/protocol';

describe('protocol defaults and settings normalization', () => {
  it('uses the required safe defaults aligned with synclock-agent', () => {
    const s = normalizeSettings(null);
    expect(s).toEqual({
      enabled: true,
      hideNsfw: true,
      streamerSfwOnly: false,
      allowStrangerUploads: false,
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
    expect(DEFAULT_SETTINGS.vanillaWhenPeerUnmodded).toBe(false);
    expect(DEFAULT_SETTINGS.maxDownloadWaitMs).toBe(3500);
    expect(DEFAULT_SETTINGS.cacheCapMb).toBe(2048);
  });

  it('clamps map-load wait to 2000..5000ms and cache cap to 512..8192MB', () => {
    const low = normalizeSettings({
      maxDownloadWaitMs: 500,
      cacheCapMb: 64,
      vanillaWhenPeerUnmodded: true,
      hideNsfw: false,
      streamerSfwOnly: true,
    });
    expect(low.maxDownloadWaitMs).toBe(2000);
    expect(low.cacheCapMb).toBe(512);
    expect(low.vanillaWhenPeerUnmodded).toBe(true);
    expect(low.hideNsfw).toBe(false);
    expect(low.streamerSfwOnly).toBe(true);

    const high = normalizeSettings({
      maxMapLoadWaitMs: 99999,
      cacheCapMb: 99999,
      unmoddedPeerFallback: 'keep_local',
    });
    expect(high.maxDownloadWaitMs).toBe(5000);
    expect(high.cacheCapMb).toBe(8192);
    expect(high.vanillaWhenPeerUnmodded).toBe(false);
  });
});

describe('protocol snapshot parsing and command serialization', () => {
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
            maxDownloadWaitMs: 9000,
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
        maxDownloadWaitMs: 5000,
        cacheCapMb: 512,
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
});
