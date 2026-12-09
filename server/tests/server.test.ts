import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import {
  buildSignedAuthHeaders,
  deriveDeviceId,
  generateDeviceKeypair,
  sha256Hex,
  signAuthMessage,
  verifySignedRequest,
} from "../src/auth";
import {
  isGbRecordNsfw,
  parseGbIndexResponse,
  parseGbProfileFiles,
  syncGameBananaDeadlockMods,
} from "../src/gb_sync";
import worker, { type Env, MatchRoom } from "../src/index";
import {
  GB_SYNC_STATE_KEY,
  type StoredModIndexRecord,
  emptyFlagReporters,
  getGbModRecord,
  putModIndexRecord,
} from "../src/index_store";
import {
  AUTH_ACTIONS,
  AUTH_HEADER_PUBKEY,
  AUTH_HEADER_SIG,
  AUTH_HEADER_TS,
  type FlagResponse,
  type HeroModDescriptor,
  MAX_SLICE_BYTES,
  type ResolveHashResponse,
  type RoomStateMessage,
  SLICE_HEADER_HAS_AUDIO,
  SLICE_HEADER_HAS_VISUALS,
  SLICE_HEADER_HERO,
  SLICE_HEADER_NAME,
  type ServerRoomMessage,
  type UploadSliceResponse,
} from "../src/protocol";

// ---------------------------------------------------------------------------
// In-memory Cloudflare runtime mocks (KV, R2, Durable Objects, WebSocketPair)
// ---------------------------------------------------------------------------

class MemoryKVNamespace {
  readonly store = new Map<string, string>();

  async get(key: string, type?: "text" | "json" | "arrayBuffer" | "stream"): Promise<unknown> {
    const val = this.store.get(key);
    if (val === undefined) {
      return null;
    }
    if (type === "json") {
      return JSON.parse(val);
    }
    return val;
  }

  async put(key: string, value: string): Promise<void> {
    this.store.set(key, value);
  }

  async delete(key: string): Promise<void> {
    this.store.delete(key);
  }
}

interface StoredR2Entry {
  bytes: Uint8Array;
  httpMetadata?: R2HTTPMetadata;
  customMetadata?: Record<string, string>;
}

class MemoryR2Bucket {
  readonly objects = new Map<string, StoredR2Entry>();
  putCount = 0;

  async head(key: string): Promise<R2Object | null> {
    const entry = this.objects.get(key);
    if (!entry) {
      return null;
    }
    return {
      key,
      size: entry.bytes.byteLength,
      httpMetadata: entry.httpMetadata,
      customMetadata: entry.customMetadata,
    } as unknown as R2Object;
  }

  async put(
    key: string,
    value: Uint8Array | ArrayBuffer | string,
    options?: R2PutOptions,
  ): Promise<R2Object> {
    this.putCount++;
    let bytes: Uint8Array;
    if (typeof value === "string") {
      bytes = new TextEncoder().encode(value);
    } else if (value instanceof ArrayBuffer) {
      bytes = new Uint8Array(value.slice(0));
    } else {
      bytes = new Uint8Array(value);
    }
    this.objects.set(key, {
      bytes,
      httpMetadata: options?.httpMetadata as R2HTTPMetadata | undefined,
      customMetadata: options?.customMetadata,
    });
    return {
      key,
      size: bytes.byteLength,
      httpMetadata: options?.httpMetadata,
      customMetadata: options?.customMetadata,
    } as unknown as R2Object;
  }

  async get(key: string): Promise<R2ObjectBody | null> {
    const entry = this.objects.get(key);
    if (!entry) {
      return null;
    }
    const copy = new Uint8Array(entry.bytes);
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(copy);
        controller.close();
      },
    });
    return {
      key,
      size: entry.bytes.byteLength,
      httpMetadata: entry.httpMetadata,
      customMetadata: entry.customMetadata,
      body,
    } as unknown as R2ObjectBody;
  }
}

class MockWebSocket {
  peer!: MockWebSocket;
  readyState = 1; // OPEN
  closed = false;
  closeCode?: number;
  closeReason?: string;
  readonly received: string[] = [];
  private attachment: unknown = null;
  private onPeerMessage?: (data: string | ArrayBuffer) => void | Promise<void>;
  private onPeerClose?: (code: number, reason: string, wasClean: boolean) => void | Promise<void>;

  serializeAttachment(value: unknown): void {
    this.attachment = value === undefined ? null : JSON.parse(JSON.stringify(value));
  }

  deserializeAttachment(): unknown {
    return this.attachment === null ? null : JSON.parse(JSON.stringify(this.attachment));
  }

  _bindServerHandlers(
    onMessage: (data: string | ArrayBuffer) => void | Promise<void>,
    onClose: (code: number, reason: string, wasClean: boolean) => void | Promise<void>,
  ): void {
    this.onPeerMessage = onMessage;
    this.onPeerClose = onClose;
  }

  send(data: string | ArrayBuffer): void {
    if (this.closed) {
      throw new Error("Socket is closed");
    }
    if (this.peer.onPeerMessage) {
      void this.peer.onPeerMessage(data);
    } else if (typeof data === "string") {
      this.peer.received.push(data);
    }
  }

  async sendAndWait(data: string): Promise<void> {
    if (this.closed) {
      throw new Error("Socket is closed");
    }
    if (this.peer.onPeerMessage) {
      await this.peer.onPeerMessage(data);
    } else {
      this.peer.received.push(data);
    }
  }

  close(code = 1000, reason = ""): void {
    if (this.closed) {
      return;
    }
    this.closed = true;
    this.readyState = 3;
    this.closeCode = code;
    this.closeReason = reason;
    this.peer.closed = true;
    this.peer.readyState = 3;
    this.peer.closeCode = code;
    this.peer.closeReason = reason;
  }

  async closeFromClient(code = 1000, reason = "Client disconnect"): Promise<void> {
    if (this.closed) {
      return;
    }
    this.close(code, reason);
    if (this.peer.onPeerClose) {
      await this.peer.onPeerClose(code, reason, code === 1000);
    }
  }

  parsedMessages(): ServerRoomMessage[] {
    return this.received.map((raw) => JSON.parse(raw) as ServerRoomMessage);
  }

  lastMessage(): ServerRoomMessage | undefined {
    const last = this.received[this.received.length - 1];
    return last ? (JSON.parse(last) as ServerRoomMessage) : undefined;
  }
}

