import { describe, expect, it } from 'vitest';
import { SynclockBridge, buildBridgeUrl, isValidHttpsUrl } from '../src/synclock_bridge';
import { MockPanel, createMockPanoramaEnv } from './mock_panorama';

describe('SynclockBridge hidden 2x2 CitadelHTMLPanel transport', () => {
  it('mounts a 2x2 non-interactive CitadelHTMLPanel using an https:// URL with port & token', () => {
    const env = createMockPanoramaEnv();
    const bridge = new SynclockBridge({
      api: env.api,
      config: {
        bridgeUrl: 'https://synclock.example/bridge.html',
        port: 47821,
        token: 'tok-abc',
      },
    });

    expect(bridge.start(env.contextPanel)).toBe(true);
    const htmlPanel = env.contextPanel.FindChildTraverse('SynclockBridgeHtml') as MockPanel;
    expect(htmlPanel).not.toBeNull();
    expect(htmlPanel.paneltype).toBe('CitadelHTMLPanel');
    expect(htmlPanel.hittest).toBe(false);
    expect(htmlPanel.acceptsfocus).toBe(false);
    expect(htmlPanel.style.width).toBe('2px');
    expect(htmlPanel.style.height).toBe('2px');
    expect(htmlPanel.style.opacity).toBe('0.01');
    expect(htmlPanel.style.ignoreParentFlow).toBe('true');
    expect(htmlPanel.urls[0]).toBe(
      'https://synclock.example/bridge.html#port=47821&token=tok-abc',
    );
  });

  it('rejects non-HTTPS bridge URLs cleanly and stays offline', () => {
    const env = createMockPanoramaEnv();
    const bridge = new SynclockBridge({
      api: env.api,
      config: { bridgeUrl: 'http://127.0.0.1:47821/bridge.html', port: 47821, token: '' },
    });

    expect(bridge.start(env.contextPanel)).toBe(false);
    expect(bridge.getStatus().connected).toBe(false);
    expect(bridge.getStatus().transport).toBe('offline');
    expect(bridge.getStatus().error).toContain('https://');
  });

  it('queues commands before ready, flushes on SYNCLOCK_READY, and reassembles chunked HTMLTitle snapshots', () => {
    const env = createMockPanoramaEnv();
    const bridge = new SynclockBridge({
      api: env.api,
      config: {
        bridgeUrl: 'https://synclock.example/bridge.html',
        port: 47821,
        token: 's3cr3t',
      },
    });
    const receivedGens: number[] = [];
    bridge.onSoundGen((gen) => receivedGens.push(gen));

    bridge.start(env.contextPanel);
    const htmlPanel = env.contextPanel.FindChildTraverse('SynclockBridgeHtml') as MockPanel;

    // Queued while booting
    expect(bridge.sendCommand({ cmd: 'request_state' })).toBe(false);
    expect(htmlPanel.urls).toHaveLength(1);

    // Bridge page signals READY -> flushes queued command
    env.emitHtmlTitle(htmlPanel, 'SYNCLOCK_READY:1');
    expect(htmlPanel.urls).toHaveLength(2);
    expect(htmlPanel.urls[1]).toContain('cmd=%7B%22cmd%22%3A%22request_state%22%7D');

    env.emitHtmlTitle(
      htmlPanel,
      'SYNCLOCK_STATUS:2:{"wsConnected":true,"transport":"ws","error":""}',
    );
    expect(bridge.getStatus().transport).toBe('ws');

    // Deliver a chunked state_snapshot out-of-order (part 1 then part 0)
    const snapshotJson = JSON.stringify({
      type: 'state_snapshot',
      connected: true,
      soundGen: 3,
      settings: { hideNsfw: true, cacheCapMb: 2048 },
      localHeroes: [
        {
          slug: 'atlas',
          displayName: 'Abrams',
          installedMods: [
            {
              id: 'm1',
              name: 'Ed, Edd n Eddy',
              hasVisuals: false,
              hasAudio: true,
              safetyOk: true,
              nsfw: false,
            },
          ],
          activeModId: 'm1',
          shareEnabled: true,
          preferLocal: false,
        },
      ],
      matchState: { inMatch: false, matchId: null, localHeroSlug: null, peers: [] },
    });
    const mid = Math.floor(snapshotJson.length / 2);
    env.emitHtmlTitle(htmlPanel, `SYNCLOCK:C:10:1/2:${snapshotJson.slice(mid)}`);
    env.emitHtmlTitle(htmlPanel, `SYNCLOCK:C:10:0/2:${snapshotJson.slice(0, mid)}`);

    expect(bridge.getState().connected).toBe(true);
    expect(bridge.getState().soundGen).toBe(3);
    expect(bridge.getState().localHeroes[0].activeModId).toBe('m1');
    expect(receivedGens).toEqual([3]);
  });

  it('falls back cleanly to offline state on boot timeout or transport drop', () => {
    const env = createMockPanoramaEnv();
    const bridge = new SynclockBridge({
      api: env.api,
      config: { bridgeUrl: 'https://synclock.example/bridge.html', port: 47821, token: '' },
      bootTimeoutSeconds: 4,
    });
    bridge.start(env.contextPanel);
    const htmlPanel = env.contextPanel.FindChildTraverse('SynclockBridgeHtml') as MockPanel;

    // Timeout before SYNCLOCK_READY
    env.flushScheduled();
    expect(bridge.getStatus().connected).toBe(false);
    expect(bridge.getStatus().transport).toBe('offline');
    expect(bridge.getStatus().error).toBe('Bridge page unreachable');

    // Later reconnect & drop cleanly marks snapshot disconnected
    env.emitHtmlTitle(
      htmlPanel,
      'SYNCLOCK:1:5:{"type":"state_snapshot","connected":true,"soundGen":1,"settings":{},"localHeroes":[],"matchState":{"inMatch":false,"matchId":null,"localHeroSlug":null,"peers":[]}}',
    );
    expect(bridge.getState().connected).toBe(true);

    env.emitHtmlTitle(
      htmlPanel,
      'SYNCLOCK_STATUS:6:{"wsConnected":false,"transport":"offline","error":"Agent unreachable"}',
    );
    expect(bridge.getState().connected).toBe(false);
    expect(bridge.getStatus().transport).toBe('offline');

    expect(
      buildBridgeUrl({ bridgeUrl: 'https://x.test/bridge.html', port: 47821, token: 'a b' }),
    ).toBe('https://x.test/bridge.html#port=47821&token=a%20b');
  });

  it('marks bridgeReady on SYNCLOCK:1:/C: payloads, paces steady-state SetURL/reconnect calls, and validates https URLs strictly', () => {
    expect(isValidHttpsUrl('https://synclock.rndaom.com/bridge.html')).toBe(true);
    expect(isValidHttpsUrl('https://synclock.example:8443/bridge.html')).toBe(true);
    expect(isValidHttpsUrl('https:///')).toBe(false);
    expect(isValidHttpsUrl('https://')).toBe(false);
    expect(isValidHttpsUrl('https:///bridge.html')).toBe(false);
    expect(isValidHttpsUrl('https://:443/bridge.html')).toBe(false);
    expect(isValidHttpsUrl('https://user:pass@evil.example/bridge.html')).toBe(false);
    expect(isValidHttpsUrl('https://synclock.example:99999/bridge.html')).toBe(false);

    const env = createMockPanoramaEnv();
    const bridge = new SynclockBridge({
      api: env.api,
      config: { bridgeUrl: 'https://synclock.example/bridge.html', port: 38471, token: 't' },
      bootTimeoutSeconds: 4,
    });
    bridge.start(env.contextPanel);
    const htmlPanel = env.contextPanel.FindChildTraverse('SynclockBridgeHtml') as MockPanel;

    // Queue command before ready; SYNCLOCK_READY is dropped, only SYNCLOCK:1: snapshot arrives!
    expect(bridge.sendCommand({ cmd: 'rescan_library' })).toBe(false);
    expect(htmlPanel.urls).toHaveLength(1);

    env.emitHtmlTitle(
      htmlPanel,
      'SYNCLOCK:1:5:{"type":"state_snapshot","connected":true,"soundGen":0,"settings":{},"localHeroes":[],"matchState":{"inMatch":false,"matchId":null,"localHeroSlug":null,"peers":[]}}',
    );
    expect(bridge.getStatus().bridgeReady).toBe(true);
    // Queued command flushed immediately on bridgeReady, arming the 50ms cooldown timer
    expect(htmlPanel.urls).toHaveLength(2);
    expect(htmlPanel.urls[1]).toContain('rescan_library');

    // Back-to-back steady-state sendCommand + reconnect within the 50ms cooldown MUST queue,
    // never overwriting SetURL on the same tick!
    expect(bridge.sendCommand({ cmd: 'request_state' })).toBe(true);
    bridge.reconnect();
    expect(htmlPanel.urls).toHaveLength(2);

    // Boot timer must have been cancelled (flushing timers must NOT mark offline)
    env.flushScheduled(); // 50ms cooldown expires -> emits request_state, arms next 50ms
    expect(bridge.getStatus().connected).toBe(true);
    expect(bridge.getStatus().error).toBe('');
    expect(htmlPanel.urls).toHaveLength(3);
    expect(htmlPanel.urls[2]).toContain('request_state');

    env.flushScheduled(); // next 50ms -> emits reconnect
    expect(htmlPanel.urls).toHaveLength(4);
    expect(htmlPanel.urls[3]).toContain('op=reconnect');
  });
});
