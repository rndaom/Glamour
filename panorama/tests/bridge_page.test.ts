import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { describe, expect, it, vi } from 'vitest';

const BRIDGE_HTML_PATH = path.resolve(import.meta.dirname, '..', 'bridge-page', 'bridge.html');
const DOCS_BRIDGE_HTML_PATH = path.resolve(import.meta.dirname, '..', '..', 'docs', 'bridge.html');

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
      let curTitle = 'GLAMOUR_BOOT';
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

      expect(titles[0]).toMatch(/^GLAMOUR_READY:/);
      expect(wsUrls).toEqual(['ws://127.0.0.1:38471/ws?token=secret99']);
      expect(lastWs).not.toBeNull();

      // Open WS -> emits WS status without redundant request_state (Rust pushes snapshot on connect)
      lastWs!.readyState = 1;
      lastWs!.onopen?.();
      vi.advanceTimersByTime(60);
      expect(titles.some((t) => t.includes('"transport":"ws"'))).toBe(true);
      expect(wsSent).not.toContain('{"cmd":"request_state"}');

      // Send command via hashchange -> forwarded over WS with cmdSeq attached for cmd_ack correlation
      location.hash =
        '#port=38471&token=secret99&seq=2&cmd=' +
        encodeURIComponent(JSON.stringify({ cmd: 'select_local_mod', heroSlug: 'atlas', modId: null }));
      for (const fn of hashListeners) fn();
      expect(wsSent).toContain(
        '{"cmd":"select_local_mod","heroSlug":"atlas","modId":null,"seq":2}',
      );

      // Drop WS -> triggers HTTP GET /api/state fallback with X-Glamour-Token header (never ?token= in URL)
      lastWs!.readyState = 3;
      lastWs!.onclose?.();
      await vi.advanceTimersByTimeAsync(100);
      const stateCall = fetchCalls.find((c) => c.url === 'http://127.0.0.1:38471/api/state');
      expect(stateCall).toBeDefined();
      expect((stateCall?.init?.headers as Record<string, string>)['X-Glamour-Token']).toBe(
        'secret99',
      );
      expect(fetchCalls.every((c) => !c.url.includes('?token='))).toBe(true);

      // Command while on HTTP fallback -> POST /api/cmd with application/json + X-Glamour-Token
      location.hash =
        '#port=38471&token=secret99&seq=3&cmd=' +
        encodeURIComponent(JSON.stringify({ cmd: 'update_settings', patch: { hideNsfw: false } }));
      for (const fn of hashListeners) fn();
      await vi.advanceTimersByTimeAsync(100);
      const postCall = fetchCalls.find((c) => c.url === 'http://127.0.0.1:38471/api/cmd');
      expect(postCall).toBeDefined();
      expect(postCall?.init?.method).toBe('POST');
      expect((postCall?.init?.headers as Record<string, string>)['Content-Type']).toBe(
        'application/json',
      );
      expect((postCall?.init?.headers as Record<string, string>)['X-Glamour-Token']).toBe(
        'secret99',
      );
      // HTTP 200 emits synthetic cmd_ack carrying seq + soundGen for UI Saved feedback parity with WS
      expect(
        titles.some((t) => t.includes('"type":"cmd_ack"') && t.includes('"ok":true') && t.includes('"seq":3')),
      ).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('coalesces rapid multi-chunk state_snapshots at message boundaries without truncating chunks', () => {
    vi.useFakeTimers();
    try {
      const titles: string[] = [];
      let curTitle = 'GLAMOUR_BOOT';
      const document = {
        get title() {
          return curTitle;
        },
        set title(v: string) {
          curTitle = v;
          titles.push(v);
        },
      };
      const location = { hash: '#port=38471&token=tok1' };
      const window = { addEventListener: () => {} };

      let lastWs: {
        readyState: number;
        onopen?: () => void;
        onmessage?: (ev: { data: string }) => void;
        send: (d: string) => void;
        close: () => void;
      } | null = null;

      class FakeWebSocket {
        readyState = 0;
        onopen?: () => void;
        onmessage?: (ev: { data: string }) => void;
        constructor() {
          lastWs = this;
        }
        send() {}
        close() {}
      }

      const ctx = vm.createContext({
        window,
        document,
        location,
        WebSocket: FakeWebSocket,
        fetch: () => Promise.resolve({ ok: true, status: 200, text: () => Promise.resolve('{}') }),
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
      lastWs!.readyState = 1;
      lastWs!.onopen?.();
      vi.advanceTimersByTime(40);

      // Push 3 huge (~62 KiB) snapshots rapidly while the first is mid-transmission!
      const mkHugeSnap = (rev: number) =>
        JSON.stringify({
          type: 'state_snapshot',
          data: {
            connected: true,
            soundGen: rev,
            localHeroes: Array.from({ length: 46 }, (_, i) => ({
              slug: `hero_${i}`,
              displayName: `Hero ${i}`,
              pad: 'x'.repeat(1200),
              rev,
            })),
          },
        });

      lastWs!.onmessage?.({ data: mkHugeSnap(1) });
      vi.advanceTimersByTime(32); // mid-flight through snapshot #1
      lastWs!.onmessage?.({ data: mkHugeSnap(2) });
      lastWs!.onmessage?.({ data: mkHugeSnap(3) }); // must coalesce snapshot #2, keep #1 intact + #3 complete!

      vi.advanceTimersByTime(5000);

      // Reassemble all chunked sequences and verify EVERY sequence is complete (zero truncated halves)
      // and the final decoded snapshot is rev === 3.
      const bySeq = new Map<number, { total: number; parts: Map<number, string> }>();
      for (const t of titles) {
        if (!t.startsWith('GLAMOUR:C:')) continue;
        const body = t.slice('GLAMOUR:C:'.length);
        const c1 = body.indexOf(':');
        const c2 = body.indexOf(':', c1 + 1);
        const seq = Number(body.slice(0, c1));
        const [idxStr, totStr] = body.slice(c1 + 1, c2).split('/');
        const idx = Number(idxStr);
        const total = Number(totStr);
        const slice = body.slice(c2 + 1);
        let ent = bySeq.get(seq);
        if (!ent) {
          ent = { total, parts: new Map() };
          bySeq.set(seq, ent);
        }
        ent.parts.set(idx, slice);
      }

      expect(bySeq.size).toBe(2); // #1 (in-flight) + #3 (#2 coalesced cleanly)
      const decodedRevs: number[] = [];
      for (const ent of bySeq.values()) {
        expect(ent.parts.size).toBe(ent.total);
        const full = Array.from({ length: ent.total }, (_, i) => ent.parts.get(i) ?? '').join('');
        const parsed = JSON.parse(full) as { data: { soundGen: number } };
        decodedRevs.push(parsed.data.soundGen);
      }
      expect(decodedRevs).toEqual([1, 3]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('enforces post-emit 16ms cooldown on single-frame titles, prevents offline HTTP/WS double-execution, preserves HTTP 4xx errors without flipping offline, guards overlapping HTTP polls, and ships CSP + docs parity', async () => {
    const bridgeHtml = fs.readFileSync(BRIDGE_HTML_PATH, 'utf8');
    const docsHtml = fs.readFileSync(DOCS_BRIDGE_HTML_PATH, 'utf8');
    expect(bridgeHtml).toBe(docsHtml);
    expect(bridgeHtml).toContain('http-equiv="Content-Security-Policy"');
    expect(bridgeHtml).toContain("connect-src http://127.0.0.1:* ws://127.0.0.1:*");

    vi.useFakeTimers();
    try {
      const titleEvents: Array<{ t: number; value: string }> = [];
      let curTitle = 'GLAMOUR_BOOT';
      const document = {
        get title() {
          return curTitle;
        },
        set title(v: string) {
          curTitle = v;
          titleEvents.push({ t: Date.now(), value: v });
        },
      };

      const hashListeners: Array<() => void> = [];
      const location = { hash: '#port=38471&token=tok2' };
      const window = {
        addEventListener: (ev: string, fn: () => void) => {
          if (ev === 'hashchange') hashListeners.push(fn);
        },
      };

      const wsSent: string[] = [];
      let lastWs: {
        readyState: number;
        onopen?: () => void;
        onmessage?: (ev: { data: string }) => void;
        onclose?: () => void;
        send: (d: string) => void;
        close: () => void;
      } | null = null;

      class FakeWebSocket {
        readyState = 0;
        onopen?: () => void;
        onmessage?: (ev: { data: string }) => void;
        onclose?: () => void;
        constructor() {
          lastWs = this;
        }
        send(data: string) {
          wsSent.push(data);
        }
        close() {
          this.readyState = 3;
        }
      }

      type FetchResponder = (
        url: string,
        init?: Record<string, unknown>,
      ) => Promise<{ ok: boolean; status: number; text: () => Promise<string> }>;
      let fetchResponder: FetchResponder = () =>
        Promise.resolve({ ok: true, status: 200, text: () => Promise.resolve('{"connected":true}') });
      const fetchCalls: Array<{ url: string; init?: Record<string, unknown> }> = [];

      const ctx = vm.createContext({
        window,
        document,
        location,
        WebSocket: FakeWebSocket,
        fetch: (url: string, init?: Record<string, unknown>) => {
          fetchCalls.push({ url, init });
          return fetchResponder(url, init);
        },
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

      // 1. Post-emit 16ms cooldown after single-frame GLAMOUR_READY prevents same-tick overwrite!
      expect(titleEvents).toHaveLength(1);
      expect(titleEvents[0].value).toMatch(/^GLAMOUR_READY:/);

      // Send a command while WS is still connecting (offline/connecting) and HTTP 200 succeeds ->
      // must NOT be queued for WS replay!
      location.hash =
        '#port=38471&token=tok2&seq=1&cmd=' + encodeURIComponent('{"cmd":"rescan_library"}');
      for (const fn of hashListeners) fn();
      await vi.advanceTimersByTimeAsync(1);
      // Even though HTTP 200 already resolved and queued status + snapshot, title must still hold
      // GLAMOUR_READY until the 16ms post-emit cooldown elapses!
      expect(titleEvents).toHaveLength(1);
      await vi.advanceTimersByTimeAsync(64);
      expect(titleEvents.length).toBeGreaterThanOrEqual(3);
      for (let i = 1; i < titleEvents.length; i++) {
        expect(titleEvents[i].t - titleEvents[i - 1].t).toBeGreaterThanOrEqual(16);
      }

      // Now open WS: the HTTP-200 command must NOT replay a second time over WS!
      lastWs!.readyState = 1;
      lastWs!.onopen?.();
      expect(wsSent).toEqual([]);

      // 2. Drop WS -> HTTP fallback with slow in-flight poll must NOT spawn overlapping polls!
      let resolveSlowPoll!: (v: { ok: boolean; status: number; text: () => Promise<string> }) => void;
      fetchResponder = (url) => {
        if (url.includes('/api/state')) {
          return new Promise((resolve) => {
            resolveSlowPoll = resolve;
          });
        }
        return Promise.resolve({
          ok: false,
          status: 400,
          text: () => Promise.resolve(JSON.stringify({ error: 'Unknown pack: bad_id' })),
        });
      };

      const stateCallsBefore = fetchCalls.filter((c) => c.url.includes('/api/state')).length;
      lastWs!.readyState = 3;
      lastWs!.onclose?.();
      // Advance across 3 HTTP poll intervals (2500ms * 3) while first poll is still pending:
      // Note: fetchWithTimeout aborts at 3500ms unless we stay under 3500ms; check at 2600ms (2nd interval).
      await vi.advanceTimersByTimeAsync(2600);
      expect(fetchCalls.filter((c) => c.url.includes('/api/state')).length).toBe(
        stateCallsBefore + 1,
      );
      resolveSlowPoll({
        ok: true,
        status: 200,
        text: () => Promise.resolve('{"connected":true,"localHeroes":[],"matchState":{"inMatch":false,"peers":[]}}'),
      });
      await vi.advanceTimersByTimeAsync(64);

      // 3. HTTP 400 validation error relays cmd_ack error AND does NOT flip transport to offline!
      const titlesBefore400 = titleEvents.length;
      location.hash =
        '#port=38471&token=tok2&seq=2&cmd=' +
        encodeURIComponent('{"cmd":"select_global_pack","packId":"bad_id","enabled":true}');
      for (const fn of hashListeners) fn();
      await vi.advanceTimersByTimeAsync(64);
      const after400 = titleEvents.slice(titlesBefore400).map((e) => e.value);
      expect(
        after400.some((t) => {
          if (!t.startsWith('GLAMOUR:1:')) return false;
          const idx = t.indexOf(':', 'GLAMOUR:1:'.length);
          if (idx < 0) return false;
          try {
            const parsed = JSON.parse(t.slice(idx + 1)) as { type?: string; error?: string };
            return parsed.type === 'cmd_ack' && parsed.error === 'Unknown pack: bad_id';
          } catch {
            return false;
          }
        }),
      ).toBe(true);
      expect(after400.some((t) => t.includes('"transport":"offline"'))).toBe(false);

      // 4. Genuine transport error while offline DOES queue for WS replay once WS opens.
      fetchResponder = () => Promise.reject(new Error('ECONNREFUSED'));
      // First trigger offline via failed poll or command
      location.hash =
        '#port=38471&token=tok2&seq=3&cmd=' + encodeURIComponent('{"cmd":"select_local_mod","heroSlug":"atlas","modId":null}');
      for (const fn of hashListeners) fn();
      await vi.advanceTimersByTimeAsync(64);
      // Now httpConnected is false -> mutating command while offline emits cmd_ack error and is NOT queued,
      // while idempotent rescan_library queues cleanly for WS replay without contradicting cmd_ack.
      const titlesBeforeMutOffline = titleEvents.length;
      location.hash =
        '#port=38471&token=tok2&seq=4&cmd=' +
        encodeURIComponent('{"cmd":"update_settings","patch":{"hideNsfw":false}}');
      for (const fn of hashListeners) fn();
      await vi.advanceTimersByTimeAsync(64);
      const afterMutOffline = titleEvents.slice(titlesBeforeMutOffline).map((e) => e.value);
      expect(
        afterMutOffline.some((t) => t.includes('"type":"cmd_ack"') && t.includes('"ok":false') && t.includes('"seq":4')),
      ).toBe(true);

      location.hash =
        '#port=38471&token=tok2&seq=5&cmd=' + encodeURIComponent('{"cmd":"rescan_library"}');
      for (const fn of hashListeners) fn();
      await vi.advanceTimersByTimeAsync(64);

      lastWs!.readyState = 1;
      lastWs!.onopen?.();
      expect(wsSent).toEqual(['{"cmd":"rescan_library","seq":5}']);
    } finally {
      vi.useRealTimers();
    }
  });

  it('escapes spaces and non-ASCII surrogates in document.title frames so Blink CanonicalizedTitle cannot corrupt chunked JSON', () => {
    vi.useFakeTimers();
    try {
      const titles: string[] = [];
      let lastWs: {
        readyState: number;
        onopen: (() => void) | null;
        onmessage: ((ev: { data: string }) => void) | null;
      } | null = null;
      const location = { hash: '#port=38471&token=tok3' };
      const document = {
        get title() {
          return titles[titles.length - 1] ?? '';
        },
        set title(v: string) {
          // Simulate Blink Document::CanonicalizedTitle: trim + collapse ASCII whitespace.
          titles.push(v.replace(/[ \t\r\n\f]+/g, ' ').trim());
        },
      };
      const ctx = vm.createContext({
        window: { addEventListener: () => {} },
        document,
        location,
        WebSocket: class {
          readyState = 0;
          onopen: (() => void) | null = null;
          onmessage: ((ev: { data: string }) => void) | null = null;
          onerror: (() => void) | null = null;
          onclose: (() => void) | null = null;
          constructor() {
            lastWs = this;
          }
          send() {}
          close() {}
        },
        fetch: () => Promise.reject(new Error('offline')),
        setTimeout,
        clearTimeout,
        encodeURIComponent,
        decodeURIComponent,
        JSON,
        Math,
        Number,
        Object,
        String,
        AbortController,
      });

      vm.runInContext(extractBridgeScript(), ctx);
      lastWs!.readyState = 1;
      lastWs!.onopen?.();
      vi.advanceTimersByTime(64);

      const bigSnap = JSON.stringify({
        type: 'state_snapshot',
        data: {
          padding: 'x'.repeat(2950),
          status: 'Blocked: Unverified Upload',
          player: '  🔥  Grey  Talon  ',
        },
      });
      lastWs!.onmessage?.({ data: bigSnap });
      vi.advanceTimersByTime(2000);

      const parts = new Map<number, string>();
      let total = 0;
      for (const t of titles) {
        if (!t.startsWith('GLAMOUR:C:')) continue;
        // Every chunk must be pure printable non-whitespace ASCII (no spaces or surrogates).
        expect(/^[!-~]+$/.test(t)).toBe(true);
        const body = t.slice('GLAMOUR:C:'.length);
        const c1 = body.indexOf(':');
        const c2 = body.indexOf(':', c1 + 1);
        const [idxStr, totStr] = body.slice(c1 + 1, c2).split('/');
        total = Number(totStr);
        parts.set(Number(idxStr), body.slice(c2 + 1));
      }
      expect(total).toBeGreaterThanOrEqual(2);
      const assembled = Array.from({ length: total }, (_, i) => parts.get(i) ?? '').join('');
      const decoded = JSON.parse(assembled) as { data: { status: string; player: string } };
      expect(decoded.data.status).toBe('Blocked: Unverified Upload');
      expect(decoded.data.player).toBe('  🔥  Grey  Talon  ');
    } finally {
      vi.useRealTimers();
    }
  });
});