class MockWebSocketPair {
  0: MockWebSocket;
  1: MockWebSocket;

  constructor() {
    const client = new MockWebSocket();
    const server = new MockWebSocket();
    client.peer = server;
    server.peer = client;
    this[0] = client;
    this[1] = server;
  }
}

class MockDurableObjectStorage {
  private readonly data = new Map<string, unknown>();

  async get<T>(key: string): Promise<T | undefined> {
    return this.data.get(key) as T | undefined;
  }

  async put<T>(key: string, value: T): Promise<void> {
    this.data.set(key, value);
  }
}

class MockDurableObjectState {
  readonly storage = new MockDurableObjectStorage();
  private readonly sockets = new Set<MockWebSocket>();
  private instance!: MatchRoom;

  attachRoom(room: MatchRoom): void {
    this.instance = room;
  }

  acceptWebSocket(ws: WebSocket): void {
    const mockWs = ws as unknown as MockWebSocket;
    this.sockets.add(mockWs);
    mockWs._bindServerHandlers(
      async (data) => {
        await this.instance.webSocketMessage(ws, data);
      },
      async (code, reason, wasClean) => {
        this.sockets.delete(mockWs);
        await this.instance.webSocketClose(ws, code, reason, wasClean);
      },
    );
  }

  getWebSockets(): WebSocket[] {
    return Array.from(this.sockets).filter((s) => !s.closed) as unknown as WebSocket[];
  }
}

class MockDurableObjectNamespace {
  private readonly rooms = new Map<string, MatchRoom>();
  private readonly envFactory: () => Env;

  constructor(envFactory: () => Env) {
    this.envFactory = envFactory;
  }

  idFromName(name: string): DurableObjectId {
    return { name, toString: () => name } as unknown as DurableObjectId;
  }

  get(id: DurableObjectId): DurableObjectStub {
    const key = id.toString();
    let room = this.rooms.get(key);
    if (!room) {
      const state = new MockDurableObjectState();
      room = new MatchRoom(state as unknown as DurableObjectState, this.envFactory());
      state.attachRoom(room);
      this.rooms.set(key, room);
    }
    return {
      fetch: (input: RequestInfo | URL, init?: RequestInit) => {
        const req = input instanceof Request ? input : new Request(input, init);
        return room!.fetch(req);
      },
    } as unknown as DurableObjectStub;
  }
}

function createTestEnv(overrides?: Partial<Pick<Env, "NSFW_FLAG_THRESHOLD" | "CHEAT_FLAG_THRESHOLD">>): {
  env: Env;
  kv: MemoryKVNamespace;
  r2: MemoryR2Bucket;
  ctx: ExecutionContext;
} {
  const kv = new MemoryKVNamespace();
  const r2 = new MemoryR2Bucket();
  let env!: Env;
  const rooms = new MockDurableObjectNamespace(() => env);

  env = {
    MATCH_ROOMS: rooms as unknown as DurableObjectNamespace,
    MOD_SLICES: r2 as unknown as R2Bucket,
    MOD_INDEX: kv as unknown as KVNamespace,
    NSFW_FLAG_THRESHOLD: overrides?.NSFW_FLAG_THRESHOLD ?? "3",
    CHEAT_FLAG_THRESHOLD: overrides?.CHEAT_FLAG_THRESHOLD ?? "5",
    GAMEBANANA_GAME_ID: "20948",
  };

  const ctx = {
    waitUntil: () => undefined,
    passThroughOnException: () => undefined,
  } as unknown as ExecutionContext;

  return { env, kv, r2, ctx };
}

function makeVpkBytes(payloadText = "hero-vpk-slice"): Uint8Array {
  const payload = new TextEncoder().encode(payloadText);
  const out = new Uint8Array(4 + payload.byteLength);
  // Little-endian 0x55AA1234 -> [0x34, 0x12, 0xAA, 0x55]
  out[0] = 0x34;
  out[1] = 0x12;
  out[2] = 0xaa;
  out[3] = 0x55;
  out.set(payload, 4);
  return out;
}

function makeSyncBundleBytes(payloadText = "synclock-bundle-slice"): Uint8Array {
  const payload = new TextEncoder().encode(payloadText);
  const out = new Uint8Array(4 + payload.byteLength);
  out.set([0x53, 0x59, 0x4e, 0x43], 0); // "SYNC"
  out.set(payload, 4);
  return out;
}

async function callWorker(request: Request, env: Env, ctx: ExecutionContext): Promise<Response> {
  return await worker.fetch!(
    request as unknown as Request<unknown, IncomingRequestCfProperties>,
    env,
    ctx,
  );
}

async function connectToMatchRoom(env: Env, ctx: ExecutionContext, matchId: string): Promise<MockWebSocket> {
  const req = new Request(`https://synclock.test/v1/match/${matchId}/ws`, {
    method: "GET",
    headers: { Upgrade: "websocket" },
  });
  const res = await callWorker(req, env, ctx);
  expect(res.status).toBe(101);
  const ws = (res as unknown as { webSocket: MockWebSocket }).webSocket;
  expect(ws).toBeDefined();
  return ws;
}

async function joinPeer(
  ws: MockWebSocket,
  matchId: string,
  rosterHeroes: string[],
  mods: Record<string, HeroModDescriptor>,
  keypairOverride?: Awaited<ReturnType<typeof generateDeviceKeypair>>,
  tsOverride?: number,
): Promise<Awaited<ReturnType<typeof generateDeviceKeypair>>> {
  const kp = keypairOverride ?? (await generateDeviceKeypair());
  const ts = tsOverride ?? Math.floor(Date.now() / 1000);
  const matchHash = await sha256Hex(matchId);
  const sig = await signAuthMessage(kp.privateKey, ts, AUTH_ACTIONS.MATCH_JOIN, matchHash);

  await ws.sendAndWait(
    JSON.stringify({
      type: "join",
      deviceId: kp.deviceId,
      pubKeyHex: kp.pubKeyHex,
      ts,
      sig,
      rosterHeroes,
      mods,
    }),
  );
  return kp;
}

const originalWebSocketPair = (globalThis as Record<string, unknown>).WebSocketPair;

beforeEach(() => {
  (globalThis as Record<string, unknown>).WebSocketPair = MockWebSocketPair;
});

