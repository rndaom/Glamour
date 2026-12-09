import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { describe, expect, it, vi } from 'vitest';

const BRIDGE_HTML_PATH = path.resolve(import.meta.dirname, '..', 'bridge-page', 'bridge.html');

function extractBridgeScript(): string {
  const html = fs.readFileSync(BRIDGE_HTML_PATH, 'utf8');
  const match = /<script>([\s\S]*?)<\/script>/i.exec(html);
  if (!match) throw new Error('No inline <script> in bridge.html');
  return match[1];
}

describe('bridge-page/bridge.html runtime relay', () => {
  it('connects to ws://127.0.0.1:<port>/ws?token=<token>, relays commands, and falls back to /api/state + /api/cmd', async () => {
    vi.useFakeTimers();
    try {
      const titles: string[] = [];
      let curTitle = 'SYNCLOCK_BOOT';
      const document = {
        get title() {
          return curTitle;
        },
        set title(v: string) {
          curTitle = v;
          titles.push(v);
        },
      };

      const hashListeners: Array<() => void> = [];
      const location = { hash: '#port=38471&token=secret99' };
      const window = {
        addEventListener: (ev: string, fn: () => void) => {
          if (ev === 'hashchange') hashListeners.push(fn);
        },
      };

      const wsSent: string[] = [];
      const wsUrls: string[] = [];
      let lastWs: {
        readyState: number;
        onopen?: () => void;
        onmessage?: (ev: { data: string }) => void;
        onclose?: () => void;
        onerror?: () => void;
        send: (d: string) => void;
        close: () => void;
      } | null = null;

      class FakeWebSocket {
        readyState = 0;
        onopen?: () => void;
        onmessage?: (ev: { data: string }) => void;
        onclose?: () => void;
        onerror?: () => void;
        constructor(url: string) {
          wsUrls.push(url);
          lastWs = this;
        }
        send(data: string) {
          wsSent.push(data);
        }
        close() {
          this.readyState = 3;
        }
      }

      const fetchCalls: Array<{ url: string; init?: Record<string, unknown> }> = [];
      const fakeFetch = (url: string, init?: Record<string, unknown>) => {
        fetchCalls.push({ url, init });
        return Promise.resolve({
          ok: true,
          status: 200,
          text: () =>
            Promise.resolve(
              JSON.stringify({
                connected: true,
                soundGen: 1,
                settings: {},
                localHeroes: [],
                matchState: { inMatch: false, matchId: null, localHeroSlug: null, peers: [] },
              }),
            ),
        });
      };

      const ctx = vm.createContext({
        window,
        document,
        location,
        WebSocket: FakeWebSocket,
        fetch: fakeFetch,
        setTimeout,
        clearTimeout,
        setInterval,
        clearInterval,
        encodeURIComponent,
        decodeURIComponent,
        parseInt,
        isFinite,
        JSON,
        Math,
        Object,
        String,
        AbortController,
      });

      vm.runInContext(extractBridgeScript(), ctx);

      expect(titles[0]).toMatch(/^SYNCLOCK_READY:/);
      expect(wsUrls).toEqual(['ws://127.0.0.1:38471/ws?token=secret99']);
      expect(lastWs).not.toBeNull();

      // Open WS -> emits WS status and requests initial state
      lastWs!.readyState = 1;
      lastWs!.onopen?.();
      vi.advanceTimersByTime(60);
      expect(titles.some((t) => t.includes('"transport":"ws"'))).toBe(true);
      expect(wsSent).toContain('{"cmd":"request_state"}');

      // Send command via hashchange -> forwarded over WS
      location.hash =
        '#port=38471&token=secret99&seq=2&cmd=' +
        encodeURIComponent(JSON.stringify({ cmd: 'select_local_mod', heroSlug: 'atlas', modId: null }));
      for (const fn of hashListeners) fn();
      expect(wsSent).toContain('{"cmd":"select_local_mod","heroSlug":"atlas","modId":null}');

      // Drop WS -> triggers HTTP GET /api/state fallback
      lastWs!.readyState = 3;
      lastWs!.onclose?.();
      await vi.advanceTimersByTimeAsync(100);
      expect(fetchCalls.some((c) => c.url === 'http://127.0.0.1:38471/api/state?token=secret99')).toBe(
        true,
      );

      // Command while on HTTP fallback -> POST /api/cmd with application/json
      location.hash =
        '#port=38471&token=secret99&seq=3&cmd=' +
        encodeURIComponent(JSON.stringify({ cmd: 'update_settings', patch: { hideNsfw: false } }));
      for (const fn of hashListeners) fn();
      await vi.advanceTimersByTimeAsync(100);
      const postCall = fetchCalls.find(
        (c) => c.url === 'http://127.0.0.1:38471/api/cmd?token=secret99',
      );
      expect(postCall).toBeDefined();
      expect(postCall?.init?.method).toBe('POST');
      expect((postCall?.init?.headers as Record<string, string>)['Content-Type']).toBe(
        'application/json',
      );
    } finally {
      vi.useRealTimers();
    }
  });
});