afterEach(() => {
  if (originalWebSocketPair === undefined) {
    delete (globalThis as Record<string, unknown>).WebSocketPair;
  } else {
    (globalThis as Record<string, unknown>).WebSocketPair = originalWebSocketPair;
  }
});

// ---------------------------------------------------------------------------
// 1. Health & Ed25519 Device Authentication Tests
// ---------------------------------------------------------------------------

describe("Health & Ed25519 Device Auth", () => {
  it("GET /health returns service status", async () => {
    const { env, ctx } = createTestEnv();
    const res = await worker.fetch!(new Request("https://synclock.test/health"), env, ctx);
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ ok: true, service: "synclock-server" });
  });

  it("GET /bridge.html serves canonical Panorama bridge HTML matching panorama/bridge-page and docs/", async () => {
    const { env, ctx } = createTestEnv();
    const res = await callWorker(new Request("https://synclock.test/bridge.html"), env, ctx);
    expect(res.status).toBe(200);
    expect(res.headers.get("Content-Type")).toContain("text/html");
    const html = await res.text();
    expect(html).toContain("SYNCLOCK_READY");

    const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
    const canonical = fs.readFileSync(
      path.join(repoRoot, "panorama", "bridge-page", "bridge.html"),
      "utf8",
    );
    const docsCopy = fs.readFileSync(path.join(repoRoot, "docs", "bridge.html"), "utf8");
    expect(html).toBe(canonical);
    expect(docsCopy).toBe(canonical);
  });

  it("verifies valid Ed25519 signature and derives deterministic deviceId", async () => {
    const kp = await generateDeviceKeypair();
    expect(kp.pubKeyHex).toMatch(/^[0-9a-f]{64}$/);
    expect(kp.deviceId).toMatch(/^[0-9a-f]{64}$/);
    expect(await deriveDeviceId(kp.pubKeyHex)).toBe(kp.deviceId);

    const now = 1_750_000_000;
    const payloadHash = await sha256Hex("match-999");
    const sigHex = await signAuthMessage(kp.privateKey, now, AUTH_ACTIONS.MATCH_JOIN, payloadHash);

    const verified = await verifySignedRequest({
      pubKeyHex: kp.pubKeyHex,
      ts: now,
      sigHex,
      action: AUTH_ACTIONS.MATCH_JOIN,
      payloadSha256: payloadHash,
      expectedDeviceId: kp.deviceId,
      nowSeconds: now + 120,
    });

    expect(verified).toEqual({
      ok: true,
      deviceId: kp.deviceId,
      pubKeyHex: kp.pubKeyHex,
      ts: now,
    });
  });

  it("rejects tampered signature, wrong action, wrong deviceId, and expired timestamp", async () => {
    const kp = await generateDeviceKeypair();
    const now = 1_750_000_000;
    const payloadHash = await sha256Hex("payload-data");
    const sigHex = await signAuthMessage(kp.privateKey, now, AUTH_ACTIONS.FLAG, payloadHash);

    // Flip last hex nibble of signature
    const tamperedSig = sigHex.slice(0, -1) + (sigHex.endsWith("0") ? "1" : "0");
    const tampered = await verifySignedRequest({
      pubKeyHex: kp.pubKeyHex,
      ts: now,
      sigHex: tamperedSig,
      action: AUTH_ACTIONS.FLAG,
      payloadSha256: payloadHash,
      nowSeconds: now,
    });
    expect(tampered.ok).toBe(false);
    if (!tampered.ok) {
      expect(tampered.status).toBe(401);
    }

    // Wrong action
    const wrongAction = await verifySignedRequest({
      pubKeyHex: kp.pubKeyHex,
      ts: now,
      sigHex,
      action: AUTH_ACTIONS.PUT_SLICE,
      payloadSha256: payloadHash,
      nowSeconds: now,
    });
    expect(wrongAction.ok).toBe(false);

    // Wrong deviceId claim
    const wrongDevice = await verifySignedRequest({
      pubKeyHex: kp.pubKeyHex,
      ts: now,
      sigHex,
      action: AUTH_ACTIONS.FLAG,
      payloadSha256: payloadHash,
      expectedDeviceId: "a".repeat(64),
      nowSeconds: now,
    });
    expect(wrongDevice.ok).toBe(false);

    // Expired timestamp (> 300s old)
    const expired = await verifySignedRequest({
      pubKeyHex: kp.pubKeyHex,
      ts: now - 301,
      sigHex: await signAuthMessage(kp.privateKey, now - 301, AUTH_ACTIONS.FLAG, payloadHash),
      action: AUTH_ACTIONS.FLAG,
      payloadSha256: payloadHash,
      nowSeconds: now,
    });
    expect(expired.ok).toBe(false);
    if (!expired.ok) {
      expect(expired.status).toBe(401);
      expect(expired.error).toContain("replay window");
    }

    // Future timestamp (> 300s ahead)
    const future = await verifySignedRequest({
      pubKeyHex: kp.pubKeyHex,
      ts: now + 301,
      sigHex: await signAuthMessage(kp.privateKey, now + 301, AUTH_ACTIONS.FLAG, payloadHash),
      action: AUTH_ACTIONS.FLAG,
      payloadSha256: payloadHash,
      nowSeconds: now,
    });
    expect(future.ok).toBe(false);
  });
});

// ---------------------------------------------------------------------------
// 2. MatchRoom Durable Object Tests (2-12 peers, fan-out, NSFW enrichment)
// ---------------------------------------------------------------------------

describe("MatchRoom Durable Object", () => {
  it("supports 2 to 12 peer joins, fan-out room_state, hero_confirmed, ping/pong, and disconnect cleanup", async () => {
    const { env, ctx } = createTestEnv();
    const matchId = "deadlock-match-42";
    const sockets: MockWebSocket[] = [];
    const keypairs: Awaited<ReturnType<typeof generateDeviceKeypair>>[] = [];

    // Join 12 peers (full 6v6 match)
    for (let i = 0; i < 12; i++) {
      const ws = await connectToMatchRoom(env, ctx, matchId);
      const sliceHash = await sha256Hex(`peer-${i}-slice`);
      const mod: HeroModDescriptor = {
        heroSlug: "atlas",
        sliceSha256: sliceHash,
        source: "r2",
        displayName: `Peer ${i} Atlas`,
        byteSize: 4096,
        hasVisuals: true,
        hasAudio: true,
        nsfw: false,
        verifiedSfw: true, // Client tries to spoof verifiedSfw on R2 mod; server must force false.
      };
      const kp = await joinPeer(ws, matchId, ["atlas", "nano"], { atlas: mod });
      sockets.push(ws);
      keypairs.push(kp);

      const latest = ws.lastMessage() as RoomStateMessage;
      expect(latest.type).toBe("room_state");
      expect(latest.matchId).toBe(matchId);
      expect(latest.peers).toHaveLength(i + 1);
      const selfPeer = latest.peers.find((p) => p.deviceId === kp.deviceId);
      expect(selfPeer?.mods.atlas?.verifiedSfw).toBe(false);
      expect(selfPeer?.mods.atlas?.downloadUrl).toBe(`/v1/slices/${sliceHash}`);
    }

    // All 12 peers received the 12-peer fan-out
    for (const ws of sockets) {
      const last = ws.lastMessage() as RoomStateMessage;
      expect(last.type).toBe("room_state");
      expect(last.peers).toHaveLength(12);
    }

    // 13th distinct peer is rejected (room full)
    const extraWs = await connectToMatchRoom(env, ctx, matchId);
    await joinPeer(extraWs, matchId, ["haze"], {});
    expect(extraWs.lastMessage()).toEqual({ type: "error", message: "Match room is full" });
    expect(extraWs.closed).toBe(true);
    expect(extraWs.closeCode).toBe(4003);

    // Ping/pong works
    await sockets[0]!.sendAndWait(JSON.stringify({ type: "ping" }));
    expect(sockets[0]!.lastMessage()).toEqual({ type: "pong" });

    // Peer 0 confirms hero -> broadcast to all 12 peers
    await sockets[0]!.sendAndWait(JSON.stringify({ type: "hero_confirmed", heroSlug: "atlas" }));
    for (const ws of sockets) {
      const state = ws.lastMessage() as RoomStateMessage;
      expect(state.type).toBe("room_state");
      const p0 = state.peers.find((p) => p.deviceId === keypairs[0]!.deviceId);
      expect(p0?.confirmedHero).toBe("atlas");
    }

    // Peer 11 leaves explicitly -> remaining 11 receive updated room_state
    await sockets[11]!.sendAndWait(JSON.stringify({ type: "leave" }));
    expect(sockets[11]!.closed).toBe(true);
    const afterLeave = sockets[0]!.lastMessage() as RoomStateMessage;
    expect(afterLeave.peers).toHaveLength(11);
    expect(afterLeave.peers.some((p) => p.deviceId === keypairs[11]!.deviceId)).toBe(false);

    // Peer 10 disconnects abruptly -> remaining 10 receive updated room_state
    await sockets[10]!.closeFromClient(1006, "Network drop");
    const afterDrop = sockets[0]!.lastMessage() as RoomStateMessage;
    expect(afterDrop.peers).toHaveLength(10);
    expect(afterDrop.peers.some((p) => p.deviceId === keypairs[10]!.deviceId)).toBe(false);

    // Same deviceId reconnecting replaces old socket cleanly without duplicating peer
    const reconnectWs = await connectToMatchRoom(env, ctx, matchId);
    await joinPeer(reconnectWs, matchId, ["atlas"], {}, keypairs[0]!);
    expect(sockets[0]!.closed).toBe(true);
    expect(sockets[0]!.closeCode).toBe(4002);
    const afterReconnect = reconnectWs.lastMessage() as RoomStateMessage;
    expect(afterReconnect.peers).toHaveLength(10);
    expect(
      afterReconnect.peers.filter((p) => p.deviceId === keypairs[0]!.deviceId),
    ).toHaveLength(1);
  });

  it("rejects hero_confirmed before join and non-upgrade HTTP requests to match WS route", async () => {
    const { env, ctx } = createTestEnv();

    const noUpgradeRes = await callWorker(
      new Request("https://synclock.test/v1/match/room-no-ws/ws"),
      env,
      ctx,
    );
    expect(noUpgradeRes.status).toBe(426);

    const ws = await connectToMatchRoom(env, ctx, "room-unauth-confirm");
    await ws.sendAndWait(JSON.stringify({ type: "hero_confirmed", heroSlug: "nano" }));
    expect(ws.lastMessage()).toEqual({
      type: "error",
      message: "Must join room before confirming hero",
    });
  });

  it("enriches HeroModDescriptor server-side, overriding self-reported nsfw: false and dropping blocked mods", async () => {
    const { env, ctx } = createTestEnv();
    const matchId = "deadlock-match-nsfw";

    const nsfwHash = await sha256Hex("community-nsfw-mod");
    const sfwGbHash = await sha256Hex("verified-sfw-gb-mod");
    const cheatHash = await sha256Hex("blocked-cheat-mod");

    // Seed MOD_INDEX with server-authoritative states
    const nsfwRecord: StoredModIndexRecord = {
      sha256: nsfwHash,
      source: "gamebanana",
      gbModId: 5001,
      gbFileId: 9001,
      downloadUrl: "https://files.gamebanana.com/mods/nsfw_pack.zip",
      displayName: "Flagged Skin",
      sourceNsfw: true,
      nsfw: true,
      verifiedSfw: false,
      blocked: false,
      flagCounts: { nsfw: 4, broken: 0, cheat: 0 },
      flagReporters: { nsfw: ["d1", "d2", "d3", "d4"], broken: [], cheat: [] },
      updatedAt: "2026-12-08T00:00:00.000Z",
    };

    const sfwGbRecord: StoredModIndexRecord = {
      sha256: sfwGbHash,
      source: "gamebanana",
      gbModId: 5002,
      gbFileId: 9002,
      downloadUrl: "https://files.gamebanana.com/mods/clean_skin.zip",
      displayName: "Clean Skin",
      sourceNsfw: false,
      nsfw: false,
      verifiedSfw: true,
      blocked: false,
      flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
      flagReporters: emptyFlagReporters(),
      updatedAt: "2026-12-08T00:00:00.000Z",
    };

    const blockedRecord: StoredModIndexRecord = {
      sha256: cheatHash,
      source: "r2",
      sourceNsfw: false,
      nsfw: false,
      verifiedSfw: false,
      blocked: true,
      flagCounts: { nsfw: 0, broken: 0, cheat: 5 },
      flagReporters: { nsfw: [], broken: [], cheat: ["c1", "c2", "c3", "c4", "c5"] },
      updatedAt: "2026-12-08T00:00:00.000Z",
    };

    await putModIndexRecord(env.MOD_INDEX, nsfwRecord);
    await putModIndexRecord(env.MOD_INDEX, sfwGbRecord);
    await putModIndexRecord(env.MOD_INDEX, blockedRecord);

    const peer1Ws = await connectToMatchRoom(env, ctx, matchId);
    const peer2Ws = await connectToMatchRoom(env, ctx, matchId);

    const kp1 = await joinPeer(peer1Ws, matchId, ["nano", "atlas", "haze"], {
      nano: {
        heroSlug: "nano",
        sliceSha256: nsfwHash,
        source: "gamebanana",
        gbModId: 5001,
        gbFileId: 9001,
        downloadUrl: "https://evil.example/fake.vpk",
        displayName: "Totally SFW Trust Me",
        byteSize: 2048,
        hasVisuals: true,
        hasAudio: false,
        nsfw: false, // Self-reported false MUST be overridden to true!
        verifiedSfw: true, // MUST be overridden to false!
      },
      atlas: {
        heroSlug: "atlas",
        sliceSha256: sfwGbHash,
        source: "gamebanana",
        gbModId: 5002,
        gbFileId: 9002,
        displayName: "Clean Skin",
        byteSize: 4096,
        hasVisuals: true,
        hasAudio: true,
        nsfw: false,
        verifiedSfw: false,
      },
      haze: {
        heroSlug: "haze",
        sliceSha256: cheatHash,
        source: "r2",
        displayName: "Wallhack Material",
        byteSize: 1024,
        hasVisuals: true,
        hasAudio: false,
        nsfw: false,
        verifiedSfw: false,
      },
    });

    await joinPeer(peer2Ws, matchId, ["inferno"], {});

    const stateSeenByPeer2 = peer2Ws.lastMessage() as RoomStateMessage;
    expect(stateSeenByPeer2.type).toBe("room_state");
    const peer1 = stateSeenByPeer2.peers.find((p) => p.deviceId === kp1.deviceId)!;
    expect(peer1).toBeDefined();

    // NSFW mod had nsfw flipped to true, verifiedSfw forced false, and URL replaced with verified GB URL
    expect(peer1.mods.nano?.nsfw).toBe(true);
    expect(peer1.mods.nano?.verifiedSfw).toBe(false);
    expect(peer1.mods.nano?.downloadUrl).toBe("https://files.gamebanana.com/mods/nsfw_pack.zip");

    // Verified GameBanana SFW mod is marked verifiedSfw: true
    expect(peer1.mods.atlas?.nsfw).toBe(false);
    expect(peer1.mods.atlas?.verifiedSfw).toBe(true);
    expect(peer1.mods.atlas?.downloadUrl).toBe("https://files.gamebanana.com/mods/clean_skin.zip");

    // Blocked cheat mod is completely stripped from room_state
    expect(peer1.mods.haze).toBeUndefined();
  });

  it("rejects WebSocket join with expired timestamp or bad signature", async () => {
    const { env, ctx } = createTestEnv();
    const matchId = "deadlock-match-auth";
    const kp = await generateDeviceKeypair();

    // Expired timestamp
    const wsExpired = await connectToMatchRoom(env, ctx, matchId);
    const oldTs = Math.floor(Date.now() / 1000) - 600;
    await joinPeer(wsExpired, matchId, ["atlas"], {}, kp, oldTs);
    expect(wsExpired.lastMessage()?.type).toBe("error");
    expect(wsExpired.closed).toBe(true);
    expect(wsExpired.closeCode).toBe(4001);

    // Invalid signature
    const wsBadSig = await connectToMatchRoom(env, ctx, matchId);
    await wsBadSig.sendAndWait(
      JSON.stringify({
        type: "join",
        deviceId: kp.deviceId,
        pubKeyHex: kp.pubKeyHex,
        ts: Math.floor(Date.now() / 1000),
        sig: "00".repeat(64),
        rosterHeroes: ["atlas"],
        mods: {},
      }),
    );
    expect(wsBadSig.lastMessage()?.type).toBe("error");
    expect(wsBadSig.closed).toBe(true);
    expect(wsBadSig.closeCode).toBe(4001);
  });
});

// ---------------------------------------------------------------------------
// 3. R2 Slice Upload, Deduplication, Magic Validation & Download Tests
// ---------------------------------------------------------------------------

describe("Slice Storage API (/v1/slices/:sha256 & /v1/resolve-hash)", () => {
  it("uploads valid VPK and SYNC slices, deduplicates in R2, indexes in KV, and serves immutable GET", async () => {
    const { env, r2, ctx } = createTestEnv();
    const kp = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // 1. Valid VPK slice upload -> 201 Created
    const vpkBytes = makeVpkBytes("abrams-ed-edd-n-eddy-sfx-and-model");
    const vpkHash = await sha256Hex(vpkBytes);
    const putHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      vpkHash,
    );

    const putRes1 = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${vpkHash}`, {
        method: "PUT",
        headers: {
          ...putHeaders,
          [SLICE_HEADER_HERO]: "atlas",
          [SLICE_HEADER_NAME]: "Abrams Custom Pack",
          [SLICE_HEADER_HAS_VISUALS]: "true",
          [SLICE_HEADER_HAS_AUDIO]: "true",
        },
        body: vpkBytes,
      }),
      env,
      ctx,
    );
    expect(putRes1.status).toBe(201);
    const body1 = (await putRes1.json()) as UploadSliceResponse;
    expect(body1.deduplicated).toBe(false);
    expect(body1.descriptor).toEqual({
      heroSlug: "atlas",
      sliceSha256: vpkHash,
      source: "r2",
      downloadUrl: `/v1/slices/${vpkHash}`,
      displayName: "Abrams Custom Pack",
      byteSize: vpkBytes.byteLength,
      hasVisuals: true,
      hasAudio: true,
      nsfw: false,
      verifiedSfw: false,
    });
    expect(r2.putCount).toBe(1);

    // 2. Duplicate upload of exact same bytes -> 200 OK, deduplicated: true, no second R2.put
    const putRes2 = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${vpkHash}`, {
        method: "PUT",
        headers: putHeaders,
        body: vpkBytes,
      }),
      env,
      ctx,
    );
    expect(putRes2.status).toBe(200);
    const body2 = (await putRes2.json()) as UploadSliceResponse;
    expect(body2.deduplicated).toBe(true);
    expect(r2.putCount).toBe(1);

    // 3. POST /v1/resolve-hash finds indexed entry without leaking flagReporters
    const resolveRes = await worker.fetch!(
      new Request("https://synclock.test/v1/resolve-hash", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ sha256: vpkHash }),
      }),
      env,
      ctx,
    );
    expect(resolveRes.status).toBe(200);
    const resolved = (await resolveRes.json()) as ResolveHashResponse;
    expect(resolved.found).toBe(true);
    expect(resolved.entry?.sha256).toBe(vpkHash);
    expect(resolved.entry?.source).toBe("r2");
    expect(resolved.entry?.verifiedSfw).toBe(false);
    expect("flagReporters" in (resolved.entry as object)).toBe(false);

    // 4. GET /v1/slices/:sha256 streams exact bytes with immutable cache headers & ETag
    const getRes = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${vpkHash}`),
      env,
      ctx,
    );
    expect(getRes.status).toBe(200);
    expect(getRes.headers.get("Cache-Control")).toBe("public, max-age=31536000, immutable");
    expect(getRes.headers.get("ETag")).toBe(`"${vpkHash}"`);
    const downloaded = new Uint8Array(await getRes.arrayBuffer());
    expect(downloaded).toEqual(vpkBytes);

    // Conditional 304 Not Modified on matching ETag
    const get304 = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${vpkHash}`, {
        headers: { "If-None-Match": `"${vpkHash}"` },
      }),
      env,
      ctx,
    );
    expect(get304.status).toBe(304);

    // 5. Valid Synclock SYNC bundle header also accepted
    const syncBytes = makeSyncBundleBytes("nano-custom-bundle");
    const syncHash = await sha256Hex(syncBytes);
    const syncHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      syncHash,
    );
    const syncPut = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${syncHash}`, {
        method: "PUT",
        headers: syncHeaders,
        body: syncBytes,
      }),
      env,
      ctx,
    );
    expect(syncPut.status).toBe(201);
  });

  it("rejects hash mismatch, invalid magic header, unauthenticated upload, and >40 MiB payloads", async () => {
    const { env, ctx } = createTestEnv();
    const kp = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // 1. Unauthenticated upload -> 401
    const vpkBytes = makeVpkBytes("unauth-slice");
    const vpkHash = await sha256Hex(vpkBytes);
    const unauthRes = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${vpkHash}`, {
        method: "PUT",
        body: vpkBytes,
      }),
      env,
      ctx,
    );
    expect(unauthRes.status).toBe(401);

    // 2. Hash mismatch (URL hash != body SHA-256) -> 400
    const wrongHash = "f".repeat(64);
    const mismatchHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      wrongHash,
    );
    const mismatchRes = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${wrongHash}`, {
        method: "PUT",
        headers: mismatchHeaders,
        body: vpkBytes,
      }),
      env,
      ctx,
    );
    expect(mismatchRes.status).toBe(400);

    // 3. Invalid magic bytes (not VPK 0x55AA1234 and not "SYNC") -> 400
    const badMagic = new TextEncoder().encode("NOT_A_VPK_OR_SYNC_FILE");
    const badMagicHash = await sha256Hex(badMagic);
    const badMagicHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      badMagicHash,
    );
    const badMagicRes = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${badMagicHash}`, {
        method: "PUT",
        headers: badMagicHeaders,
        body: badMagic,
      }),
      env,
      ctx,
    );
    expect(badMagicRes.status).toBe(400);

    // 4. >40 MiB declared Content-Length -> 413
    const hugeHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      vpkHash,
    );
    const declaredHugeRes = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${vpkHash}`, {
        method: "PUT",
        headers: {
          ...hugeHeaders,
          "Content-Length": String(MAX_SLICE_BYTES + 1),
        },
        body: vpkBytes,
      }),
      env,
      ctx,
    );
    expect(declaredHugeRes.status).toBe(413);

    // 5. >40 MiB streamed body without Content-Length -> 413
    const streamedHuge = new ReadableStream<Uint8Array>({
      start(controller) {
        const chunk = new Uint8Array(1024 * 1024); // 1 MiB
        for (let i = 0; i < 41; i++) {
          controller.enqueue(chunk);
        }
        controller.close();
      },
    });
    const streamedHugeRes = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${vpkHash}`, {
        method: "PUT",
        headers: hugeHeaders,
        body: streamedHuge,
        // @ts-expect-error Node undici requires duplex for ReadableStream request bodies.
        duplex: "half",
      }),
      env,
      ctx,
    );
    expect(streamedHugeRes.status).toBe(413);
  });
});

// ---------------------------------------------------------------------------
// 4. Community Flagging & Deduplication Tests (POST /v1/flag)
// ---------------------------------------------------------------------------

describe("Community Flagging (POST /v1/flag)", () => {
  async function sendFlag(
    env: Env,
    ctx: ExecutionContext,
    kp: Awaited<ReturnType<typeof generateDeviceKeypair>>,
    sha256: string,
    reason: "nsfw" | "broken" | "cheat",
  ): Promise<Response> {
    const rawBody = JSON.stringify({ sha256, reason });
    const bodyHash = await sha256Hex(rawBody);
    const now = Math.floor(Date.now() / 1000);
    const authHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.FLAG,
      bodyHash,
    );
    return worker.fetch!(
      new Request("https://synclock.test/v1/flag", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...authHeaders,
        },
        body: rawBody,
      }),
      env,
      ctx,
    );
  }

  it("deduplicates per deviceId and flips nsfw = true at NSFW_FLAG_THRESHOLD (3)", async () => {
    const { env, ctx } = createTestEnv({ NSFW_FLAG_THRESHOLD: "3" });
    const targetHash = await sha256Hex("gb-mod-initially-sfw");

    // Seed an initially verified SFW GameBanana mod
    await putModIndexRecord(env.MOD_INDEX, {
      sha256: targetHash,
      source: "gamebanana",
      gbModId: 7777,
      gbFileId: 8888,
      downloadUrl: "https://files.gamebanana.com/mods/mod7777.zip",
      displayName: "Borderline Skin",
      sourceNsfw: false,
      nsfw: false,
      verifiedSfw: true,
      blocked: false,
      flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
      flagReporters: emptyFlagReporters(),
      updatedAt: "2026-12-08T00:00:00.000Z",
    });

    const d1 = await generateDeviceKeypair();
    const d2 = await generateDeviceKeypair();
    const d3 = await generateDeviceKeypair();

    // Device 1 flags NSFW -> count = 1, still nsfw: false
    const r1 = (await (await sendFlag(env, ctx, d1, targetHash, "nsfw")).json()) as FlagResponse;
    expect(r1.accepted).toBe(true);
    expect(r1.flagCounts.nsfw).toBe(1);
    expect(r1.nsfw).toBe(false);
    expect(r1.verifiedSfw).toBe(true);

    // Device 1 repeats flag -> deduplicated (accepted: false, count stays 1)
    const r1Dup = (await (await sendFlag(env, ctx, d1, targetHash, "nsfw")).json()) as FlagResponse;
    expect(r1Dup.accepted).toBe(false);
    expect(r1Dup.flagCounts.nsfw).toBe(1);
    expect(r1Dup.nsfw).toBe(false);

    // Device 2 flags NSFW -> count = 2, still nsfw: false
    const r2 = (await (await sendFlag(env, ctx, d2, targetHash, "nsfw")).json()) as FlagResponse;
    expect(r2.accepted).toBe(true);
    expect(r2.flagCounts.nsfw).toBe(2);
    expect(r2.nsfw).toBe(false);

    // Device 3 flags NSFW -> crosses threshold 3 -> nsfw: true, verifiedSfw: false
    const r3 = (await (await sendFlag(env, ctx, d3, targetHash, "nsfw")).json()) as FlagResponse;
    expect(r3.accepted).toBe(true);
    expect(r3.flagCounts.nsfw).toBe(3);
    expect(r3.nsfw).toBe(true);
    expect(r3.verifiedSfw).toBe(false);

    // Verify resolve-hash reflects live nsfw = true
    const resolved = (await (
      await worker.fetch!(
        new Request("https://synclock.test/v1/resolve-hash", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sha256: targetHash }),
        }),
        env,
        ctx,
      )
    ).json()) as ResolveHashResponse;
    expect(resolved.found).toBe(true);
    expect(resolved.entry?.nsfw).toBe(true);
    expect(resolved.entry?.verifiedSfw).toBe(false);
    expect(resolved.entry?.flagCounts.nsfw).toBe(3);
  });

  it("blocks slice on cheat threshold (5) and prevents subsequent R2 downloads", async () => {
    const { env, ctx } = createTestEnv({ CHEAT_FLAG_THRESHOLD: "5" });
    const uploader = await generateDeviceKeypair();
    const sliceBytes = makeVpkBytes("bright-neon-cheat-material");
    const sliceHash = await sha256Hex(sliceBytes);
    const now = Math.floor(Date.now() / 1000);
    const putHeaders = await buildSignedAuthHeaders(
      uploader.privateKey,
      uploader.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      sliceHash,
    );

    const uploadRes = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${sliceHash}`, {
        method: "PUT",
        headers: putHeaders,
        body: sliceBytes,
      }),
      env,
      ctx,
    );
    expect(uploadRes.status).toBe(201);

    for (let i = 0; i < 5; i++) {
      const reporter = await generateDeviceKeypair();
      const res = (await (
        await sendFlag(env, ctx, reporter, sliceHash, "cheat")
      ).json()) as FlagResponse;
      expect(res.accepted).toBe(true);
      expect(res.blocked).toBe(i === 4);
    }

    // Download is now blocked (403)
    const getBlocked = await worker.fetch!(
      new Request(`https://synclock.test/v1/slices/${sliceHash}`),
      env,
      ctx,
    );
    expect(getBlocked.status).toBe(403);
  });

  it("rejects flag requests with tampered body or missing auth headers", async () => {
    const { env, ctx } = createTestEnv();
    const kp = await generateDeviceKeypair();
    const hash = await sha256Hex("any-mod");
    const signedBody = JSON.stringify({ sha256: hash, reason: "broken" });
    const tamperedBody = JSON.stringify({ sha256: hash, reason: "cheat" });
    const headers = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      Math.floor(Date.now() / 1000),
      AUTH_ACTIONS.FLAG,
      await sha256Hex(signedBody),
    );

    const res = await worker.fetch!(
      new Request("https://synclock.test/v1/flag", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          [AUTH_HEADER_PUBKEY]: headers[AUTH_HEADER_PUBKEY]!,
          [AUTH_HEADER_TS]: headers[AUTH_HEADER_TS]!,
          [AUTH_HEADER_SIG]: headers[AUTH_HEADER_SIG]!,
        },
        body: tamperedBody,
      }),
      env,
      ctx,
    );
    expect(res.status).toBe(401);
  });
});

// ---------------------------------------------------------------------------
// 5. GameBanana API v11 Deadlock (20948) Indexer Tests
// ---------------------------------------------------------------------------

describe("GameBanana API v11 Deadlock Indexer", () => {
  it("parses _bHasContentRatings / NSFW signals and indexes mods + files into MOD_INDEX", async () => {
    const { env, kv, ctx } = createTestEnv();
    const sfwFileHash = await sha256Hex("gb-clean-file");
    const nsfwFileHash = await sha256Hex("gb-nsfw-file");

    const mockFetch: typeof fetch = async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/Mod/Index") && url.includes("Generic_Game%5D=20948")) {
        return new Response(
          JSON.stringify({
            _aMetadata: { _bIsComplete: true },
            _aRecords: [
              {
                _idRow: 601001,
                _sName: "Abrams Retro Jacket",
                _bHasContentRatings: false,
                _bIsNsfw: false,
                _bHasFiles: true,
                _aRootCategory: { _sName: "Skins" },
                _tsDateModified: 1_750_000_001,
              },
              {
                _idRow: 601002,
                _sName: "Spicy Outfit Pack",
                _bHasContentRatings: true,
                _bIsNsfw: false,
                _bHasFiles: true,
                _aRootCategory: { _sName: "Skins" },
                _tsDateModified: 1_750_000_002,
              },
            ],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }

      if (url.includes("/Mod/601001/ProfilePage")) {
        return new Response(
          JSON.stringify({
            _idRow: 601001,
            _bHasContentRatings: false,
            _aFiles: [
              {
                _idRow: 901001,
                _sFile: "abrams_retro.zip",
                _sDownloadUrl: "https://files.gamebanana.com/mods/abrams_retro.zip",
                _nFilesize: 524288,
                _sSha256Checksum: sfwFileHash,
              },
              {
                // Untrusted external domain should be ignored
                _idRow: 901999,
                _sFile: "bad_mirror.zip",
                _sDownloadUrl: "https://malicious.example/payload.zip",
                _nFilesize: 1024,
              },
            ],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }

      if (url.includes("/Mod/601002/ProfilePage")) {
        return new Response(
          JSON.stringify({
            _idRow: 601002,
            _bHasContentRatings: true,
            _aContentRatings: { st: "Sexual Themes" },
            _aFiles: [
              {
                _idRow: 901002,
                _sFile: "spicy_pack.zip",
                _sDownloadUrl: "https://gamebanana.com/dl/901002",
                _nFilesize: 1048576,
                _sSha256Checksum: nsfwFileHash,
              },
            ],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }

      return new Response("Not Found", { status: 404 });
    };

    const result = await syncGameBananaDeadlockMods(env, {
      fetchFn: mockFetch,
      maxPages: 2,
      nowIso: "2026-12-08T12:00:00.000Z",
    });

    expect(result.gameId).toBe(20948);
    expect(result.pagesFetched).toBe(1);
    expect(result.modsIndexed).toBe(2);
    expect(result.profilesFetched).toBe(2);
    expect(result.nsfwCount).toBe(1);
    expect(result.errors).toEqual([]);

    const sfwMod = await getGbModRecord(env.MOD_INDEX, 601001);
    expect(sfwMod?.nsfw).toBe(false);
    expect(sfwMod?.files).toHaveLength(1);
    expect(sfwMod?.files[0]?.downloadUrl).toBe("https://files.gamebanana.com/mods/abrams_retro.zip");

    const nsfwMod = await getGbModRecord(env.MOD_INDEX, 601002);
    expect(nsfwMod?.nsfw).toBe(true);
    expect(nsfwMod?.hasContentRatings).toBe(true);

    // Sync state persisted
    expect(kv.store.has(GB_SYNC_STATE_KEY)).toBe(true);

    // Verify MatchRoom automatically overrides nsfw: false via indexed gbModId!
    const ws = await connectToMatchRoom(env, ctx, "match-gb-enrichment");
    const unindexedSliceHash = await sha256Hex("extracted-hero-slice-from-601002");
    await joinPeer(ws, "match-gb-enrichment", ["nano"], {
      nano: {
        heroSlug: "nano",
        sliceSha256: unindexedSliceHash,
        source: "gamebanana",
        gbModId: 601002,
        gbFileId: 901002,
        displayName: "Spicy Outfit Slice",
        byteSize: 2048,
        hasVisuals: true,
        hasAudio: false,
        nsfw: false, // Must be flipped true from gb:mod:601002!
        verifiedSfw: true, // Must be flipped false!
      },
    });
    const roomState = ws.lastMessage() as RoomStateMessage;
    expect(roomState.peers[0]?.mods.nano?.nsfw).toBe(true);
    expect(roomState.peers[0]?.mods.nano?.verifiedSfw).toBe(false);

    // Verify resolve-hash returns verifiedSfw: true for the clean indexed GB file hash
    const resolveClean = (await (
      await worker.fetch!(
        new Request("https://synclock.test/v1/resolve-hash", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sha256: sfwFileHash }),
        }),
        env,
        ctx,
      )
    ).json()) as ResolveHashResponse;
    expect(resolveClean.found).toBe(true);
    expect(resolveClean.entry?.nsfw).toBe(false);
    expect(resolveClean.entry?.verifiedSfw).toBe(true);
  });

  it("handles GameBanana HTTP errors and parser edge cases safely", async () => {
    expect(isGbRecordNsfw({ _bHasContentRatings: true })).toBe(true);
    expect(isGbRecordNsfw({ _bIsNsfw: true })).toBe(true);
    expect(isGbRecordNsfw({ _aContentRatings: { gore: "Gore" } })).toBe(true);
    expect(isGbRecordNsfw({ _bHasContentRatings: false, _aContentRatings: {} })).toBe(false);

    expect(() => parseGbIndexResponse({ invalid: true })).toThrow();
    expect(() => parseGbProfileFiles(null)).toThrow();

    const { env } = createTestEnv();
    const failingFetch: typeof fetch = async () => new Response("Service Unavailable", { status: 503 });
    const result = await syncGameBananaDeadlockMods(env, {
      fetchFn: failingFetch,
      maxPages: 1,
    });
    expect(result.pagesFetched).toBe(0);
    expect(result.modsIndexed).toBe(0);
    expect(result.errors).toHaveLength(1);
    expect(result.errors[0]).toContain("HTTP 503");

    // Verify timeout abort path handles hanging upstream cleanly
    const hangingFetch: typeof fetch = (_input, init) =>
      new Promise((_resolve, reject) => {
        init?.signal?.addEventListener("abort", () => {
          reject(new Error("Request aborted due to timeout"));
        });
      });
    const timedOut = await syncGameBananaDeadlockMods(env, {
      fetchFn: hangingFetch,
      timeoutMs: 15,
      maxPages: 1,
    });
    expect(timedOut.pagesFetched).toBe(0);
    expect(timedOut.errors).toHaveLength(1);
    expect(timedOut.errors[0]).toContain("aborted");
  });

  it("accepts a full 46-hero roster and mod map in MatchRoom join", async () => {
    const { env, ctx } = createTestEnv();
    const matchId = "match-full-46-heroes";
    const ws = await connectToMatchRoom(env, ctx, matchId);
    const heroes = Array.from({ length: 46 }, (_, i) => `hero_${i}`);
    const mods: Record<string, HeroModDescriptor> = {};
    for (const hero of heroes) {
      mods[hero] = {
        heroSlug: hero,
        sliceSha256: await sha256Hex(`slice-${hero}`),
        source: "r2",
        displayName: `Pack (${hero})`,
        byteSize: 4096,
        hasVisuals: false,
        hasAudio: true,
        nsfw: false,
        verifiedSfw: false,
      };
    }
    await joinPeer(ws, matchId, heroes, mods);
    const msg = ws.lastMessage() as RoomStateMessage;
    expect(msg.type).toBe("room_state");
    expect(msg.peers).toHaveLength(1);
    expect(msg.peers[0]?.rosterHeroes).toHaveLength(46);
    expect(Object.keys(msg.peers[0]?.mods ?? {})).toHaveLength(46);
  });
});
