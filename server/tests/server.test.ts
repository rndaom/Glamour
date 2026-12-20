/// <reference types="node" />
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
import worker, { type Env, MatchRoom, resetRateLimiter } from "../src/index";
import {
  GB_SYNC_STATE_KEY,
  type StoredModIndexRecord,
  emptyFlagReporters,
  enrichAudioLayerDescriptor,
  enrichHeroModDescriptor,
  getGbModRecord,
  getModIndexRecord,
  putGbModRecord,
  putModIndexRecord,
} from "../src/index_store";
import { UNAUTH_SOCKET_TIMEOUT_MS } from "../src/match_room";
import {
  AUTH_ACTIONS,
  AUTH_HEADER_PUBKEY,
  AUTH_HEADER_SERVER_TIME,
  AUTH_HEADER_SIG,
  AUTH_HEADER_TS,
  type AudioLayerDescriptor,
  type FlagResponse,
  type HeroModDescriptor,
  MAX_MODS_PER_PEER,
  MAX_MULTIPART_PART_BYTES,
  MAX_SINGLE_PUT_BYTES,
  MAX_SLICE_BYTES,
  type MultipartAbortResponse,
  type MultipartInitResponse,
  type MultipartPartResponse,
  type ResolveHashResponse,
  type RoomStateMessage,
  SLICE_HEADER_HAS_AUDIO,
  SLICE_HEADER_HAS_VISUALS,
  SLICE_HEADER_HERO,
  SLICE_HEADER_NAME,
  SLICE_HEADER_NSFW,
  type ServerRoomMessage,
  type UploadSliceResponse,
  isAllowedGameBananaUrl,
  isAllowedSliceDownloadUrl,
  parseAudioLayerDescriptor,
  parseHeroModDescriptor,
} from "../src/protocol";

// ---------------------------------------------------------------------------
// In-memory Cloudflare runtime mocks (KV, R2, Durable Objects, WebSocketPair)
// ---------------------------------------------------------------------------

class MemoryKVNamespace {
  readonly store = new Map<string, string>();
  putCount = 0;
  delayOnGetMs = 0;
  throwOnNextGet = false;

  async get(key: string, type?: "text" | "json" | "arrayBuffer" | "stream"): Promise<unknown> {
    if (this.throwOnNextGet) {
      this.throwOnNextGet = false;
      throw new Error("Simulated KV internal error");
    }
    if (this.delayOnGetMs > 0) {
      await new Promise((resolve) => setTimeout(resolve, this.delayOnGetMs));
    }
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
    this.putCount++;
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

interface StoredMultipartUpload {
  key: string;
  uploadId: string;
  httpMetadata?: R2HTTPMetadata;
  customMetadata?: Record<string, string>;
  parts: Map<number, { etag: string; bytes: Uint8Array }>;
  aborted: boolean;
  completed: boolean;
}

class MemoryR2Bucket {
  readonly objects = new Map<string, StoredR2Entry>();
  readonly multiparts = new Map<string, StoredMultipartUpload>();
  readonly multipartKeysCreated: string[] = [];
  putCount = 0;
  multipartCreateCount = 0;
  failNextUploadPartError: Error | null = null;
  private nextUploadSeq = 1;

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
    value: Uint8Array | ArrayBuffer | string | ReadableStream<Uint8Array>,
    options?: R2PutOptions,
  ): Promise<R2Object | null> {
    // Support R2 conditional put (`onlyIf: { etagDoesNotMatch: "*" }`) returning null when key exists.
    const onlyIf = options?.onlyIf as { etagDoesNotMatch?: string } | undefined;
    if (onlyIf?.etagDoesNotMatch === "*" && this.objects.has(key)) {
      return null;
    }

    this.putCount++;
    let bytes: Uint8Array;
    if (typeof value === "string") {
      bytes = new TextEncoder().encode(value);
    } else if (value instanceof ArrayBuffer) {
      bytes = new Uint8Array(value.slice(0));
    } else if (value instanceof ReadableStream) {
      const reader = value.getReader();
      const chunks: Uint8Array[] = [];
      let total = 0;
      try {
        while (true) {
          const { done, value: chunk } = await reader.read();
          if (done) break;
          if (!chunk || chunk.byteLength === 0) continue;
          chunks.push(chunk);
          total += chunk.byteLength;
        }
      } finally {
        reader.releaseLock();
      }
      bytes = new Uint8Array(total);
      let offset = 0;
      for (const c of chunks) {
        bytes.set(c, offset);
        offset += c.byteLength;
      }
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

  async delete(keys: string | string[]): Promise<void> {
    const list = Array.isArray(keys) ? keys : [keys];
    for (const k of list) {
      this.objects.delete(k);
    }
  }

  async createMultipartUpload(
    key: string,
    options?: R2MultipartOptions,
  ): Promise<R2MultipartUpload> {
    this.multipartCreateCount++;
    this.multipartKeysCreated.push(key);
    // Include slashes/special chars just like real Cloudflare R2 uploadIds to verify external sessionId hides them (SRV-M6).
    const uploadId = `r2/raw/mpu+${this.nextUploadSeq++}/${key.replace(/[^a-z0-9]/gi, "").slice(0, 12)}`;
    this.multiparts.set(uploadId, {
      key,
      uploadId,
      httpMetadata: options?.httpMetadata as R2HTTPMetadata | undefined,
      customMetadata: options?.customMetadata,
      parts: new Map(),
      aborted: false,
      completed: false,
    });
    return this.resumeMultipartUpload(key, uploadId);
  }

  resumeMultipartUpload(key: string, uploadId: string): R2MultipartUpload {
    const bucket = this;
    return {
      key,
      uploadId,
      async uploadPart(
        partNumber: number,
        value: ReadableStream | ArrayBuffer | ArrayBufferView | string | Blob,
      ): Promise<R2UploadedPart> {
        if (bucket.failNextUploadPartError) {
          const err = bucket.failNextUploadPartError;
          bucket.failNextUploadPartError = null;
          throw err;
        }
        const state = bucket.multiparts.get(uploadId);
        if (!state || state.key !== key || state.aborted || state.completed) {
          throw new Error("NoSuchUpload");
        }
        let bytes: Uint8Array;
        if (typeof value === "string") {
          bytes = new TextEncoder().encode(value);
        } else if (value instanceof ArrayBuffer) {
          bytes = new Uint8Array(value.slice(0));
        } else if (ArrayBuffer.isView(value)) {
          bytes = new Uint8Array(value.buffer, value.byteOffset, value.byteLength).slice();
        } else {
          throw new Error("Unsupported mock uploadPart value type");
        }
        const etag = `etag-p${partNumber}-${bytes.byteLength}`;
        state.parts.set(partNumber, { etag, bytes });
        return { partNumber, etag };
      },
      async abort(): Promise<void> {
        const state = bucket.multiparts.get(uploadId);
        if (state && state.key === key) {
          state.aborted = true;
          bucket.multiparts.delete(uploadId);
        }
      },
      async complete(uploadedParts: R2UploadedPart[]): Promise<R2Object> {
        const state = bucket.multiparts.get(uploadId);
        if (!state || state.key !== key || state.aborted || state.completed) {
          throw new Error("NoSuchUpload");
        }
        const ordered: Uint8Array[] = [];
        let total = 0;
        for (const p of uploadedParts) {
          const stored = state.parts.get(p.partNumber);
          if (!stored || stored.etag !== p.etag) {
            throw new Error(`InvalidPart ${p.partNumber}`);
          }
          ordered.push(stored.bytes);
          total += stored.bytes.byteLength;
        }
        const combined = new Uint8Array(total);
        let offset = 0;
        for (const chunk of ordered) {
          combined.set(chunk, offset);
          offset += chunk.byteLength;
        }
        state.completed = true;
        bucket.multiparts.delete(uploadId);
        bucket.putCount++;
        bucket.objects.set(key, {
          bytes: combined,
          httpMetadata: state.httpMetadata,
          customMetadata: state.customMetadata,
        });
        return {
          key,
          size: combined.byteLength,
          httpMetadata: state.httpMetadata,
          customMetadata: state.customMetadata,
        } as unknown as R2Object;
      },
    } as unknown as R2MultipartUpload;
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
  maxAttachmentBytes = 0;
  throwOnNextSerializeAttachment = false;
  private attachment: unknown = null;
  private onPeerMessage?: (data: string | ArrayBuffer) => void | Promise<void>;
  private onPeerClose?: (code: number, reason: string, wasClean: boolean) => void | Promise<void>;
  private onPeerError?: (error: unknown) => void | Promise<void>;

  serializeAttachment(value: unknown): void {
    if (this.throwOnNextSerializeAttachment) {
      this.throwOnNextSerializeAttachment = false;
      throw new Error("Simulated serializeAttachment failure on closing socket");
    }
    if (value === undefined || value === null) {
      this.attachment = null;
      return;
    }
    const encoded = JSON.stringify(value);
    const byteLength = new TextEncoder().encode(encoded).byteLength;
    if (byteLength > 2048) {
      throw new Error(
        `WebSocket attachment (${byteLength} bytes) exceeds 2048 byte Cloudflare DO limit`,
      );
    }
    if (byteLength > this.maxAttachmentBytes) {
      this.maxAttachmentBytes = byteLength;
    }
    this.attachment = JSON.parse(encoded);
  }

  deserializeAttachment(): unknown {
    return this.attachment === null ? null : JSON.parse(JSON.stringify(this.attachment));
  }

  _bindServerHandlers(
    onMessage: (data: string | ArrayBuffer) => void | Promise<void>,
    onClose: (code: number, reason: string, wasClean: boolean) => void | Promise<void>,
    onError: (error: unknown) => void | Promise<void>,
  ): void {
    this.onPeerMessage = onMessage;
    this.onPeerClose = onClose;
    this.onPeerError = onError;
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

  async triggerServerError(err: unknown = new Error("Simulated socket error")): Promise<void> {
    if (this.peer.onPeerError) {
      await this.peer.onPeerError(err);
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
  readonly data = new Map<string, unknown>();
  putCount = 0;
  deleteAllCount = 0;
  alarmTimeMs: number | null = null;

  async get<T>(key: string): Promise<T | undefined> {
    const val = this.data.get(key);
    return val === undefined ? undefined : (JSON.parse(JSON.stringify(val)) as T);
  }

  async put<T>(key: string, value: T): Promise<void> {
    this.putCount++;
    this.data.set(key, JSON.parse(JSON.stringify(value)));
  }

  async delete(key: string): Promise<boolean> {
    return this.data.delete(key);
  }

  async deleteAll(): Promise<void> {
    this.deleteAllCount++;
    this.data.clear();
  }

  async setAlarm(scheduledTime: number | Date): Promise<void> {
    this.alarmTimeMs = scheduledTime instanceof Date ? scheduledTime.getTime() : scheduledTime;
  }

  async getAlarm(): Promise<number | null> {
    return this.alarmTimeMs;
  }

  async deleteAlarm(): Promise<void> {
    this.alarmTimeMs = null;
  }
}

class MockDurableObjectState {
  readonly storage = new MockDurableObjectStorage();
  readonly sockets = new Set<MockWebSocket>();
  autoResponsePair: unknown = null;
  private instance!: MatchRoom;

  attachRoom(room: MatchRoom): void {
    this.instance = room;
  }

  setWebSocketAutoResponse(pair: unknown): void {
    this.autoResponsePair = pair;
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
      async (err) => {
        await this.instance.webSocketError(ws, err);
        this.sockets.delete(mockWs);
      },
    );
  }

  getWebSockets(): WebSocket[] {
    return Array.from(this.sockets).filter((s) => !s.closed) as unknown as WebSocket[];
  }

  async triggerAlarm(): Promise<void> {
    this.storage.alarmTimeMs = null;
    await this.instance.alarm();
  }

  /** Simulates Cloudflare DO hibernation wakeup: constructs a brand-new MatchRoom over the same storage & sockets. */
  simulateHibernationWakeup(env: Env): MatchRoom {
    const revived = new MatchRoom(this as unknown as DurableObjectState, env);
    this.attachRoom(revived);
    return revived;
  }
}

class MockDurableObjectNamespace {
  readonly rooms = new Map<string, MatchRoom>();
  readonly states = new Map<string, MockDurableObjectState>();
  private readonly envFactory: () => Env;

  constructor(envFactory: () => Env) {
    this.envFactory = envFactory;
  }

  idFromName(name: string): DurableObjectId {
    return { name, toString: () => name } as unknown as DurableObjectId;
  }

  getState(name: string): MockDurableObjectState | undefined {
    return this.states.get(name);
  }

  get(id: DurableObjectId): DurableObjectStub {
    const key = id.toString();
    let room = this.rooms.get(key);
    if (!room) {
      const state = new MockDurableObjectState();
      room = new MatchRoom(state as unknown as DurableObjectState, this.envFactory());
      state.attachRoom(room);
      this.rooms.set(key, room);
      this.states.set(key, state);
    }
    return {
      fetch: (input: RequestInfo | URL, init?: RequestInit) => {
        const req = input instanceof Request ? input : new Request(input, init);
        return this.rooms.get(key)!.fetch(req);
      },
    } as unknown as DurableObjectStub;
  }

  simulateHibernationWakeup(name: string): void {
    const state = this.states.get(name);
    if (!state) {
      throw new Error(`No room state for ${name}`);
    }
    const revived = state.simulateHibernationWakeup(this.envFactory());
    this.rooms.set(name, revived);
  }
}

function createTestEnv(overrides?: Partial<Pick<Env, "NSFW_FLAG_THRESHOLD" | "CHEAT_FLAG_THRESHOLD">>): {
  env: Env;
  kv: MemoryKVNamespace;
  r2: MemoryR2Bucket;
  rooms: MockDurableObjectNamespace;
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

  return { env, kv, r2, rooms, ctx };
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

function makeSyncBundleBytes(payloadText = "glamour-bundle-slice"): Uint8Array {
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
  const req = new Request(`https://glamour.test/v1/match/${matchId}/ws`, {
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
  resetRateLimiter();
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
    const res = await worker.fetch!(new Request("https://glamour.test/health"), env, ctx);
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ ok: true, service: "glamour-server" });
  });

  it("GET /bridge.html serves canonical Panorama bridge HTML matching panorama/bridge-page and docs/", async () => {
    const { env, ctx } = createTestEnv();
    const res = await callWorker(new Request("https://glamour.test/bridge.html"), env, ctx);
    expect(res.status).toBe(200);
    expect(res.headers.get("Content-Type")).toContain("text/html");
    const html = await res.text();
    expect(html).toContain("GLAMOUR_READY");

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
    const { env, ctx, r2 } = createTestEnv();
    const matchId = "deadlock-match-42";
    const sockets: MockWebSocket[] = [];
    const keypairs: Awaited<ReturnType<typeof generateDeviceKeypair>>[] = [];

    // Join 12 peers (full 6v6 match)
    for (let i = 0; i < 12; i++) {
      const ws = await connectToMatchRoom(env, ctx, matchId);
      const visual = makeVpkBytes(`peer-${i}-slice`);
      const audio = makeVpkBytes(`peer-${i}-audio`);
      const sliceHash = await sha256Hex(visual);
      const audioHash = await sha256Hex(audio);
      await r2.put(`slices/${sliceHash}`, visual);
      await r2.put(`slices/${audioHash}`, audio);
      const mod: HeroModDescriptor = {
        heroSlug: "atlas",
        sliceSha256: sliceHash,
        source: "r2",
        displayName: `Peer ${i} Atlas`,
        byteSize: visual.byteLength,
        audioLayer: {
          sliceSha256: audioHash,
          source: "r2",
          displayName: `Peer ${i} Audio`,
          byteSize: audio.byteLength,
          nsfw: false,
          verifiedSfw: false,
        },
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
      for (const peer of last.peers) {
        const i = keypairs.findIndex((kp) => kp.deviceId === peer.deviceId);
        expect(peer.mods.atlas?.sliceSha256).toBe(await sha256Hex(makeVpkBytes(`peer-${i}-slice`)));
        expect(peer.mods.atlas?.audioLayer?.sliceSha256).toBe(await sha256Hex(makeVpkBytes(`peer-${i}-audio`)));
      }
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
    expect(afterReconnect.peers.find((p) => p.deviceId === keypairs[0]!.deviceId)?.mods).toEqual({});
    expect(
      afterReconnect.peers.filter((p) => p.deviceId === keypairs[0]!.deviceId),
    ).toHaveLength(1);
  });

  it("keeps other heroes and the visual primary when storage lookups fail during a mod change", async () => {
    const { env, ctx, r2 } = createTestEnv();
    const matchId = "match-storage-error";
    const observer = await connectToMatchRoom(env, ctx, matchId);
    await joinPeer(observer, matchId, [], {});
    const ws = await connectToMatchRoom(env, ctx, matchId);
    const atlas: HeroModDescriptor = {
      heroSlug: "atlas", sliceSha256: await sha256Hex("visual"), source: "r2",
      displayName: "Visual", byteSize: 4096, hasVisuals: true, hasAudio: true,
      nsfw: false, verifiedSfw: false,
      audioLayer: {
        sliceSha256: await sha256Hex("audio"), source: "r2", displayName: "Audio",
        byteSize: 2048, nsfw: false, verifiedSfw: false,
      },
    };
    const nano = { ...atlas, heroSlug: "nano", sliceSha256: await sha256Hex("nano") };
    const kp = await joinPeer(ws, matchId, ["atlas", "nano"], { nano });
    await env.MOD_INDEX.put(`sha256:${nano.sliceSha256}`, JSON.stringify({
      sha256: nano.sliceSha256, source: "r2", r2Stored: true,
    }));
    await env.MOD_INDEX.put(`sha256:${atlas.sliceSha256}`, JSON.stringify({
      sha256: atlas.sliceSha256, source: "r2", r2Stored: true, hasAudio: false,
    }));
    const visualKey = `slices/${atlas.sliceSha256}`;
    await r2.put(visualKey, "visual");
    const head = r2.head.bind(r2);
    r2.head = async (key) => {
      if (key === visualKey) return head(key);
      throw new Error("R2 unavailable");
    };
    await joinPeer(ws, matchId, ["atlas", "nano"], { atlas, nano }, kp);
    const state = observer.lastMessage() as RoomStateMessage;
    const peer = state.peers.find((p) => p.deviceId === kp.deviceId);
    expect(Object.keys(peer!.mods)).toEqual(["atlas"]);
    expect(peer?.mods.atlas?.sliceSha256).toBe(atlas.sliceSha256);
    expect(peer?.mods.atlas?.audioLayer).toBeUndefined();
    expect(peer?.mods.atlas?.hasAudio).toBe(false);
  });

  it("rejects hero_confirmed before join and non-upgrade HTTP requests to match WS route", async () => {
    const { env, ctx } = createTestEnv();

    const noUpgradeRes = await callWorker(
      new Request("https://glamour.test/v1/match/room-no-ws/ws"),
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
      new Request(`https://glamour.test/v1/slices/${vpkHash}`, {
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
      new Request(`https://glamour.test/v1/slices/${vpkHash}`, {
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
      new Request("https://glamour.test/v1/resolve-hash", {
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
      new Request(`https://glamour.test/v1/slices/${vpkHash}`),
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
      new Request(`https://glamour.test/v1/slices/${vpkHash}`, {
        headers: { "If-None-Match": `"${vpkHash}"` },
      }),
      env,
      ctx,
    );
    expect(get304.status).toBe(304);

    // 5. Valid Glamour SYNC bundle header also accepted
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
      new Request(`https://glamour.test/v1/slices/${syncHash}`, {
        method: "PUT",
        headers: syncHeaders,
        body: syncBytes,
      }),
      env,
      ctx,
    );
    expect(syncPut.status).toBe(201);

    // A second device can restore a lost index entry without replacing the object.
    await env.MOD_INDEX.delete(`sha256:${vpkHash}`);
    const second = await generateDeviceKeypair();
    const secondHeaders = await buildSignedAuthHeaders(
      second.privateKey, second.pubKeyHex, now, AUTH_ACTIONS.PUT_SLICE, vpkHash,
    );
    const repair = await callWorker(
      new Request(`https://glamour.test/v1/slices/${vpkHash}`, {
        method: "PUT", headers: secondHeaders, body: vpkBytes,
      }),
      env,
      ctx,
    );
    expect(repair.status).toBe(200);
    expect((await repair.json() as UploadSliceResponse).deduplicated).toBe(true);
    expect(r2.putCount).toBe(2);
    expect((await getModIndexRecord(env.MOD_INDEX, vpkHash))?.r2Stored).toBe(true);
  });

  it("rejects hash mismatch, invalid magic header, unauthenticated upload, and >32 MiB payloads", async () => {
    const { env, ctx } = createTestEnv();
    const kp = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);
    expect(MAX_SINGLE_PUT_BYTES).toBe(32 * 1024 * 1024);

    // 1. Unauthenticated upload -> 401 with X-Glamour-Server-Time
    const vpkBytes = makeVpkBytes("unauth-slice");
    const vpkHash = await sha256Hex(vpkBytes);
    const unauthRes = await worker.fetch!(
      new Request(`https://glamour.test/v1/slices/${vpkHash}`, {
        method: "PUT",
        body: vpkBytes,
      }),
      env,
      ctx,
    );
    expect(unauthRes.status).toBe(401);
    expect(unauthRes.headers.get(AUTH_HEADER_SERVER_TIME)).toMatch(/^\d+$/);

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
      new Request(`https://glamour.test/v1/slices/${wrongHash}`, {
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
      new Request(`https://glamour.test/v1/slices/${badMagicHash}`, {
        method: "PUT",
        headers: badMagicHeaders,
        body: badMagic,
      }),
      env,
      ctx,
    );
    expect(badMagicRes.status).toBe(400);

    // 4. >32 MiB declared Content-Length -> 413
    const hugeHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      vpkHash,
    );
    const declaredHugeRes = await worker.fetch!(
      new Request(`https://glamour.test/v1/slices/${vpkHash}`, {
        method: "PUT",
        headers: {
          ...hugeHeaders,
          "Content-Length": String(MAX_SINGLE_PUT_BYTES + 1),
        },
        body: vpkBytes,
      }),
      env,
      ctx,
    );
    expect(declaredHugeRes.status).toBe(413);

    // 5. >32 MiB streamed body without Content-Length -> 413
    const streamedHuge = new ReadableStream<Uint8Array>({
      start(controller) {
        const chunk = new Uint8Array(1024 * 1024); // 1 MiB
        for (let i = 0; i < 33; i++) {
          controller.enqueue(chunk);
        }
        controller.close();
      },
    });
    const streamedHugeRes = await worker.fetch!(
      new Request(`https://glamour.test/v1/slices/${vpkHash}`, {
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

  it("supports authenticated R2 multipart init -> part upload -> complete -> streaming GET and dedupe", async () => {
    const { env, kv, r2, ctx } = createTestEnv();
    const kp = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // Build a multi-part SYNC bundle split across 3 parts.
    const part1 = makeSyncBundleBytes("A".repeat(4096));
    const part2 = new Uint8Array(4096).fill(0x42);
    const part3 = new Uint8Array(1024).fill(0x43);
    const fullBytes = new Uint8Array(part1.byteLength + part2.byteLength + part3.byteLength);
    fullBytes.set(part1, 0);
    fullBytes.set(part2, part1.byteLength);
    fullBytes.set(part3, part1.byteLength + part2.byteLength);
    const fullHash = await sha256Hex(fullBytes);

    // 1. Init multipart upload -> 201 Created with opaque 32-hex sessionId staged under staging/
    const initBodyJson = JSON.stringify({ totalBytes: fullBytes.byteLength });
    const initPayload = await sha256Hex(`${fullHash}:${await sha256Hex(initBodyJson)}`);
    const initHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_INIT,
      initPayload,
    );
    const initRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${fullHash}/multipart/init`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...initHeaders,
          [SLICE_HEADER_HERO]: "warden",
          [SLICE_HEADER_NAME]: "Freddy Fazbear Warden",
          [SLICE_HEADER_HAS_VISUALS]: "true",
          [SLICE_HEADER_HAS_AUDIO]: "false",
        },
        body: initBodyJson,
      }),
      env,
      ctx,
    );
    expect(initRes.status).toBe(201);
    const initBody = (await initRes.json()) as MultipartInitResponse;
    expect(initBody.deduplicated).toBe(false);
    if (initBody.deduplicated) {
      throw new Error("expected new multipart upload");
    }
    const { uploadId } = initBody;
    expect(uploadId).toMatch(/^[0-9a-f]{32}$/);
    expect(r2.multipartKeysCreated[0]).toBe(`staging/${uploadId}`);

    // 2. Upload all 3 parts with per-part Ed25519 signatures (0 KV writes so fast uplinks never hit 1 write/sec/key!)
    const kvPutsAfterInit = kv.putCount;
    const uploadedParts: Array<{ partNumber: number; etag: string }> = [];
    for (const [idx, chunk] of [part1, part2, part3].entries()) {
      const partNumber = idx + 1;
      const partSha = await sha256Hex(chunk);
      const authPayload = await sha256Hex(`${fullHash}:${uploadId}:${partNumber}:${partSha}`);
      const partHeaders = await buildSignedAuthHeaders(
        kp.privateKey,
        kp.pubKeyHex,
        now,
        AUTH_ACTIONS.MULTIPART_PART,
        authPayload,
      );
      const partRes = await callWorker(
        new Request(
          `https://glamour.test/v1/slices/${fullHash}/multipart/${encodeURIComponent(uploadId)}/part/${partNumber}`,
          {
            method: "PUT",
            headers: partHeaders,
            body: chunk,
          },
        ),
        env,
        ctx,
      );
      expect(partRes.status).toBe(200);
      const partBody = (await partRes.json()) as MultipartPartResponse;
      expect(partBody.partNumber).toBe(partNumber);
      expect(partBody.byteSize).toBe(chunk.byteLength);
      uploadedParts.push({ partNumber: partBody.partNumber, etag: partBody.etag });
    }
    expect(kv.putCount).toBe(kvPutsAfterInit);

    // Before complete, live slices/<hash> MUST NOT exist yet!
    expect(r2.objects.has(`slices/${fullHash}`)).toBe(false);

    // 3. Complete multipart upload -> 201 Created, verified & moved to slices/<hash>, staging deleted
    const completeJson = JSON.stringify({ parts: uploadedParts });
    const completePayload = await sha256Hex(`${fullHash}:${uploadId}:${await sha256Hex(completeJson)}`);
    const completeHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_COMPLETE,
      completePayload,
    );
    const completeRes = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${fullHash}/multipart/${encodeURIComponent(uploadId)}/complete`,
        {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            ...completeHeaders,
          },
          body: completeJson,
        },
      ),
      env,
      ctx,
    );
    expect(completeRes.status).toBe(201);
    const completeBody = (await completeRes.json()) as UploadSliceResponse;
    expect(completeBody.deduplicated).toBe(false);
    expect(completeBody.descriptor.heroSlug).toBe("warden");
    expect(completeBody.descriptor.displayName).toBe("Freddy Fazbear Warden");
    expect(completeBody.descriptor.byteSize).toBe(fullBytes.byteLength);
    // Staging key MUST be cleaned up in finally
    expect(r2.objects.has(`staging/${uploadId}`)).toBe(false);
    expect(r2.objects.has(`slices/${fullHash}`)).toBe(true);

    // 4. GET /v1/slices/:sha256 streams back exact assembled bytes
    const getRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${fullHash}`),
      env,
      ctx,
    );
    expect(getRes.status).toBe(200);
    const downloaded = new Uint8Array(await getRes.arrayBuffer());
    expect(downloaded).toEqual(fullBytes);

    // 5. Re-initiating multipart for the same hash deduplicates immediately with 0 new R2 uploads AND 0 KV writes
    const prevCreates = r2.multipartCreateCount;
    const prevKvPuts = kv.putCount;
    const emptyInitPayload = await sha256Hex(`${fullHash}:${await sha256Hex("")}`);
    const emptyInitHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_INIT,
      emptyInitPayload,
    );
    const dedupeRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${fullHash}/multipart/init`, {
        method: "POST",
        headers: emptyInitHeaders,
      }),
      env,
      ctx,
    );
    expect(dedupeRes.status).toBe(200);
    const dedupeBody = (await dedupeRes.json()) as MultipartInitResponse;
    expect(dedupeBody.deduplicated).toBe(true);
    expect(r2.multipartCreateCount).toBe(prevCreates);
    expect(kv.putCount).toBe(prevKvPuts);
  });

  it("enforces multipart auth, 8 MiB part cap (413), magic validation, hash check, and abort cleanup", async () => {
    const { env, r2, ctx } = createTestEnv();
    const owner = await generateDeviceKeypair();
    const attacker = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    const validPart1 = makeVpkBytes("multipart-test-part-1");
    const validPart2 = new TextEncoder().encode("multipart-test-part-2");
    const combined = new Uint8Array(validPart1.byteLength + validPart2.byteLength);
    combined.set(validPart1, 0);
    combined.set(validPart2, validPart1.byteLength);
    const realHash = await sha256Hex(combined);

    // 1. Unauthenticated init -> 401
    const unauthInit = await callWorker(
      new Request(`https://glamour.test/v1/slices/${realHash}/multipart/init`, {
        method: "POST",
      }),
      env,
      ctx,
    );
    expect(unauthInit.status).toBe(401);

    // 2. Oversized totalBytes (> 160 MiB) on init -> 413
    const hugeBody = JSON.stringify({ totalBytes: MAX_SLICE_BYTES + 1 });
    const hugeInitHeaders = await buildSignedAuthHeaders(
      owner.privateKey,
      owner.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_INIT,
      await sha256Hex(`${realHash}:${await sha256Hex(hugeBody)}`),
    );
    const hugeTotalRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${realHash}/multipart/init`, {
        method: "POST",
        headers: { "Content-Type": "application/json", ...hugeInitHeaders },
        body: hugeBody,
      }),
      env,
      ctx,
    );
    expect(hugeTotalRes.status).toBe(413);

    // 3. Valid init (empty body)
    const emptyInitHeaders = await buildSignedAuthHeaders(
      owner.privateKey,
      owner.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_INIT,
      await sha256Hex(`${realHash}:${await sha256Hex("")}`),
    );
    const initRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${realHash}/multipart/init`, {
        method: "POST",
        headers: emptyInitHeaders,
      }),
      env,
      ctx,
    );
    expect(initRes.status).toBe(201);
    const initBody = (await initRes.json()) as MultipartInitResponse;
    if (initBody.deduplicated) throw new Error("unexpected dedupe");
    const { uploadId } = initBody;

    // 4. Oversized part (> 16 MiB) -> 413
    const partAuth = await buildSignedAuthHeaders(
      owner.privateKey,
      owner.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_PART,
      await sha256Hex(`${realHash}:${uploadId}:1:${await sha256Hex(validPart1)}`),
    );
    const bigPartRes = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${realHash}/multipart/${encodeURIComponent(uploadId)}/part/1`,
        {
          method: "PUT",
          headers: {
            ...partAuth,
            "Content-Length": String(MAX_MULTIPART_PART_BYTES + 1),
          },
          body: validPart1,
        },
      ),
      env,
      ctx,
    );
    expect(bigPartRes.status).toBe(413);

    // 5. Wrong device attempting to upload part 1 -> 403 BEFORE reading body!
    let attackerBodyConsumed = false;
    const attackerStream = new ReadableStream<Uint8Array>(
      {
        pull(controller) {
          attackerBodyConsumed = true;
          controller.enqueue(validPart1);
          controller.close();
        },
      },
      { highWaterMark: 0 },
    );
    const attackerPartHeaders = await buildSignedAuthHeaders(
      attacker.privateKey,
      attacker.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_PART,
      await sha256Hex(`${realHash}:${uploadId}:1:${await sha256Hex(validPart1)}`),
    );
    const wrongOwnerReq = new Request(
      `https://glamour.test/v1/slices/${realHash}/multipart/${encodeURIComponent(uploadId)}/part/1`,
      {
        method: "PUT",
        headers: attackerPartHeaders,
        body: attackerStream,
        // @ts-expect-error Node undici requires duplex for ReadableStream request bodies.
        duplex: "half",
      },
    );
    const wrongOwnerRes = await callWorker(wrongOwnerReq, env, ctx);
    expect(wrongOwnerRes.status).toBe(403);
    expect(attackerBodyConsumed).toBe(false);
    expect(wrongOwnerReq.bodyUsed).toBe(false);

    // 6. Invalid magic bytes on part 1 -> 400
    const badMagic = new TextEncoder().encode("GARBAGE_NOT_VPK_OR_SYNC");
    const badMagicHeaders = await buildSignedAuthHeaders(
      owner.privateKey,
      owner.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_PART,
      await sha256Hex(`${realHash}:${uploadId}:1:${await sha256Hex(badMagic)}`),
    );
    const badMagicRes = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${realHash}/multipart/${encodeURIComponent(uploadId)}/part/1`,
        {
          method: "PUT",
          headers: badMagicHeaders,
          body: badMagic,
        },
      ),
      env,
      ctx,
    );
    expect(badMagicRes.status).toBe(400);

    // 7. Complete with hash mismatch (only upload part 1, omit part 2) -> 400 and cleans up staging object!
    const okPart1Res = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${realHash}/multipart/${encodeURIComponent(uploadId)}/part/1`,
        {
          method: "PUT",
          headers: partAuth,
          body: validPart1,
        },
      ),
      env,
      ctx,
    );
    expect(okPart1Res.status).toBe(200);
    const p1Body = (await okPart1Res.json()) as MultipartPartResponse;

    const badCompleteJson = JSON.stringify({
      parts: [{ partNumber: 1, etag: p1Body.etag }],
    });
    const badCompleteHeaders = await buildSignedAuthHeaders(
      owner.privateKey,
      owner.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_COMPLETE,
      await sha256Hex(`${realHash}:${uploadId}:${await sha256Hex(badCompleteJson)}`),
    );
    const mismatchCompleteRes = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${realHash}/multipart/${encodeURIComponent(uploadId)}/complete`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json", ...badCompleteHeaders },
          body: badCompleteJson,
        },
      ),
      env,
      ctx,
    );
    expect(mismatchCompleteRes.status).toBe(400);
    expect(r2.objects.size).toBe(0);

    // 8. Abort flow cleans up active multipart session
    const initRes2 = await callWorker(
      new Request(`https://glamour.test/v1/slices/${realHash}/multipart/init`, {
        method: "POST",
        headers: emptyInitHeaders,
      }),
      env,
      ctx,
    );
    expect(initRes2.status).toBe(201);
    const initBody2 = (await initRes2.json()) as MultipartInitResponse;
    if (initBody2.deduplicated) throw new Error("unexpected dedupe");
    const abortHeaders = await buildSignedAuthHeaders(
      owner.privateKey,
      owner.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_ABORT,
      await sha256Hex(`${realHash}:${initBody2.uploadId}`),
    );
    const abortRes = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${realHash}/multipart/${encodeURIComponent(initBody2.uploadId)}`,
        {
          method: "DELETE",
          headers: abortHeaders,
        },
      ),
      env,
      ctx,
    );
    expect(abortRes.status).toBe(200);
    const abortBody = (await abortRes.json()) as MultipartAbortResponse;
    expect(abortBody.aborted).toBe(true);
    expect(r2.multiparts.size).toBe(0);
  });

  it("MatchRoom accepts >40 MiB 4K skin descriptors up to 160 MiB and rejects >160 MiB", async () => {
    const { env, ctx } = createTestEnv();
    const matchId = "match-4k-skin-sizes";
    const wsOk = await connectToMatchRoom(env, ctx, matchId);
    const skinHash = await sha256Hex("warden-4k-skin-90mb");
    await joinPeer(wsOk, matchId, ["warden"], {
      warden: {
        heroSlug: "warden",
        sliceSha256: skinHash,
        source: "r2",
        displayName: "Freddy Fazbear Warden",
        byteSize: 95 * 1024 * 1024,
        hasVisuals: true,
        hasAudio: false,
        nsfw: false,
        verifiedSfw: false,
      },
    });
    const state = wsOk.lastMessage() as RoomStateMessage;
    expect(state.type).toBe("room_state");
    expect(state.peers[0]?.mods.warden?.byteSize).toBe(95 * 1024 * 1024);

    const wsTooBig = await connectToMatchRoom(env, ctx, matchId);
    await joinPeer(wsTooBig, matchId, ["warden"], {
      warden: {
        heroSlug: "warden",
        sliceSha256: skinHash,
        source: "r2",
        displayName: "Too Huge",
        byteSize: MAX_SLICE_BYTES + 1,
        hasVisuals: true,
        hasAudio: false,
        nsfw: false,
        verifiedSfw: false,
      },
    });
    expect(wsTooBig.lastMessage()?.type).toBe("error");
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
      new Request("https://glamour.test/v1/flag", {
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
        new Request("https://glamour.test/v1/resolve-hash", {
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
      new Request(`https://glamour.test/v1/slices/${sliceHash}`, {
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
      new Request(`https://glamour.test/v1/slices/${sliceHash}`),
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
      new Request("https://glamour.test/v1/flag", {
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
        new Request("https://glamour.test/v1/resolve-hash", {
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

  it("accepts a full 46-hero roster and mod map in MatchRoom join under 2,048-byte attachment cap", async () => {
    const { env, rooms, ctx } = createTestEnv();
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
    const kp = await joinPeer(ws, matchId, heroes, mods);
    const msg = ws.lastMessage() as RoomStateMessage;
    expect(msg.type).toBe("room_state");
    expect(msg.peers).toHaveLength(1);
    expect(msg.peers[0]?.rosterHeroes).toHaveLength(46);
    expect(Object.keys(msg.peers[0]?.mods ?? {})).toHaveLength(46);
    // SRV-C1: attachment MUST stay minimal (< 256 B) while full PeerState lives in DO SQLite storage.
    expect(ws.peer.maxAttachmentBytes).toBeLessThan(256);
    const state = rooms.getState(matchId)!;
    expect(state.storage.data.has(`peer:${kp.deviceId}`)).toBe(true);
  });
});

// ---------------------------------------------------------------------------
// 6. Server Security & Hardening Regression Suite (SRV-C1..C4, H1..H6, M1..M6, L1..L3)
// ---------------------------------------------------------------------------

describe("Server Security & Hardening Regression Suite", () => {
  it("SRV-C1: persists 64-mod PeerState in DO SQLite across hibernation wakeup with <256B attachments and wipes storage when empty", async () => {
    const { env, rooms, ctx } = createTestEnv();
    const matchId = "match-64-mods-hibernation";
    const ws1 = await connectToMatchRoom(env, ctx, matchId);

    const heroes = Array.from({ length: MAX_MODS_PER_PEER }, (_, i) => `hero_${i}`);
    const mods: Record<string, HeroModDescriptor> = {};
    for (const hero of heroes) {
      mods[hero] = {
        heroSlug: hero,
        sliceSha256: await sha256Hex(`heavy-mod-${hero}`),
        source: "r2",
        displayName: `Long Descriptive Skin Pack Name For ${hero}`,
        byteSize: 12 * 1024 * 1024,
        hasVisuals: true,
        hasAudio: true,
        nsfw: false,
        verifiedSfw: false,
      };
    }
    const kp1 = await joinPeer(ws1, matchId, heroes, mods);
    expect(ws1.peer.maxAttachmentBytes).toBeLessThan(256);

    // Simulate Cloudflare DO hibernation wakeup (fresh MatchRoom instance, empty in-memory cache).
    rooms.simulateHibernationWakeup(matchId);

    // Confirm hero after hibernation wakeup -> loads 64-mod PeerState from DO storage!
    await ws1.sendAndWait(JSON.stringify({ type: "hero_confirmed", heroSlug: "hero_42" }));
    const afterWake = ws1.lastMessage() as RoomStateMessage;
    expect(afterWake.type).toBe("room_state");
    expect(afterWake.peers).toHaveLength(1);
    expect(afterWake.peers[0]?.confirmedHero).toBe("hero_42");
    expect(Object.keys(afterWake.peers[0]?.mods ?? {})).toHaveLength(MAX_MODS_PER_PEER);

    // Peer 2 joins after hibernation and receives peer 1's full 64-mod state.
    const ws2 = await connectToMatchRoom(env, ctx, matchId);
    const kp2 = await joinPeer(ws2, matchId, ["hero_0"], {});
    const p2View = ws2.lastMessage() as RoomStateMessage;
    expect(p2View.peers).toHaveLength(2);
    const p1SeenByP2 = p2View.peers.find((p) => p.deviceId === kp1.deviceId);
    expect(Object.keys(p1SeenByP2?.mods ?? {})).toHaveLength(MAX_MODS_PER_PEER);
    expect(p1SeenByP2?.confirmedHero).toBe("hero_42");

    // Peer 1 leaves -> peer:<kp1> deleted from DO storage while peer:<kp2> remains.
    const state = rooms.getState(matchId)!;
    await ws1.sendAndWait(JSON.stringify({ type: "leave" }));
    expect(state.storage.data.has(`peer:${kp1.deviceId}`)).toBe(false);
    expect(state.storage.data.has(`peer:${kp2.deviceId}`)).toBe(true);

    // Last peer disconnects -> entire DO storage wiped cleanly (no permanent storage leaks).
    await ws2.closeFromClient(1000, "Done");
    expect(state.storage.deleteAllCount).toBeGreaterThanOrEqual(1);
    expect(state.storage.data.size).toBe(0);
  });

  it("SRV-C2 & SRV-M4: closes enrichHeroModDescriptor verifiedSfw/source/URL forgery and tightens isAllowedGameBananaUrl", async () => {
    const { env } = createTestEnv();

    // Seed a real SFW GameBanana mod with one clean file and one pending-AV file.
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 562166,
      displayName: "Echo Paradox",
      nsfw: false,
      hasContentRatings: false,
      files: [
        {
          gbFileId: 1924969,
          fileName: "echo.zip",
          downloadUrl: "https://gamebanana.com/dl/1924969",
          byteSize: 4096,
        },
        {
          gbFileId: 1924970,
          fileName: "echo_pending.zip",
          downloadUrl: "https://gamebanana.com/dl/1924970",
          byteSize: 4096,
          avPending: true,
        },
      ],
      updatedAt: "2026-12-09T00:00:00.000Z",
    });

    // 1. Unknown gbModId + forged source:"gamebanana" -> downgraded to r2, verifiedSfw:false, downloadUrl:undefined
    const forgedUnknown = await enrichHeroModDescriptor(env.MOD_INDEX, {
      heroSlug: "paradox",
      sliceSha256: await sha256Hex("forged-unknown"),
      source: "gamebanana",
      gbModId: 999999,
      gbFileId: 111111,
      downloadUrl: "https://gamebanana.com/dl/111111",
      displayName: "Spoofed GB",
      byteSize: 1024,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: true,
    });
    expect(forgedUnknown?.source).toBe("r2");
    expect(forgedUnknown?.verifiedSfw).toBe(false);
    expect(forgedUnknown?.downloadUrl).toBeUndefined();

    // 2. Real SFW gbModId but mismatched/missing gbFileId -> downgraded to r2, verifiedSfw:false, downloadUrl:undefined
    const forgedWrongFile = await enrichHeroModDescriptor(env.MOD_INDEX, {
      heroSlug: "paradox",
      sliceSha256: await sha256Hex("forged-wrong-file"),
      source: "gamebanana",
      gbModId: 562166,
      gbFileId: 7777777,
      downloadUrl: "https://files.gamebanana.com/mods/spoofed.zip",
      displayName: "Spoofed File ID",
      byteSize: 1024,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: true,
    });
    expect(forgedWrongFile?.source).toBe("r2");
    expect(forgedWrongFile?.verifiedSfw).toBe(false);
    expect(forgedWrongFile?.downloadUrl).toBeUndefined();

    // 3. Real SFW gbModId + pending AV file -> downgraded to r2, verifiedSfw:false, downloadUrl:undefined
    const pendingFile = await enrichHeroModDescriptor(env.MOD_INDEX, {
      heroSlug: "paradox",
      sliceSha256: await sha256Hex("pending-av-file"),
      source: "gamebanana",
      gbModId: 562166,
      gbFileId: 1924970,
      downloadUrl: "https://gamebanana.com/dl/1924970",
      displayName: "Pending AV",
      byteSize: 4096,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: true,
    });
    expect(pendingFile?.source).toBe("r2");
    expect(pendingFile?.verifiedSfw).toBe(false);
    expect(pendingFile?.downloadUrl).toBeUndefined();

    // 4. Real SFW gbModId + matching clean gbFileId + forged downloadUrl -> canonical URL overwrites client URL!
    const validWithSpoofedUrl = await enrichHeroModDescriptor(env.MOD_INDEX, {
      heroSlug: "paradox",
      sliceSha256: await sha256Hex("valid-gb-clean-file"),
      source: "gamebanana",
      gbModId: 562166,
      gbFileId: 1924969,
      downloadUrl: "https://files.gamebanana.com/mods/attacker_different_mod.zip",
      displayName: "Echo Paradox",
      byteSize: 4096,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: false,
    });
    expect(validWithSpoofedUrl?.source).toBe("gamebanana");
    expect(validWithSpoofedUrl?.verifiedSfw).toBe(true);
    expect(validWithSpoofedUrl?.downloadUrl).toBe("https://gamebanana.com/dl/1924969");

    // 5. Tightened isAllowedGameBananaUrl checks
    expect(isAllowedGameBananaUrl("https://gamebanana.com/dl/1924969")).toBe(true);
    expect(isAllowedGameBananaUrl("https://files.gamebanana.com/mods/skin.zip")).toBe(true);
    expect(isAllowedGameBananaUrl("http://gamebanana.com/dl/1924969")).toBe(false);
    expect(isAllowedGameBananaUrl("https://gamebanana.com/dl/1924969?extra=1")).toBe(false);
    expect(isAllowedGameBananaUrl("https://gamebanana.com/dl/1924969#frag")).toBe(false);
    expect(isAllowedGameBananaUrl("https://gamebanana.com/dl/notanumber")).toBe(false);
    expect(isAllowedGameBananaUrl("https://gamebanana.com/dl/")).toBe(false);
    expect(isAllowedGameBananaUrl("https://files.gamebanana.com/")).toBe(false);
    expect(isAllowedGameBananaUrl("https://files.gamebanana.com/mods/../secret.zip")).toBe(false);
    expect(isAllowedGameBananaUrl("https://files.gamebanana.com/mods/%2e%2e/secret.zip")).toBe(false);
    expect(isAllowedGameBananaUrl("https://evil.example/dl/123")).toBe(false);
  });

  it("SRV-C3 & SRV-H4 & SRV-M1 & SRV-M2: stages multipart safely, prevents race deletion, enforces cumulative 160 MiB cap, binds signatures, and catches R2 errors", async () => {
    const { env, r2, ctx } = createTestEnv();
    const legit = await generateDeviceKeypair();
    const attacker = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    const goodBytes = makeVpkBytes("legitimate-slice-content");
    const goodHash = await sha256Hex(goodBytes);

    // Attacker starts a multipart upload targeting goodHash BEFORE legit uploads.
    const atkInitBody = JSON.stringify({ totalBytes: goodBytes.byteLength });
    const atkInitHeaders = await buildSignedAuthHeaders(
      attacker.privateKey,
      attacker.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_INIT,
      await sha256Hex(`${goodHash}:${await sha256Hex(atkInitBody)}`),
    );

    // Tampered init body (different totalBytes than signed) MUST fail with 401 (SRV-M1)!
    const tamperedInitRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${goodHash}/multipart/init`, {
        method: "POST",
        headers: { "Content-Type": "application/json", ...atkInitHeaders },
        body: JSON.stringify({ totalBytes: 12345 }),
      }),
      env,
      ctx,
    );
    expect(tamperedInitRes.status).toBe(401);
    expect(tamperedInitRes.headers.get(AUTH_HEADER_SERVER_TIME)).toMatch(/^\d+$/);

    const atkInitRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${goodHash}/multipart/init`, {
        method: "POST",
        headers: { "Content-Type": "application/json", ...atkInitHeaders },
        body: atkInitBody,
      }),
      env,
      ctx,
    );
    expect(atkInitRes.status).toBe(201);
    const atkInit = (await atkInitRes.json()) as MultipartInitResponse;
    if (atkInit.deduplicated) throw new Error("expected new upload");

    // Upload poisoned bytes (valid VPK magic, wrong SHA-256) to attacker's staging upload.
    const poisoned = makeVpkBytes("poisoned-bytes-wrong-hash");
    const p1Headers = await buildSignedAuthHeaders(
      attacker.privateKey,
      attacker.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_PART,
      await sha256Hex(`${goodHash}:${atkInit.uploadId}:1:${await sha256Hex(poisoned)}`),
    );
    const p1Res = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${goodHash}/multipart/${atkInit.uploadId}/part/1`,
        { method: "PUT", headers: p1Headers, body: poisoned },
      ),
      env,
      ctx,
    );
    expect(p1Res.status).toBe(200);
    const p1 = (await p1Res.json()) as MultipartPartResponse;

    // Meanwhile, legitimate uploader publishes the real bytes via single-PUT.
    const legitPutHeaders = await buildSignedAuthHeaders(
      legit.privateKey,
      legit.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      goodHash,
    );
    const legitRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${goodHash}`, {
        method: "PUT",
        headers: legitPutHeaders,
        body: goodBytes,
      }),
      env,
      ctx,
    );
    expect(legitRes.status).toBe(201);

    // Replaying complete signature signed without :sha256/:uploadId binding MUST fail with 401 (SRV-M1)!
    const compJson = JSON.stringify({ parts: [{ partNumber: 1, etag: p1.etag }] });
    const oldStyleCompHeaders = await buildSignedAuthHeaders(
      attacker.privateKey,
      attacker.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_COMPLETE,
      await sha256Hex(compJson),
    );
    const badSigComp = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${goodHash}/multipart/${atkInit.uploadId}/complete`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json", ...oldStyleCompHeaders },
          body: compJson,
        },
      ),
      env,
      ctx,
    );
    expect(badSigComp.status).toBe(401);

    // Attacker completes with valid bound signature -> deduplicates cleanly and NEVER corrupts/deletes live slices/<goodHash>!
    const validCompHeaders = await buildSignedAuthHeaders(
      attacker.privateKey,
      attacker.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_COMPLETE,
      await sha256Hex(`${goodHash}:${atkInit.uploadId}:${await sha256Hex(compJson)}`),
    );
    const compRes = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${goodHash}/multipart/${atkInit.uploadId}/complete`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json", ...validCompHeaders },
          body: compJson,
        },
      ),
      env,
      ctx,
    );
    expect(compRes.status).toBe(200);
    expect(r2.objects.get(`slices/${goodHash}`)?.bytes).toEqual(goodBytes);
    expect(r2.objects.has(`staging/${atkInit.uploadId}`)).toBe(false);

    // SRV-H4: Hard ceiling 20 parts × 8 MiB = 160 MiB (part 21 rejected 400, >8 MiB rejected 413, 0 KV writes/part),
    // and R2 uploadPart errors return sanitized 502!
    const cumHash = await sha256Hex("cumulative-limit-test");
    const cumInitHeaders = await buildSignedAuthHeaders(
      legit.privateKey,
      legit.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_INIT,
      await sha256Hex(`${cumHash}:${await sha256Hex("")}`),
    );
    const cumInitRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${cumHash}/multipart/init`, {
        method: "POST",
        headers: cumInitHeaders,
      }),
      env,
      ctx,
    );
    expect(cumInitRes.status).toBe(201);
    const cumInit = (await cumInitRes.json()) as MultipartInitResponse;
    if (cumInit.deduplicated) throw new Error("unexpected dedupe");

    const smallPart = new Uint8Array(64).fill(0x55);
    const p21Headers = await buildSignedAuthHeaders(
      legit.privateKey,
      legit.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_PART,
      await sha256Hex(`${cumHash}:${cumInit.uploadId}:21:${await sha256Hex(smallPart)}`),
    );
    const part21Res = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${cumHash}/multipart/${cumInit.uploadId}/part/21`,
        { method: "PUT", headers: p21Headers, body: smallPart },
      ),
      env,
      ctx,
    );
    expect(part21Res.status).toBe(400);

    // R2 uploadPart internal error returns sanitized 502 (never unhandled 500 or leaked internal message)
    r2.failNextUploadPartError = new Error("INTERNAL_R2_SECRET_DETAIL");
    const p2Headers = await buildSignedAuthHeaders(
      legit.privateKey,
      legit.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_PART,
      await sha256Hex(`${cumHash}:${cumInit.uploadId}:2:${await sha256Hex(smallPart)}`),
    );
    const r2ErrRes = await callWorker(
      new Request(
        `https://glamour.test/v1/slices/${cumHash}/multipart/${cumInit.uploadId}/part/2`,
        { method: "PUT", headers: p2Headers, body: smallPart },
      ),
      env,
      ctx,
    );
    expect(r2ErrRes.status).toBe(502);
    const r2ErrText = await r2ErrRes.text();
    expect(r2ErrText).not.toContain("INTERNAL_R2_SECRET_DETAIL");
  });

  it("SRV-C4: blocks dedup NSFW griefing, rejects flagging unknown hashes (404), hides phantom R2 KV entries, and deduplicates Sybil flags by IP subnet", async () => {
    const { env, ctx } = createTestEnv({ NSFW_FLAG_THRESHOLD: "3" });
    const uploader = await generateDeviceKeypair();
    const griefer = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // 1. Legitimate SFW upload with unsanitized displayName (SRV-M5 check too!)
    const bytes = makeVpkBytes("clean-abrams-skin");
    const hash = await sha256Hex(bytes);
    const putHeaders = await buildSignedAuthHeaders(
      uploader.privateKey,
      uploader.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      hash,
    );
    const put1 = await callWorker(
      new Request(`https://glamour.test/v1/slices/${hash}`, {
        method: "PUT",
        headers: {
          ...putHeaders,
          [SLICE_HEADER_HERO]: "atlas",
          [SLICE_HEADER_NAME]: "<script>alert('xss')</script>\"Abrams\"\\`" + "A".repeat(80),
        },
        body: bytes,
      }),
      env,
      ctx,
    );
    expect(put1.status).toBe(201);
    const storedAfterPut = await getModIndexRecord(env.MOD_INDEX, hash);
    expect(storedAfterPut?.nsfw).toBe(false);
    expect(storedAfterPut?.r2Stored).toBe(true);
    expect(storedAfterPut?.displayName).not.toContain("<");
    expect(storedAfterPut?.displayName).not.toContain(">");
    expect(storedAfterPut?.displayName).not.toContain("'");
    expect(storedAfterPut?.displayName).not.toContain('"');
    expect(storedAfterPut?.displayName).not.toContain("\\");
    expect(storedAfterPut?.displayName?.length).toBeLessThanOrEqual(64);

    // 2. Griefer sends X-Glamour-Nsfw: true on duplicate PUT AND multipart/init -> MUST NOT flip nsfw!
    const grieferPutHeaders = await buildSignedAuthHeaders(
      griefer.privateKey,
      griefer.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      hash,
    );
    const griefPut = await callWorker(
      new Request(`https://glamour.test/v1/slices/${hash}`, {
        method: "PUT",
        headers: { ...grieferPutHeaders, [SLICE_HEADER_NSFW]: "true" },
        body: bytes,
      }),
      env,
      ctx,
    );
    expect(griefPut.status).toBe(200);
    expect((await getModIndexRecord(env.MOD_INDEX, hash))?.nsfw).toBe(false);

    const grieferMpHeaders = await buildSignedAuthHeaders(
      griefer.privateKey,
      griefer.pubKeyHex,
      now,
      AUTH_ACTIONS.MULTIPART_INIT,
      await sha256Hex(`${hash}:${await sha256Hex("")}`),
    );
    const griefMp = await callWorker(
      new Request(`https://glamour.test/v1/slices/${hash}/multipart/init`, {
        method: "POST",
        headers: { ...grieferMpHeaders, [SLICE_HEADER_NSFW]: "true" },
      }),
      env,
      ctx,
    );
    expect(griefMp.status).toBe(200);
    expect((await getModIndexRecord(env.MOD_INDEX, hash))?.nsfw).toBe(false);

    // 3. Flagging an unknown/unbacked hash returns 404 and does NOT create a phantom KV entry!
    const unknownHash = await sha256Hex("never-uploaded-slice");
    const unknownFlagBody = JSON.stringify({ sha256: unknownHash, reason: "broken" });
    const unknownFlagHeaders = await buildSignedAuthHeaders(
      griefer.privateKey,
      griefer.pubKeyHex,
      now,
      AUTH_ACTIONS.FLAG,
      await sha256Hex(unknownFlagBody),
    );
    const unknownFlagRes = await callWorker(
      new Request("https://glamour.test/v1/flag", {
        method: "POST",
        headers: { "Content-Type": "application/json", ...unknownFlagHeaders },
        body: unknownFlagBody,
      }),
      env,
      ctx,
    );
    expect(unknownFlagRes.status).toBe(404);
    expect(await getModIndexRecord(env.MOD_INDEX, unknownHash)).toBeNull();

    // 4. Phantom unbacked "r2" KV entry (no R2 object + r2Stored: false) returns found: false on resolve-hash
    const phantomHash = await sha256Hex("phantom-kv-entry");
    await putModIndexRecord(env.MOD_INDEX, {
      sha256: phantomHash,
      source: "r2",
      r2Stored: false,
      sourceNsfw: false,
      nsfw: false,
      verifiedSfw: false,
      blocked: false,
      flagCounts: { nsfw: 0, broken: 1, cheat: 0 },
      flagReporters: { nsfw: [], broken: ["old"], cheat: [] },
      updatedAt: "2026-12-08T00:00:00.000Z",
    });
    const phantomResolve = (await (
      await callWorker(
        new Request("https://glamour.test/v1/resolve-hash", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sha256: phantomHash }),
        }),
        env,
        ctx,
      )
    ).json()) as ResolveHashResponse;
    expect(phantomResolve.found).toBe(false);

    // 5. Sybil flagging mitigation: 3 distinct keys on the same /24 IPv4 subnet only count as 1 vote!
    const sendIpFlag = async (
      kp: Awaited<ReturnType<typeof generateDeviceKeypair>>,
      ip: string,
    ): Promise<FlagResponse> => {
      const body = JSON.stringify({ sha256: hash, reason: "nsfw" });
      const headers = await buildSignedAuthHeaders(
        kp.privateKey,
        kp.pubKeyHex,
        now,
        AUTH_ACTIONS.FLAG,
        await sha256Hex(body),
      );
      const res = await callWorker(
        new Request("https://glamour.test/v1/flag", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "CF-Connecting-IP": ip,
            ...headers,
          },
          body,
        }),
        env,
        ctx,
      );
      expect(res.status).toBe(200);
      return (await res.json()) as FlagResponse;
    };

    const sybil1 = await sendIpFlag(await generateDeviceKeypair(), "203.0.113.10");
    const sybil2 = await sendIpFlag(await generateDeviceKeypair(), "203.0.113.42");
    const sybil3 = await sendIpFlag(await generateDeviceKeypair(), "203.0.113.250");
    expect(sybil1.accepted).toBe(true);
    expect(sybil2.accepted).toBe(false);
    expect(sybil3.accepted).toBe(false);
    expect(sybil3.flagCounts.nsfw).toBe(1);
    expect(sybil3.nsfw).toBe(false);

    // Distinct IPv6 /48 subnet counts as vote #2; second address in same /48 is deduplicated!
    const v6a = await sendIpFlag(await generateDeviceKeypair(), "2001:db8:abcd:0001::1");
    const v6b = await sendIpFlag(await generateDeviceKeypair(), "2001:db8:abcd:9999::2");
    expect(v6a.accepted).toBe(true);
    expect(v6b.accepted).toBe(false);
    expect(v6b.flagCounts.nsfw).toBe(2);

    // Third distinct subnet crosses threshold 3 -> nsfw flips true!
    const subnet3 = await sendIpFlag(await generateDeviceKeypair(), "198.51.100.7");
    expect(subnet3.accepted).toBe(true);
    expect(subnet3.flagCounts.nsfw).toBe(3);
    expect(subnet3.nsfw).toBe(true);
  });

  it("SRV-H1 & SRV-H3: blocks X-Glamour-Match-Id hijack, caps sockets, kicks unauth via alarm, prevents async join TOCTOU, and handles cleanup errors", async () => {
    const { env, kv, rooms, ctx } = createTestEnv();
    const matchId = "room-legit-A";

    // 1. Malformed percent encoding in matchId returns 400 (never 500)
    const badPct = await callWorker(
      new Request("https://glamour.test/v1/match/%E0%A4%A/ws", {
        headers: { Upgrade: "websocket" },
      }),
      env,
      ctx,
    );
    expect(badPct.status).toBe(400);

    // 2. Spoofed X-Glamour-Match-Id header is stripped and ignored; room stays bound to URL matchId
    const hijackReq = new Request(`https://glamour.test/v1/match/${matchId}/ws`, {
      method: "GET",
      headers: {
        Upgrade: "websocket",
        "X-Glamour-Match-Id": "room-hijack-B",
      },
    });
    const hijackRes = await callWorker(hijackReq, env, ctx);
    expect(hijackRes.status).toBe(101);
    const ws1 = (hijackRes as unknown as { webSocket: MockWebSocket }).webSocket;
    const kp1 = await joinPeer(ws1, matchId, ["atlas"], {});
    const state1 = ws1.lastMessage() as RoomStateMessage;
    expect(state1.type).toBe("room_state");
    expect(state1.matchId).toBe(matchId);

    // Direct DO fetch with mismatched path matchId is rejected with 400 and does NOT overwrite matchId
    const stub = env.MATCH_ROOMS.get(env.MATCH_ROOMS.idFromName(matchId));
    const mismatchDoRes = await stub.fetch(
      new Request("https://glamour.test/v1/match/room-other-C/ws", {
        method: "GET",
        headers: { Upgrade: "websocket" },
      }),
    );
    expect(mismatchDoRes.status).toBe(400);

    // 3. Async handleJoin TOCTOU: hero_confirmed during slow re-join is preserved (not clobbered!)
    const roomStateObj = rooms.getState(matchId)!;
    const storagePutsBeforeSecondWs = roomStateObj.storage.putCount;
    const ws2 = await connectToMatchRoom(env, ctx, matchId);
    // matchId was already persisted; second upgrade MUST NOT write matchId again.
    expect(roomStateObj.storage.putCount).toBe(storagePutsBeforeSecondWs);

    // Slow down KV get during re-join while hero_confirmed arrives mid-flight.
    const slowModHash = await sha256Hex("slow-kv-mod");
    kv.delayOnGetMs = 25;
    const slowRejoinPromise = joinPeer(
      ws1,
      matchId,
      ["atlas", "haze"],
      {
        atlas: {
          heroSlug: "atlas",
          sliceSha256: slowModHash,
          source: "r2",
          displayName: "Updated Skin",
          byteSize: 2048,
          hasVisuals: true,
          hasAudio: false,
          nsfw: false,
          verifiedSfw: false,
        },
      },
      kp1,
    );
    await ws1.sendAndWait(JSON.stringify({ type: "hero_confirmed", heroSlug: "atlas" }));
    await slowRejoinPromise;
    kv.delayOnGetMs = 0;

    const afterRace = ws1.lastMessage() as RoomStateMessage;
    const p1AfterRace = afterRace.peers.find((p) => p.deviceId === kp1.deviceId);
    expect(p1AfterRace?.confirmedHero).toBe("atlas");
    expect(p1AfterRace?.mods.atlas?.displayName).toBe("Updated Skin");

    // 4. Unauthenticated socket ws2 is kicked by DO alarm() after UNAUTH_SOCKET_TIMEOUT_MS
    expect(roomStateObj.storage.alarmTimeMs).not.toBeNull();
    const unauthAttachment = ws2.peer.deserializeAttachment() as Record<string, unknown>;
    ws2.peer.serializeAttachment({
      ...unauthAttachment,
      connectedAt: Date.now() - UNAUTH_SOCKET_TIMEOUT_MS - 1000,
    });
    await roomStateObj.triggerAlarm();
    expect(ws2.closed).toBe(true);
    expect(ws2.closeCode).toBe(4008);

    // 5. cleanupDisconnectedSocket / webSocketError still broadcasts removal even if serializeAttachment throws!
    const ws3 = await connectToMatchRoom(env, ctx, matchId);
    const kp3 = await joinPeer(ws3, matchId, ["haze"], {});
    expect((ws1.lastMessage() as RoomStateMessage).peers).toHaveLength(2);
    ws3.peer.throwOnNextSerializeAttachment = true;
    await ws3.triggerServerError(new Error("boom"));
    expect(ws3.closed).toBe(true);
    const afterErrBroadcast = ws1.lastMessage() as RoomStateMessage;
    expect(afterErrBroadcast.peers).toHaveLength(1);
    expect(afterErrBroadcast.peers.some((p) => p.deviceId === kp3.deviceId)).toBe(false);

    // 6. Per-socket rate limit rejects message flood
    let sawRateLimitError = false;
    for (let i = 0; i < 30; i++) {
      await ws1.sendAndWait(JSON.stringify({ type: "hero_confirmed", heroSlug: "atlas" }));
      const last = ws1.lastMessage();
      if (last?.type === "error" && last.message === "Rate limit exceeded") {
        sawRateLimitError = true;
        break;
      }
    }
    expect(sawRateLimitError).toBe(true);

    // 7. Total WebSocket cap (24 max sockets -> 25th returns 429 + Retry-After)
    const capRoom = "room-socket-cap";
    for (let i = 0; i < 24; i++) {
      await connectToMatchRoom(env, ctx, capRoom);
    }
    const overCapRes = await callWorker(
      new Request(`https://glamour.test/v1/match/${capRoom}/ws`, {
        method: "GET",
        headers: { Upgrade: "websocket" },
      }),
      env,
      ctx,
    );
    expect(overCapRes.status).toBe(429);
    expect(overCapRes.headers.get("Retry-After")).toBe("5");
  });

  it("SRV-H6 & SRV-M3 & SRV-L1: enforces rate limiting (429), security headers, HEAD support, and sanitized JSON 500 fallback", async () => {
    const { env, kv, ctx } = createTestEnv();

    // 1. HEAD /health
    const headHealth = await callWorker(
      new Request("https://glamour.test/health", { method: "HEAD" }),
      env,
      ctx,
    );
    expect(headHealth.status).toBe(200);
    expect(await headHealth.text()).toBe("");

    // 2. GET & HEAD /bridge.html security headers (CSP with script sha256, nosniff, X-Frame-Options DENY, no ACAO: *)
    for (const method of ["GET", "HEAD"] as const) {
      const bridgeRes = await callWorker(
        new Request("https://glamour.test/bridge.html", { method }),
        env,
        ctx,
      );
      expect(bridgeRes.status).toBe(200);
      expect(bridgeRes.headers.get("X-Content-Type-Options")).toBe("nosniff");
      expect(bridgeRes.headers.get("X-Frame-Options")).toBe("DENY");
      expect(bridgeRes.headers.get("Access-Control-Allow-Origin")).toBeNull();
      const csp = bridgeRes.headers.get("Content-Security-Policy") ?? "";
      expect(csp).toContain("script-src 'sha256-");
      expect(csp).toContain("connect-src http://127.0.0.1:* ws://127.0.0.1:*");
      expect(csp).toContain("frame-ancestors 'none'");
    }

    // 3. GET & HEAD /v1/slices/:sha256 security headers
    const kp = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);
    const vpkBytes = makeVpkBytes("security-header-slice");
    const vpkHash = await sha256Hex(vpkBytes);
    const putHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      vpkHash,
    );
    const putRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${vpkHash}`, {
        method: "PUT",
        headers: putHeaders,
        body: vpkBytes,
      }),
      env,
      ctx,
    );
    expect(putRes.status).toBe(201);

    const headSlice = await callWorker(
      new Request(`https://glamour.test/v1/slices/${vpkHash}`, { method: "HEAD" }),
      env,
      ctx,
    );
    expect(headSlice.status).toBe(200);
    expect(headSlice.headers.get("Content-Length")).toBe(String(vpkBytes.byteLength));
    expect(headSlice.headers.get("X-Content-Type-Options")).toBe("nosniff");
    expect(headSlice.headers.get("Content-Disposition")).toBe(
      `attachment; filename="${vpkHash}.bin"`,
    );
    expect(headSlice.headers.get("Content-Security-Policy")).toBe("default-src 'none'; sandbox");
    expect(await headSlice.text()).toBe("");

    // 4. Rate limiter returns 429 + Retry-After when /v1/flag is flooded from one IP
    const floodIp = "198.51.100.99";
    let hit429 = false;
    for (let i = 0; i < 35; i++) {
      const res = await callWorker(
        new Request("https://glamour.test/v1/flag", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "CF-Connecting-IP": floodIp,
          },
          body: "{}",
        }),
        env,
        ctx,
      );
      if (res.status === 429) {
        expect(Number(res.headers.get("Retry-After"))).toBeGreaterThan(0);
        hit429 = true;
        break;
      }
    }
    expect(hit429).toBe(true);

    // 5. Top-level try/catch returns sanitized JSON 500 on unexpected internal errors
    kv.throwOnNextGet = true;
    const errRes = await callWorker(
      new Request("https://glamour.test/v1/resolve-hash", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ sha256: vpkHash }),
      }),
      env,
      ctx,
    );
    expect(errRes.status).toBe(500);
    expect(await errRes.json()).toEqual({ error: "Internal server error" });
  });

  it("SRV-H2 & SRV-H3 & SRV-C4: rejects blocked PUT before reading body, enforces 12-peer cap under concurrent slow joins, and caps flagReporters at 32", async () => {
    const { env, kv, ctx } = createTestEnv({ NSFW_FLAG_THRESHOLD: "3" });
    const kp = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // 1. Blocked slice PUT rejects with 403 BEFORE consuming request body stream (SRV-H2)
    const blockedBytes = makeVpkBytes("blocked-before-read");
    const blockedHash = await sha256Hex(blockedBytes);
    await putModIndexRecord(env.MOD_INDEX, {
      sha256: blockedHash,
      source: "r2",
      r2Stored: true,
      byteSize: blockedBytes.byteLength,
      sourceNsfw: false,
      nsfw: false,
      verifiedSfw: false,
      blocked: true,
      flagCounts: { nsfw: 0, broken: 0, cheat: 5 },
      flagReporters: { nsfw: [], broken: [], cheat: ["a", "b", "c", "d", "e"] },
      updatedAt: "2026-12-09T00:00:00.000Z",
    });

    let blockedBodyRead = false;
    const blockedStream = new ReadableStream<Uint8Array>(
      {
        pull(controller) {
          blockedBodyRead = true;
          controller.enqueue(blockedBytes);
          controller.close();
        },
      },
      { highWaterMark: 0 },
    );
    const blockedHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      blockedHash,
    );
    const blockedReq = new Request(`https://glamour.test/v1/slices/${blockedHash}`, {
      method: "PUT",
      headers: blockedHeaders,
      body: blockedStream,
      // @ts-expect-error Node undici requires duplex for ReadableStream request bodies.
      duplex: "half",
    });
    const blockedRes = await callWorker(blockedReq, env, ctx);
    expect(blockedRes.status).toBe(403);
    expect(blockedBodyRead).toBe(false);
    expect(blockedReq.bodyUsed).toBe(false);

    // 2. Concurrent slow handleJoin burst (15 simultaneous peers) NEVER exceeds MAX_ROOM_PEERS (12) (SRV-H3)
    const raceMatchId = "room-concurrent-15-peers";
    const raceSockets: MockWebSocket[] = [];
    for (let i = 0; i < 15; i++) {
      raceSockets.push(await connectToMatchRoom(env, ctx, raceMatchId));
    }
    kv.delayOnGetMs = 15;
    await Promise.all(
      raceSockets.map(async (ws, idx) => {
        const modHash = await sha256Hex(`race-mod-${idx}`);
        await joinPeer(ws, raceMatchId, ["atlas"], {
          atlas: {
            heroSlug: "atlas",
            sliceSha256: modHash,
            source: "r2",
            displayName: `Race ${idx}`,
            byteSize: 1024,
            hasVisuals: true,
            hasAudio: false,
            nsfw: false,
            verifiedSfw: false,
          },
        });
      }),
    );
    kv.delayOnGetMs = 0;

    const openSockets = raceSockets.filter((ws) => !ws.closed);
    const rejectedSockets = raceSockets.filter((ws) => ws.closed && ws.closeCode === 4003);
    expect(openSockets).toHaveLength(12);
    expect(rejectedSockets).toHaveLength(3);
    const finalRoomState = openSockets[0]!.lastMessage() as RoomStateMessage;
    expect(finalRoomState.peers).toHaveLength(12);

    // 3. flagReporters array is strictly capped at 32 entries (SRV-C4)
    const capSlice = makeVpkBytes("flag-cap-test");
    const capHash = await sha256Hex(capSlice);
    const capPutHeaders = await buildSignedAuthHeaders(
      kp.privateKey,
      kp.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      capHash,
    );
    expect(
      (
        await callWorker(
          new Request(`https://glamour.test/v1/slices/${capHash}`, {
            method: "PUT",
            headers: capPutHeaders,
            body: capSlice,
          }),
          env,
          ctx,
        )
      ).status,
    ).toBe(201);

    let acceptedCount = 0;
    for (let i = 0; i < 36; i++) {
      const reporter = await generateDeviceKeypair();
      const body = JSON.stringify({ sha256: capHash, reason: "broken" });
      const headers = await buildSignedAuthHeaders(
        reporter.privateKey,
        reporter.pubKeyHex,
        now,
        AUTH_ACTIONS.FLAG,
        await sha256Hex(body),
      );
      const res = await callWorker(
        new Request("https://glamour.test/v1/flag", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "CF-Connecting-IP": `10.${i}.1.1`,
            ...headers,
          },
          body,
        }),
        env,
        ctx,
      );
      expect(res.status).toBe(200);
      const flagResp = (await res.json()) as FlagResponse;
      if (flagResp.accepted) {
        acceptedCount++;
      }
    }
    expect(acceptedCount).toBe(32);
    const cappedRecord = await getModIndexRecord(env.MOD_INDEX, capHash);
    expect(cappedRecord?.flagReporters.broken).toHaveLength(32);
  });

  it("SRV-M2: attaches rejection handler to crypto.DigestStream.digest on oversized/aborted multipart streams", async () => {
    const { env, ctx } = createTestEnv();
    const kp = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // Mock Cloudflare workerd's crypto.DigestStream so aborting rejects `.digest`.
    let digestRejectCount = 0;
    class MockRejectingDigestStream extends WritableStream<Uint8Array> {
      readonly digest: Promise<ArrayBuffer>;
      constructor(_algo: string) {
        let rejectDigest!: (err: unknown) => void;
        const digestPromise = new Promise<ArrayBuffer>((_res, rej) => {
          rejectDigest = rej;
        });
        super({
          write() {
            // Consume bytes until aborted
          },
          abort(reason) {
            digestRejectCount++;
            rejectDigest(reason ?? new Error("Aborted"));
          },
        });
        this.digest = digestPromise;
      }
    }

    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => {
      unhandled.push(reason);
    };
    process.on("unhandledRejection", onUnhandled);
    const cryptoObj = crypto as unknown as Record<string, unknown>;
    const prevDigestStream = cryptoObj.DigestStream;
    cryptoObj.DigestStream = MockRejectingDigestStream;

    try {
      const dummyBytes = makeVpkBytes("digest-stream-abort-test");
      const targetHash = await sha256Hex(dummyBytes);
      const initHeaders = await buildSignedAuthHeaders(
        kp.privateKey,
        kp.pubKeyHex,
        now,
        AUTH_ACTIONS.MULTIPART_INIT,
        await sha256Hex(`${targetHash}:${await sha256Hex("")}`),
      );
      const initRes = await callWorker(
        new Request(`https://glamour.test/v1/slices/${targetHash}/multipart/init`, {
          method: "POST",
          headers: initHeaders,
        }),
        env,
        ctx,
      );
      expect(initRes.status).toBe(201);
      const initBody = (await initRes.json()) as MultipartInitResponse;
      if (initBody.deduplicated) throw new Error("unexpected dedupe");

      // Upload a part, then inject an erroring stream on staging get to force pipe abort.
      const p1Headers = await buildSignedAuthHeaders(
        kp.privateKey,
        kp.pubKeyHex,
        now,
        AUTH_ACTIONS.MULTIPART_PART,
        await sha256Hex(`${targetHash}:${initBody.uploadId}:1:${await sha256Hex(dummyBytes)}`),
      );
      const p1Res = await callWorker(
        new Request(
          `https://glamour.test/v1/slices/${targetHash}/multipart/${initBody.uploadId}/part/1`,
          { method: "PUT", headers: p1Headers, body: dummyBytes },
        ),
        env,
        ctx,
      );
      const p1 = (await p1Res.json()) as MultipartPartResponse;

      const origGet = env.MOD_SLICES.get.bind(env.MOD_SLICES);
      env.MOD_SLICES.get = (async (key: string) => {
        if (key.startsWith("staging/")) {
          const failingStream = new ReadableStream<Uint8Array>({
            start(controller) {
              controller.enqueue(dummyBytes);
              controller.error(new Error("Simulated R2 read abort"));
            },
          });
          return {
            key,
            size: dummyBytes.byteLength,
            body: failingStream,
          } as unknown as R2ObjectBody;
        }
        return origGet(key);
      }) as typeof env.MOD_SLICES.get;

      const compJson = JSON.stringify({ parts: [{ partNumber: 1, etag: p1.etag }] });
      const compHeaders = await buildSignedAuthHeaders(
        kp.privateKey,
        kp.pubKeyHex,
        now,
        AUTH_ACTIONS.MULTIPART_COMPLETE,
        await sha256Hex(`${targetHash}:${initBody.uploadId}:${await sha256Hex(compJson)}`),
      );
      const compRes = await callWorker(
        new Request(
          `https://glamour.test/v1/slices/${targetHash}/multipart/${initBody.uploadId}/complete`,
          {
            method: "POST",
            headers: { "Content-Type": "application/json", ...compHeaders },
            body: compJson,
          },
        ),
        env,
        ctx,
      );
      expect(compRes.status).toBe(400);
      // Allow microtasks to flush so any unhandled rejection would surface.
      await new Promise((r) => setTimeout(r, 10));
      expect(digestRejectCount).toBeGreaterThanOrEqual(1);
      expect(unhandled).toEqual([]);
    } finally {
      if (prevDigestStream === undefined) {
        delete cryptoObj.DigestStream;
      } else {
        cryptoObj.DigestStream = prevDigestStream;
      }
      process.off("unhandledRejection", onUnhandled);
    }
  });

  it("accepts legacy X-Synclock-* auth and slice headers as backwards-compatible fallback", async () => {
    const { env, ctx } = createTestEnv();
    const uploader = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);
    const body = makeVpkBytes("legacy-client-slice");
    const hash = await sha256Hex(body);
    const canonicalHeaders = await buildSignedAuthHeaders(
      uploader.privateKey,
      uploader.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      hash,
    );
    const legacyHeaders: Record<string, string> = {
      "X-Synclock-PubKey": canonicalHeaders["X-Glamour-PubKey"] ?? "",
      "X-Synclock-Ts": canonicalHeaders["X-Glamour-Ts"] ?? "",
      "X-Synclock-Sig": canonicalHeaders["X-Glamour-Sig"] ?? "",
      "X-Synclock-Hero": "atlas",
      "X-Synclock-Name": "Legacy Client Skin",
      "X-Synclock-Has-Visuals": "true",
      "X-Synclock-Has-Audio": "false",
      "X-Synclock-Nsfw": "false",
    };

    const res = await callWorker(
      new Request(`https://glamour.test/v1/slices/${hash}`, {
        method: "PUT",
        headers: legacyHeaders,
        body,
      }),
      env,
      ctx,
    );
    expect(res.status).toBe(201);
    const json = (await res.json()) as UploadSliceResponse;
    expect(json.deduplicated).toBe(false);
    expect(json.descriptor.sliceSha256).toBe(hash);
    expect(json.descriptor.heroSlug).toBe("atlas");
    expect(json.descriptor.displayName).toBe("Legacy Client Skin");
  });

  it("returns X-Glamour-Server-Time on /health, returns 404 (not 304) for missing slice ETag, preserves GB NSFW source, and supports gbModId flag fallback", async () => {
    const { env, ctx } = createTestEnv();
    const reporter = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // 1. /health includes X-Glamour-Server-Time header
    const healthRes = await callWorker(new Request("https://glamour.test/health"), env, ctx);
    expect(healthRes.status).toBe(200);
    expect(healthRes.headers.get(AUTH_HEADER_SERVER_TIME)).toMatch(/^\d+$/);

    // 2. GET /v1/slices/<missing> with matching If-None-Match MUST return 404, not 304
    const missingSha = await sha256Hex("nonexistent-slice-for-etag-test");
    const etagRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${missingSha}`, {
        headers: { "If-None-Match": `"${missingSha}"` },
      }),
      env,
      ctx,
    );
    expect(etagRes.status).toBe(404);

    // 3. GameBanana NSFW mod preserves source="gamebanana" + nsfw=true + verifiedSfw=false
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 901234,
      displayName: "NSFW GB Skin",
      nsfw: true,
      hasContentRatings: true,
      blocked: false,
      files: [
        {
          gbFileId: 888001,
          fileName: "nsfw_skin.zip",
          downloadUrl: "https://gamebanana.com/dl/888001",
          byteSize: 2048,
          avPending: false,
          unsafe: false,
        },
      ],
      updatedAt: new Date(now * 1000).toISOString(),
    });
    const gbNsfwSha = await sha256Hex("gb-nsfw-unindexed-slice");
    const enriched = await enrichHeroModDescriptor(env.MOD_INDEX, {
      heroSlug: "haze",
      sliceSha256: gbNsfwSha,
      source: "gamebanana",
      gbModId: 901234,
      gbFileId: 888001,
      downloadUrl: "https://gamebanana.com/dl/888001",
      displayName: "NSFW GB Skin",
      byteSize: 2048,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: true,
    });
    expect(enriched?.source).toBe("gamebanana");
    expect(enriched?.nsfw).toBe(true);
    expect(enriched?.verifiedSfw).toBe(false);
    expect(enriched?.downloadUrl).toBe("https://gamebanana.com/dl/888001");

    // 4. Flagging a GB mod whose slice hash is not yet in hash:<sha> succeeds via gbModId fallback
    const flagBody = JSON.stringify({
      sha256: gbNsfwSha,
      reason: "nsfw",
      gbModId: 901234,
    });
    const flagHeaders = await buildSignedAuthHeaders(
      reporter.privateKey,
      reporter.pubKeyHex,
      now,
      AUTH_ACTIONS.FLAG,
      await sha256Hex(flagBody),
    );
    const flagRes = await callWorker(
      new Request("https://glamour.test/v1/flag", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "CF-Connecting-IP": "::ffff:cb00:7101",
          ...flagHeaders,
        },
        body: flagBody,
      }),
      env,
      ctx,
    );
    expect(flagRes.status).toBe(200);
    const flagJson = (await flagRes.json()) as {
      accepted: boolean;
      flagCounts: { nsfw: number; broken: number; cheat: number };
      nsfw: boolean;
      verifiedSfw: boolean;
    };
    expect(flagJson.accepted).toBe(true);
    expect(flagJson.flagCounts.nsfw).toBe(1);
    expect(flagJson.nsfw).toBe(true);
    expect(flagJson.verifiedSfw).toBe(false);
  });

  it("verifies R2 object existence on /v1/resolve-hash for r2Stored:true orphans & avPending GB records, and avoids 404 R2 downgrades", async () => {
    const { env, ctx } = createTestEnv();
    const uploader = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // 1. Orphaned r2Stored:true KV entry whose R2 object is absent (e.g. post-migration bucket)
    const orphanBytes = makeVpkBytes("orphaned-r2-slice");
    const orphanHash = await sha256Hex(orphanBytes);
    await putModIndexRecord(env.MOD_INDEX, {
      sha256: orphanHash,
      source: "r2",
      r2Stored: true,
      downloadUrl: `/v1/slices/${orphanHash}`,
      displayName: "Orphaned Skin",
      heroSlug: "nano",
      byteSize: orphanBytes.byteLength,
      hasVisuals: true,
      hasAudio: false,
      sourceNsfw: false,
      nsfw: false,
      verifiedSfw: false,
      blocked: false,
      flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
      flagReporters: emptyFlagReporters(),
      updatedAt: "2026-12-08T00:00:00.000Z",
    });

    const resolveOrphanBefore = (await (
      await callWorker(
        new Request("https://glamour.test/v1/resolve-hash", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sha256: orphanHash }),
        }),
        env,
        ctx,
      )
    ).json()) as ResolveHashResponse;
    expect(resolveOrphanBefore.found).toBe(false);
    const orphan: HeroModDescriptor = {
      heroSlug: "nano", sliceSha256: orphanHash, source: "r2",
      displayName: "Orphaned Skin", byteSize: orphanBytes.byteLength,
      hasVisuals: true, hasAudio: false, nsfw: false, verifiedSfw: false,
    };
    expect(await enrichHeroModDescriptor(env.MOD_INDEX, orphan, env.MOD_SLICES)).toBeNull();

    // Client self-heals by re-uploading the slice; resolve-hash and GET now succeed.
    const putHeaders = await buildSignedAuthHeaders(
      uploader.privateKey,
      uploader.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      orphanHash,
    );
    const putRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${orphanHash}`, {
        method: "PUT",
        headers: {
          ...putHeaders,
          [SLICE_HEADER_HERO]: "nano",
          [SLICE_HEADER_NAME]: "Orphaned Skin",
        },
        body: orphanBytes,
      }),
      env,
      ctx,
    );
    expect(putRes.status).toBe(201);

    const resolveOrphanAfter = (await (
      await callWorker(
        new Request("https://glamour.test/v1/resolve-hash", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sha256: orphanHash }),
        }),
        env,
        ctx,
      )
    ).json()) as ResolveHashResponse;
    expect(resolveOrphanAfter.found).toBe(true);
    expect((await enrichHeroModDescriptor(env.MOD_INDEX, orphan, env.MOD_SLICES))?.downloadUrl)
      .toBe(`/v1/slices/${orphanHash}`);
    expect(resolveOrphanAfter.entry?.source).toBe("r2");

    const getRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${orphanHash}`, { method: "GET" }),
      env,
      ctx,
    );
    expect(getRes.status).toBe(200);

    // 2. Legacy pre-rename KV record (missing r2Stored field, synthesized as true) missing in R2 -> found: false
    const legacyHash = await sha256Hex("legacy-synclock-record");
    await env.MOD_INDEX.put(
      `sha256:${legacyHash}`,
      JSON.stringify({
        sha256: legacyHash,
        source: "r2",
        byteSize: 4096,
        nsfw: false,
        blocked: false,
        updatedAt: "2026-12-08T00:00:00.000Z",
      }),
    );
    const resolveLegacy = (await (
      await callWorker(
        new Request("https://glamour.test/v1/resolve-hash", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sha256: legacyHash }),
        }),
        env,
        ctx,
      )
    ).json()) as ResolveHashResponse;
    expect(resolveLegacy.found).toBe(false);

    // 3. Blocked orphaned r2Stored:true record still reports found: true + blocked: true
    const blockedOrphanHash = await sha256Hex("blocked-orphan-r2");
    await putModIndexRecord(env.MOD_INDEX, {
      sha256: blockedOrphanHash,
      source: "r2",
      r2Stored: true,
      byteSize: 2048,
      sourceNsfw: false,
      nsfw: false,
      verifiedSfw: false,
      blocked: true,
      flagCounts: { nsfw: 0, broken: 0, cheat: 5 },
      flagReporters: { nsfw: [], broken: [], cheat: ["a", "b", "c", "d", "e"] },
      updatedAt: "2026-12-08T00:00:00.000Z",
    });
    const resolveBlocked = (await (
      await callWorker(
        new Request("https://glamour.test/v1/resolve-hash", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sha256: blockedOrphanHash }),
        }),
        env,
        ctx,
      )
    ).json()) as ResolveHashResponse;
    expect(resolveBlocked.found).toBe(true);
    expect(resolveBlocked.entry?.blocked).toBe(true);

    // 4. Hash-indexed avPending GameBanana record without R2 backing:
    //    - resolve-hash returns found: false so uploaders can self-heal by uploading to R2
    //    - enrichHeroModDescriptor keeps the trusted GB URL (verifiedSfw: false) rather than downgrading to a 404 R2 URL
    const avBytes = makeVpkBytes("gb-av-pending-slice");
    const avHash = await sha256Hex(avBytes);
    await putModIndexRecord(env.MOD_INDEX, {
      sha256: avHash,
      source: "gamebanana",
      gbModId: 912345,
      gbFileId: 1998877,
      downloadUrl: "https://gamebanana.com/dl/1998877",
      displayName: "Pending AV Skin",
      heroSlug: "atlas",
      byteSize: avBytes.byteLength,
      sourceNsfw: false,
      r2Stored: false,
      avPending: true,
      nsfw: false,
      verifiedSfw: false,
      blocked: false,
      flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
      flagReporters: emptyFlagReporters(),
      updatedAt: "2026-12-10T00:00:00.000Z",
    });

    const resolveAvBefore = (await (
      await callWorker(
        new Request("https://glamour.test/v1/resolve-hash", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sha256: avHash }),
        }),
        env,
        ctx,
      )
    ).json()) as ResolveHashResponse;
    expect(resolveAvBefore.found).toBe(false);

    const enrichedUnbacked = await enrichHeroModDescriptor(env.MOD_INDEX, {
      heroSlug: "atlas",
      sliceSha256: avHash,
      source: "gamebanana",
      gbModId: 912345,
      gbFileId: 1998877,
      downloadUrl: "https://evil.example/ignored.zip",
      displayName: "Pending AV Skin",
      byteSize: avBytes.byteLength,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: true,
    });
    expect(enrichedUnbacked?.source).toBe("gamebanana");
    expect(enrichedUnbacked?.downloadUrl).toBe("https://gamebanana.com/dl/1998877");
    expect(enrichedUnbacked?.verifiedSfw).toBe(false);

    // Once uploaded to R2 (r2Stored: true), resolve-hash & enrichHeroModDescriptor serve it from R2 with verifiedSfw: false
    const avPutHeaders = await buildSignedAuthHeaders(
      uploader.privateKey,
      uploader.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      avHash,
    );
    const avPutRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${avHash}`, {
        method: "PUT",
        headers: { ...avPutHeaders, [SLICE_HEADER_HERO]: "atlas" },
        body: avBytes,
      }),
      env,
      ctx,
    );
    expect(avPutRes.status).toBe(201);
    const avPutJson = (await avPutRes.json()) as {
      entry?: { source: string; downloadUrl?: string; verifiedSfw: boolean };
      descriptor?: { source: string; downloadUrl?: string; verifiedSfw: boolean };
    };
    expect(avPutJson.entry?.source).toBe("r2");
    expect(avPutJson.entry?.downloadUrl).toBe(`/v1/slices/${avHash}`);
    expect(avPutJson.entry?.verifiedSfw).toBe(false);
    expect(avPutJson.descriptor?.source).toBe("r2");
    expect(avPutJson.descriptor?.downloadUrl).toBe(`/v1/slices/${avHash}`);
    expect(avPutJson.descriptor?.verifiedSfw).toBe(false);

    const resolveAvAfter = (await (
      await callWorker(
        new Request("https://glamour.test/v1/resolve-hash", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sha256: avHash }),
        }),
        env,
        ctx,
      )
    ).json()) as ResolveHashResponse;
    expect(resolveAvAfter.found).toBe(true);
    expect(resolveAvAfter.entry?.source).toBe("r2");
    expect(resolveAvAfter.entry?.downloadUrl).toBe(`/v1/slices/${avHash}`);
    expect(resolveAvAfter.entry?.verifiedSfw).toBe(false);

    const enrichedBacked = await enrichHeroModDescriptor(
      env.MOD_INDEX,
      {
        heroSlug: "atlas",
        sliceSha256: avHash,
        source: "gamebanana",
        gbModId: 912345,
        gbFileId: 1998877,
        displayName: "Pending AV Skin",
        byteSize: avBytes.byteLength,
        hasVisuals: true,
        hasAudio: false,
        nsfw: false,
        verifiedSfw: true,
      },
      env.MOD_SLICES,
    );
    expect(enrichedBacked?.source).toBe("r2");
    expect(enrichedBacked?.downloadUrl).toBe(`/v1/slices/${avHash}`);
    expect(enrichedBacked?.verifiedSfw).toBe(false);

    // 5. Orphaned avPending + r2Stored:true record whose R2 object was deleted:
    //    enrichHeroModDescriptor with R2 checks MOD_SLICES.head() and falls back to the verified GB URL
    //    (verifiedSfw: false) instead of emitting a 404 R2 URL.
    await env.MOD_SLICES.delete(`slices/${avHash}`);
    const enrichedOrphanAv = await enrichHeroModDescriptor(
      env.MOD_INDEX,
      {
        heroSlug: "atlas",
        sliceSha256: avHash,
        source: "gamebanana",
        gbModId: 912345,
        gbFileId: 1998877,
        displayName: "Pending AV Skin",
        byteSize: avBytes.byteLength,
        hasVisuals: true,
        hasAudio: false,
        nsfw: false,
        verifiedSfw: true,
      },
      env.MOD_SLICES,
    );
    expect(enrichedOrphanAv?.source).toBe("gamebanana");
    expect(enrichedOrphanAv?.downloadUrl).toBe("https://gamebanana.com/dl/1998877");
    expect(enrichedOrphanAv?.verifiedSfw).toBe(false);
  });
});

// ---------------------------------------------------------------------------
// 7. Decoupled AudioLayer & Community reportCount Tests
// ---------------------------------------------------------------------------

describe("Decoupled AudioLayer & Community reportCount", () => {
  it("enriches decoupled GameBanana SFW skin + custom R2 audioLayer independently through MatchRoom join -> room_state", async () => {
    const { env, ctx } = createTestEnv();
    const uploader = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);
    const matchId = "match-decoupled-audio-1";

    // 1. Upload custom R2 audio slice
    const audioBytes = makeVpkBytes("custom-abrams-voice-pack-v1");
    const audioSha = await sha256Hex(audioBytes);
    const putHeaders = await buildSignedAuthHeaders(
      uploader.privateKey,
      uploader.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      audioSha,
    );
    const putRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${audioSha}`, {
        method: "PUT",
        headers: {
          ...putHeaders,
          [SLICE_HEADER_HERO]: "atlas",
          [SLICE_HEADER_NAME]: "Custom Voice Pack",
          [SLICE_HEADER_HAS_VISUALS]: "false",
          [SLICE_HEADER_HAS_AUDIO]: "true",
          [SLICE_HEADER_NSFW]: "false",
        },
        body: audioBytes,
      }),
      env,
      ctx,
    );
    expect(putRes.status).toBe(201);

    // 2. Upload a second custom R2 audio slice flagged NSFW to ensure audioLayer.nsfw does NOT pollute primary GB skin
    const nsfwAudioBytes = makeVpkBytes("nsfw-haze-voice-pack");
    const nsfwAudioSha = await sha256Hex(nsfwAudioBytes);
    const nsfwPutHeaders = await buildSignedAuthHeaders(
      uploader.privateKey,
      uploader.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      nsfwAudioSha,
    );
    expect(
      (
        await callWorker(
          new Request(`https://glamour.test/v1/slices/${nsfwAudioSha}`, {
            method: "PUT",
            headers: {
              ...nsfwPutHeaders,
              [SLICE_HEADER_HERO]: "haze",
              [SLICE_HEADER_NAME]: "Spicy Voice Pack",
              [SLICE_HEADER_HAS_VISUALS]: "false",
              [SLICE_HEADER_HAS_AUDIO]: "true",
              [SLICE_HEADER_NSFW]: "true",
            },
            body: nsfwAudioBytes,
          }),
          env,
          ctx,
        )
      ).status,
    ).toBe(201);

    // 3. Seed verified SFW GameBanana primary skins and a verified SFW GameBanana audio mod
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 610001,
      displayName: "Cyber Abrams Skin",
      nsfw: false,
      hasContentRatings: false,
      files: [
        {
          gbFileId: 2100001,
          fileName: "cyber_abrams.zip",
          downloadUrl: "https://gamebanana.com/dl/2100001",
          byteSize: 8192,
        },
      ],
      updatedAt: "2026-12-11T00:00:00.000Z",
    });
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 610002,
      displayName: "Shadow Haze Skin",
      nsfw: false,
      hasContentRatings: false,
      files: [
        {
          gbFileId: 2100002,
          fileName: "shadow_haze.zip",
          downloadUrl: "https://gamebanana.com/dl/2100002",
          byteSize: 6144,
        },
      ],
      updatedAt: "2026-12-11T00:00:00.000Z",
    });
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 610003,
      displayName: "Official Synth SFX",
      nsfw: false,
      hasContentRatings: false,
      files: [
        {
          gbFileId: 2100003,
          fileName: "synth_sfx.zip",
          downloadUrl: "https://gamebanana.com/dl/2100003",
          byteSize: 4096,
        },
      ],
      updatedAt: "2026-12-11T00:00:00.000Z",
    });

    const atlasSkinSha = await sha256Hex("gb-cyber-abrams-skin");
    const hazeSkinSha = await sha256Hex("gb-shadow-haze-skin");
    const gbAudioSha = await sha256Hex("gb-synth-sfx-audio");

    const ws1 = await connectToMatchRoom(env, ctx, matchId);
    const ws2 = await connectToMatchRoom(env, ctx, matchId);

    const kp1 = await joinPeer(ws1, matchId, ["atlas", "haze", "nano"], {
      atlas: {
        heroSlug: "atlas",
        sliceSha256: atlasSkinSha,
        source: "gamebanana",
        gbModId: 610001,
        gbFileId: 2100001,
        downloadUrl: "https://gamebanana.com/dl/2100001",
        displayName: "Cyber Abrams Skin",
        byteSize: 8192,
        hasVisuals: true,
        hasAudio: true,
        nsfw: false,
        verifiedSfw: false, // Server should promote to true for verified SFW GB skin
        reportCount: 99, // Client-forged reportCount MUST be overwritten by server authority
        audioLayer: {
          sliceSha256: audioSha,
          source: "r2",
          downloadUrl: `https://glamour.test/v1/slices/${audioSha}`,
          displayName: "<b>Custom Voice Pack</b>",
          byteSize: 1234, // Server overrides with authoritative R2/index byteSize
          nsfw: false,
          verifiedSfw: true, // Client spoof MUST be forced false for R2 audioLayer
          reportCount: 77, // Client-forged reportCount MUST be overwritten
        },
      },
      haze: {
        heroSlug: "haze",
        sliceSha256: hazeSkinSha,
        source: "gamebanana",
        gbModId: 610002,
        gbFileId: 2100002,
        downloadUrl: "https://gamebanana.com/dl/2100002",
        displayName: "Shadow Haze Skin",
        byteSize: 6144,
        hasVisuals: true,
        hasAudio: true,
        nsfw: false,
        verifiedSfw: true,
        audioLayer: {
          sliceSha256: nsfwAudioSha,
          source: "r2",
          displayName: "Spicy Voice Pack",
          byteSize: nsfwAudioBytes.byteLength,
          nsfw: false, // Server overrides to true from MOD_INDEX
          verifiedSfw: true, // Server forces false
        },
      },
      nano: {
        heroSlug: "nano",
        sliceSha256: atlasSkinSha,
        source: "gamebanana",
        gbModId: 610001,
        gbFileId: 2100001,
        displayName: "Cyber Skin + GB Audio",
        byteSize: 8192,
        hasVisuals: true,
        hasAudio: true,
        nsfw: false,
        verifiedSfw: false,
        audioLayer: {
          sliceSha256: gbAudioSha,
          source: "gamebanana",
          gbModId: 610003,
          gbFileId: 2100003,
          downloadUrl: "https://files.gamebanana.com/mods/wrong_url_should_be_overwritten.zip",
          displayName: "Official Synth SFX",
          byteSize: 4096,
          nsfw: false,
          verifiedSfw: false,
        },
      },
    });

    await joinPeer(ws2, matchId, ["inferno"], {});

    const roomState = ws2.lastMessage() as RoomStateMessage;
    expect(roomState.type).toBe("room_state");
    const peer1 = roomState.peers.find((p) => p.deviceId === kp1.deviceId)!;
    expect(peer1).toBeDefined();

    // Primary GameBanana skin remains source="gamebanana" + verifiedSfw=true, unpolluted by R2 audioLayer
    const atlas = peer1.mods.atlas!;
    expect(atlas.source).toBe("gamebanana");
    expect(atlas.verifiedSfw).toBe(true);
    expect(atlas.nsfw).toBe(false);
    expect(atlas.gbModId).toBe(610001);
    expect(atlas.gbFileId).toBe(2100001);
    expect(atlas.downloadUrl).toBe("https://gamebanana.com/dl/2100001");
    expect(atlas.hasVisuals).toBe(true);
    expect(atlas.hasAudio).toBe(true);
    expect(atlas.reportCount).toBe(0);

    // Custom R2 audioLayer carries independent R2 source, verifiedSfw=false, sanitized name, and reportCount=0
    expect(atlas.audioLayer).toEqual({
      sliceSha256: audioSha,
      source: "r2",
      downloadUrl: `/v1/slices/${audioSha}`,
      displayName: "bCustom Voice Pack/b",
      byteSize: audioBytes.byteLength,
      nsfw: false,
      verifiedSfw: false,
      reportCount: 0,
    });

    // NSFW R2 audioLayer flips audioLayer.nsfw=true without polluting primary SFW GB skin
    const haze = peer1.mods.haze!;
    expect(haze.source).toBe("gamebanana");
    expect(haze.verifiedSfw).toBe(true);
    expect(haze.nsfw).toBe(false);
    expect(haze.reportCount).toBe(0);
    expect(haze.audioLayer?.source).toBe("r2");
    expect(haze.audioLayer?.nsfw).toBe(true);
    expect(haze.audioLayer?.verifiedSfw).toBe(false);
    expect(haze.audioLayer?.reportCount).toBe(0);

    // Verified GameBanana audioLayer gets canonical GB URL + verifiedSfw=true
    const nano = peer1.mods.nano!;
    expect(nano.source).toBe("gamebanana");
    expect(nano.verifiedSfw).toBe(true);
    expect(nano.audioLayer?.source).toBe("gamebanana");
    expect(nano.audioLayer?.gbModId).toBe(610003);
    expect(nano.audioLayer?.gbFileId).toBe(2100003);
    expect(nano.audioLayer?.downloadUrl).toBe("https://gamebanana.com/dl/2100003");
    expect(nano.audioLayer?.verifiedSfw).toBe(true);
    expect(nano.audioLayer?.reportCount).toBe(0);
  });

  it("drops blocked, spoofed, missing-R2, and malformed audioLayers cleanly while preserving the valid GameBanana primary skin", async () => {
    const { env, ctx } = createTestEnv();
    const uploader = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);
    const matchId = "match-drop-bad-audio";

    // Seed verified SFW GameBanana primary skin
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 620001,
      displayName: "Clean Primary Skin",
      nsfw: false,
      hasContentRatings: false,
      files: [
        {
          gbFileId: 2200001,
          fileName: "clean_primary.zip",
          downloadUrl: "https://gamebanana.com/dl/2200001",
          byteSize: 8192,
        },
      ],
      updatedAt: "2026-12-11T00:00:00.000Z",
    });

    // Seed a blocked audio slice in MOD_INDEX
    const blockedAudioSha = await sha256Hex("blocked-cheat-audio-layer");
    await putModIndexRecord(env.MOD_INDEX, {
      sha256: blockedAudioSha,
      source: "r2",
      r2Stored: true,
      byteSize: 2048,
      sourceNsfw: false,
      nsfw: false,
      verifiedSfw: false,
      blocked: true,
      flagCounts: { nsfw: 0, broken: 0, cheat: 5 },
      flagReporters: { nsfw: [], broken: [], cheat: ["c1", "c2", "c3", "c4", "c5"] },
      updatedAt: "2026-12-11T00:00:00.000Z",
    });

    // Upload an R2 fallback audio slice for testing spoofed GB claim WITH R2 fallback
    const fallbackAudioBytes = makeVpkBytes("spoofed-gb-with-r2-fallback-audio");
    const fallbackAudioSha = await sha256Hex(fallbackAudioBytes);
    const putHeaders = await buildSignedAuthHeaders(
      uploader.privateKey,
      uploader.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      fallbackAudioSha,
    );
    expect(
      (
        await callWorker(
          new Request(`https://glamour.test/v1/slices/${fallbackAudioSha}`, {
            method: "PUT",
            headers: {
              ...putHeaders,
              [SLICE_HEADER_HERO]: "inferno",
              [SLICE_HEADER_NAME]: "Fallback Audio",
              [SLICE_HEADER_HAS_VISUALS]: "false",
              [SLICE_HEADER_HAS_AUDIO]: "true",
            },
            body: fallbackAudioBytes,
          }),
          env,
          ctx,
        )
      ).status,
    ).toBe(201);

    // Seed an avPending GB audio record (unbacked initially, then uploaded to R2)
    const avAudioBytes = makeVpkBytes("gb-av-pending-audio");
    const avAudioSha = await sha256Hex(avAudioBytes);
    await putModIndexRecord(env.MOD_INDEX, {
      sha256: avAudioSha,
      source: "gamebanana",
      gbModId: 620099,
      gbFileId: 2200099,
      downloadUrl: "https://gamebanana.com/dl/2200099",
      displayName: "Pending AV Audio",
      byteSize: avAudioBytes.byteLength,
      sourceNsfw: false,
      r2Stored: false,
      avPending: true,
      nsfw: false,
      verifiedSfw: false,
      blocked: false,
      flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
      flagReporters: emptyFlagReporters(),
      updatedAt: "2026-12-11T00:00:00.000Z",
    });

    const primarySha = await sha256Hex("clean-primary-gb-skin");
    const spoofedAudioNoR2Sha = await sha256Hex("spoofed-gb-audio-no-r2");
    const unuploadedR2AudioSha = await sha256Hex("unuploaded-r2-audio");

    const ws = await connectToMatchRoom(env, ctx, matchId);
    const kp = await generateDeviceKeypair();
    const matchHash = await sha256Hex(matchId);
    const sig = await signAuthMessage(kp.privateKey, now, AUTH_ACTIONS.MATCH_JOIN, matchHash);

    // Send raw JSON join containing valid primary skins paired with every invalid/blocked audioLayer variant
    await ws.sendAndWait(
      JSON.stringify({
        type: "join",
        deviceId: kp.deviceId,
        pubKeyHex: kp.pubKeyHex,
        ts: now,
        sig,
        rosterHeroes: ["atlas", "haze", "nano", "inferno", "warden", "lash"],
        mods: {
          // 1. Blocked audioLayer -> dropped, primary GB skin intact, hasAudio cleared to false
          atlas: {
            heroSlug: "atlas",
            sliceSha256: primarySha,
            source: "gamebanana",
            gbModId: 620001,
            gbFileId: 2200001,
            displayName: "Clean Primary Skin",
            byteSize: 8192,
            hasVisuals: true,
            hasAudio: true,
            nsfw: false,
            verifiedSfw: true,
            audioLayer: {
              sliceSha256: blockedAudioSha,
              source: "r2",
              displayName: "Blocked Cheat Audio",
              byteSize: 2048,
              nsfw: false,
              verifiedSfw: false,
            },
          },
          // 2. Spoofed GB audioLayer with no R2 fallback -> dropped, primary GB skin intact
          haze: {
            heroSlug: "haze",
            sliceSha256: primarySha,
            source: "gamebanana",
            gbModId: 620001,
            gbFileId: 2200001,
            displayName: "Clean Primary Skin",
            byteSize: 8192,
            hasVisuals: true,
            hasAudio: true,
            nsfw: false,
            verifiedSfw: true,
            audioLayer: {
              sliceSha256: spoofedAudioNoR2Sha,
              source: "gamebanana",
              gbModId: 999999,
              gbFileId: 888888,
              downloadUrl: "https://gamebanana.com/dl/888888",
              displayName: "Spoofed GB Audio",
              byteSize: 2048,
              nsfw: false,
              verifiedSfw: true,
            },
          },
          // 3. Un-uploaded R2 audioLayer (missing from MOD_SLICES) -> dropped, primary GB skin intact
          nano: {
            heroSlug: "nano",
            sliceSha256: primarySha,
            source: "gamebanana",
            gbModId: 620001,
            gbFileId: 2200001,
            displayName: "Clean Primary Skin",
            byteSize: 8192,
            hasVisuals: true,
            hasAudio: true,
            nsfw: false,
            verifiedSfw: true,
            audioLayer: {
              sliceSha256: unuploadedR2AudioSha,
              source: "r2",
              displayName: "Never Uploaded Audio",
              byteSize: 4096,
              nsfw: false,
              verifiedSfw: false,
            },
          },
          // 4. Spoofed GB audioLayer WITH valid R2 fallback -> downgraded to R2 (verifiedSfw=false), primary GB stays verifiedSfw=true
          inferno: {
            heroSlug: "inferno",
            sliceSha256: primarySha,
            source: "gamebanana",
            gbModId: 620001,
            gbFileId: 2200001,
            displayName: "Clean Primary Skin",
            byteSize: 8192,
            hasVisuals: true,
            hasAudio: true,
            nsfw: false,
            verifiedSfw: true,
            audioLayer: {
              sliceSha256: fallbackAudioSha,
              source: "gamebanana",
              gbModId: 999999,
              gbFileId: 888888,
              downloadUrl: "https://gamebanana.com/dl/888888",
              displayName: "Spoofed GB But In R2",
              byteSize: fallbackAudioBytes.byteLength,
              nsfw: false,
              verifiedSfw: true,
            },
          },
          // 5. Malformed audioLayer (bad sha256 + byteSize: 0 + evil URL) -> stripped cleanly, primary GB skin intact
          warden: {
            heroSlug: "warden",
            sliceSha256: primarySha,
            source: "gamebanana",
            gbModId: 620001,
            gbFileId: 2200001,
            displayName: "Clean Primary Skin",
            byteSize: 8192,
            hasVisuals: true,
            hasAudio: true,
            nsfw: false,
            verifiedSfw: true,
            audioLayer: {
              sliceSha256: "not-a-valid-sha256",
              source: "gamebanana",
              downloadUrl: "https://evil.example/payload.zip",
              displayName: "Malformed Audio",
              byteSize: 0,
              nsfw: false,
              verifiedSfw: true,
            },
          },
          // 6. avPending GB audioLayer (unbacked in R2) -> keeps verified GB URL with verifiedSfw=false
          lash: {
            heroSlug: "lash",
            sliceSha256: primarySha,
            source: "gamebanana",
            gbModId: 620001,
            gbFileId: 2200001,
            displayName: "Clean Primary Skin",
            byteSize: 8192,
            hasVisuals: true,
            hasAudio: true,
            nsfw: false,
            verifiedSfw: true,
            audioLayer: {
              sliceSha256: avAudioSha,
              source: "gamebanana",
              gbModId: 620099,
              gbFileId: 2200099,
              downloadUrl: "https://gamebanana.com/dl/2200099",
              displayName: "Pending AV Audio",
              byteSize: avAudioBytes.byteLength,
              nsfw: false,
              verifiedSfw: true,
            },
          },
        },
      }),
    );

    const state = ws.lastMessage() as RoomStateMessage;
    expect(state.type).toBe("room_state");
    const peer = state.peers.find((p) => p.deviceId === kp.deviceId)!;
    expect(peer).toBeDefined();

    // Cases 1, 2, 3, 5: audioLayer dropped, primary GB skin fully preserved!
    for (const hero of ["atlas", "haze", "nano", "warden"] as const) {
      expect(peer.mods[hero]?.source).toBe("gamebanana");
      expect(peer.mods[hero]?.verifiedSfw).toBe(true);
      expect(peer.mods[hero]?.downloadUrl).toBe("https://gamebanana.com/dl/2200001");
      expect(peer.mods[hero]?.hasVisuals).toBe(true);
      expect(peer.mods[hero]?.hasAudio).toBe(false);
      expect(peer.mods[hero]?.audioLayer).toBeUndefined();
      expect(peer.mods[hero]?.reportCount).toBe(0);
    }

    // Case 4: spoofed GB audioLayer with R2 fallback downgraded to R2, primary stays GB verifiedSfw=true
    expect(peer.mods.inferno?.source).toBe("gamebanana");
    expect(peer.mods.inferno?.verifiedSfw).toBe(true);
    expect(peer.mods.inferno?.audioLayer?.source).toBe("r2");
    expect(peer.mods.inferno?.audioLayer?.verifiedSfw).toBe(false);
    expect(peer.mods.inferno?.audioLayer?.downloadUrl).toBe(`/v1/slices/${fallbackAudioSha}`);
    expect(peer.mods.inferno?.audioLayer?.gbModId).toBeUndefined();
    expect(peer.mods.inferno?.audioLayer?.gbFileId).toBeUndefined();

    // Case 6: avPending GB audioLayer without R2 keeps GB URL with verifiedSfw=false; once in R2, serves from R2
    expect(peer.mods.lash?.source).toBe("gamebanana");
    expect(peer.mods.lash?.verifiedSfw).toBe(true);
    expect(peer.mods.lash?.audioLayer?.source).toBe("gamebanana");
    expect(peer.mods.lash?.audioLayer?.downloadUrl).toBe("https://gamebanana.com/dl/2200099");
    expect(peer.mods.lash?.audioLayer?.verifiedSfw).toBe(false);

    // Upload avPending audio to R2 and verify enrichHeroModDescriptor switches audioLayer to R2 (verifiedSfw=false)
    await env.MOD_SLICES.put(`slices/${avAudioSha}`, avAudioBytes);
    const enrichedWithR2 = await enrichHeroModDescriptor(
      env.MOD_INDEX,
      {
        heroSlug: "lash",
        sliceSha256: primarySha,
        source: "gamebanana",
        gbModId: 620001,
        gbFileId: 2200001,
        displayName: "Clean Primary Skin",
        byteSize: 8192,
        hasVisuals: true,
        hasAudio: true,
        nsfw: false,
        verifiedSfw: true,
        audioLayer: {
          sliceSha256: avAudioSha,
          source: "gamebanana",
          gbModId: 620099,
          gbFileId: 2200099,
          displayName: "Pending AV Audio",
          byteSize: avAudioBytes.byteLength,
          nsfw: false,
          verifiedSfw: true,
        },
      },
      env.MOD_SLICES,
    );
    expect(enrichedWithR2?.source).toBe("gamebanana");
    expect(enrichedWithR2?.verifiedSfw).toBe(true);
    expect(enrichedWithR2?.audioLayer?.source).toBe("r2");
    expect(enrichedWithR2?.audioLayer?.downloadUrl).toBe(`/v1/slices/${avAudioSha}`);
    expect(enrichedWithR2?.audioLayer?.verifiedSfw).toBe(false);

    // Direct parser strict validation unit checks for malformed audioLayer inputs
    const validAudio: AudioLayerDescriptor = {
      sliceSha256: fallbackAudioSha,
      source: "r2",
      downloadUrl: `/v1/slices/${fallbackAudioSha}`,
      displayName: "Valid Audio",
      byteSize: 1024,
      nsfw: false,
      verifiedSfw: false,
    };
    expect(parseAudioLayerDescriptor(validAudio)).not.toBeNull();
    expect(parseAudioLayerDescriptor(null)).toBeNull();
    expect(parseAudioLayerDescriptor("not-an-object")).toBeNull();
    expect(parseAudioLayerDescriptor([])).toBeNull();
    expect(parseAudioLayerDescriptor({ ...validAudio, sliceSha256: "short" })).toBeNull();
    expect(parseAudioLayerDescriptor({ ...validAudio, source: "http" })).toBeNull();
    expect(parseAudioLayerDescriptor({ ...validAudio, byteSize: 0 })).toBeNull();
    expect(parseAudioLayerDescriptor({ ...validAudio, byteSize: -1 })).toBeNull();
    expect(parseAudioLayerDescriptor({ ...validAudio, byteSize: MAX_SLICE_BYTES + 1 })).toBeNull();
    expect(parseAudioLayerDescriptor({ ...validAudio, displayName: "   " })).toBeNull();
    expect(parseAudioLayerDescriptor({ ...validAudio, gbModId: 0 })).toBeNull();
    expect(parseAudioLayerDescriptor({ ...validAudio, gbFileId: -5 })).toBeNull();
    expect(
      parseAudioLayerDescriptor({ ...validAudio, downloadUrl: "https://evil.example/a.zip" }),
    ).toBeNull();
    expect(
      parseAudioLayerDescriptor({ ...validAudio, downloadUrl: "javascript:alert(1)" }),
    ).toBeNull();
    expect(
      parseAudioLayerDescriptor({
        ...validAudio,
        downloadUrl: `/v1/slices/${primarySha}`, // hash mismatch
      }),
    ).toBeNull();
    expect(
      isAllowedSliceDownloadUrl(`http://127.0.0.1:8787/v1/slices/${fallbackAudioSha}`, fallbackAudioSha),
    ).toBe(true);
    expect(
      isAllowedSliceDownloadUrl("https://files.gamebanana.com/mods/../secret.zip"),
    ).toBe(false);

    // parseHeroModDescriptor strips malformed audioLayer without rejecting the valid primary descriptor
    const parsedWithBadAudio = parseHeroModDescriptor({
      heroSlug: "atlas",
      sliceSha256: primarySha,
      source: "gamebanana",
      gbModId: 620001,
      gbFileId: 2200001,
      displayName: "Clean Primary Skin",
      byteSize: 8192,
      hasVisuals: true,
      hasAudio: true,
      nsfw: false,
      verifiedSfw: true,
      audioLayer: { ...validAudio, byteSize: MAX_SLICE_BYTES + 1 },
    });
    expect(parsedWithBadAudio).not.toBeNull();
    expect(parsedWithBadAudio?.audioLayer).toBeUndefined();
    expect(parsedWithBadAudio?.hasAudio).toBe(false);
  });

  it("maintains 100% backwards compatibility for legacy v0.2.9 HeroModDescriptor payloads without audioLayer or reportCount", async () => {
    const { env, ctx } = createTestEnv();
    const matchId = "match-legacy-v029";
    const now = Math.floor(Date.now() / 1000);

    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 630001,
      displayName: "Legacy GB Skin",
      nsfw: false,
      hasContentRatings: false,
      files: [
        {
          gbFileId: 2300001,
          fileName: "legacy_gb.zip",
          downloadUrl: "https://gamebanana.com/dl/2300001",
          byteSize: 4096,
        },
      ],
      updatedAt: "2026-12-11T00:00:00.000Z",
    });

    const gbSha = await sha256Hex("legacy-v029-gb-skin");
    const r2Sha = await sha256Hex("legacy-v029-r2-skin");

    const ws = await connectToMatchRoom(env, ctx, matchId);
    const kp = await generateDeviceKeypair();
    const matchHash = await sha256Hex(matchId);
    const sig = await signAuthMessage(kp.privateKey, now, AUTH_ACTIONS.MATCH_JOIN, matchHash);

    // Raw v0.2.9 wire JSON with no audioLayer and no reportCount fields
    await ws.sendAndWait(
      JSON.stringify({
        type: "join",
        deviceId: kp.deviceId,
        pubKeyHex: kp.pubKeyHex,
        ts: now,
        sig,
        rosterHeroes: ["atlas", "haze"],
        mods: {
          atlas: {
            heroSlug: "atlas",
            sliceSha256: gbSha,
            source: "gamebanana",
            gbModId: 630001,
            gbFileId: 2300001,
            downloadUrl: "https://gamebanana.com/dl/2300001",
            displayName: "Legacy GB Skin",
            byteSize: 4096,
            hasVisuals: true,
            hasAudio: false,
            nsfw: false,
            verifiedSfw: true,
          },
          haze: {
            heroSlug: "haze",
            sliceSha256: r2Sha,
            source: "r2",
            displayName: "Legacy R2 Skin",
            byteSize: 2048,
            hasVisuals: true,
            hasAudio: true,
            nsfw: false,
            verifiedSfw: false,
          },
        },
      }),
    );

    const state = ws.lastMessage() as RoomStateMessage;
    expect(state.type).toBe("room_state");
    const peer = state.peers.find((p) => p.deviceId === kp.deviceId)!;
    expect(peer).toBeDefined();

    expect(peer.mods.atlas).toEqual({
      heroSlug: "atlas",
      sliceSha256: gbSha,
      source: "gamebanana",
      gbModId: 630001,
      gbFileId: 2300001,
      downloadUrl: "https://gamebanana.com/dl/2300001",
      displayName: "Legacy GB Skin",
      byteSize: 4096,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: true,
      reportCount: 0,
    });
    expect(peer.mods.atlas?.audioLayer).toBeUndefined();

    expect(peer.mods.haze).toEqual({
      heroSlug: "haze",
      sliceSha256: r2Sha,
      source: "r2",
      downloadUrl: `/v1/slices/${r2Sha}`,
      displayName: "Legacy R2 Skin",
      byteSize: 2048,
      hasVisuals: true,
      hasAudio: true,
      nsfw: false,
      verifiedSfw: false,
      reportCount: 0,
    });
    expect(peer.mods.haze?.audioLayer).toBeUndefined();
  });

  it("populates reportCount accurately from server flagCounts after /v1/flag calls on both primary skins and audioLayers", async () => {
    const { env, ctx } = createTestEnv();
    const uploader = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // Seed verified SFW GameBanana primary skin
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 640001,
      displayName: "Reported GB Skin",
      nsfw: false,
      hasContentRatings: false,
      files: [
        {
          gbFileId: 2400001,
          fileName: "reported_gb.zip",
          downloadUrl: "https://gamebanana.com/dl/2400001",
          byteSize: 8192,
        },
      ],
      updatedAt: "2026-12-11T00:00:00.000Z",
    });
    const gbSkinSha = await sha256Hex("reported-gb-skin-slice");

    // Upload custom R2 audioLayer
    const audioBytes = makeVpkBytes("reported-r2-audio-layer");
    const audioSha = await sha256Hex(audioBytes);
    const putHeaders = await buildSignedAuthHeaders(
      uploader.privateKey,
      uploader.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      audioSha,
    );
    expect(
      (
        await callWorker(
          new Request(`https://glamour.test/v1/slices/${audioSha}`, {
            method: "PUT",
            headers: {
              ...putHeaders,
              [SLICE_HEADER_HERO]: "atlas",
              [SLICE_HEADER_NAME]: "Reported Audio",
              [SLICE_HEADER_HAS_VISUALS]: "false",
              [SLICE_HEADER_HAS_AUDIO]: "true",
            },
            body: audioBytes,
          }),
          env,
          ctx,
        )
      ).status,
    ).toBe(201);

    const submitFlag = async (
      reporter: Awaited<ReturnType<typeof generateDeviceKeypair>>,
      ip: string,
      payload: { sha256: string; reason: "nsfw" | "broken" | "cheat"; gbModId?: number },
    ): Promise<FlagResponse> => {
      const body = JSON.stringify(payload);
      const headers = await buildSignedAuthHeaders(
        reporter.privateKey,
        reporter.pubKeyHex,
        now,
        AUTH_ACTIONS.FLAG,
        await sha256Hex(body),
      );
      const res = await callWorker(
        new Request("https://glamour.test/v1/flag", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "CF-Connecting-IP": ip,
            ...headers,
          },
          body,
        }),
        env,
        ctx,
      );
      expect(res.status).toBe(200);
      return (await res.json()) as FlagResponse;
    };

    const r1 = await generateDeviceKeypair();
    const r2 = await generateDeviceKeypair();
    const r3 = await generateDeviceKeypair();
    const r4 = await generateDeviceKeypair();
    const r5 = await generateDeviceKeypair();

    // Flag primary GB skin via gbModId fallback: 1 broken + 1 nsfw + 1 duplicate broken (ignored) => reportCount = 2
    expect((await submitFlag(r1, "198.51.100.1", { sha256: gbSkinSha, reason: "broken", gbModId: 640001 })).accepted).toBe(true);
    expect((await submitFlag(r1, "198.51.100.1", { sha256: gbSkinSha, reason: "broken", gbModId: 640001 })).accepted).toBe(false);
    expect((await submitFlag(r2, "203.0.113.1", { sha256: gbSkinSha, reason: "nsfw", gbModId: 640001 })).accepted).toBe(true);

    // Flag custom R2 audioLayer: 1 broken + 1 nsfw + 1 cheat => reportCount = 3 (below thresholds)
    expect((await submitFlag(r1, "198.51.100.1", { sha256: audioSha, reason: "broken" })).accepted).toBe(true);
    expect((await submitFlag(r2, "203.0.113.1", { sha256: audioSha, reason: "nsfw" })).accepted).toBe(true);
    expect((await submitFlag(r3, "192.0.2.1", { sha256: audioSha, reason: "cheat" })).accepted).toBe(true);

    const buildMod = (): HeroModDescriptor => ({
      heroSlug: "atlas",
      sliceSha256: gbSkinSha,
      source: "gamebanana",
      gbModId: 640001,
      gbFileId: 2400001,
      downloadUrl: "https://gamebanana.com/dl/2400001",
      displayName: "Reported GB Skin",
      byteSize: 8192,
      hasVisuals: true,
      hasAudio: true,
      nsfw: false,
      verifiedSfw: true,
      audioLayer: {
        sliceSha256: audioSha,
        source: "r2",
        displayName: "Reported Audio",
        byteSize: audioBytes.byteLength,
        nsfw: false,
        verifiedSfw: false,
      },
    });

    // Join MatchRoom and verify exact reportCounts on both primary skin (2) and audioLayer (3)
    const ws1 = await connectToMatchRoom(env, ctx, "match-report-counts-1");
    await joinPeer(ws1, "match-report-counts-1", ["atlas"], { atlas: buildMod() });
    const state1 = ws1.lastMessage() as RoomStateMessage;
    expect(state1.peers[0]?.mods.atlas?.source).toBe("gamebanana");
    expect(state1.peers[0]?.mods.atlas?.verifiedSfw).toBe(true);
    expect(state1.peers[0]?.mods.atlas?.nsfw).toBe(false);
    expect(state1.peers[0]?.mods.atlas?.reportCount).toBe(2);
    expect(state1.peers[0]?.mods.atlas?.audioLayer?.source).toBe("r2");
    expect(state1.peers[0]?.mods.atlas?.audioLayer?.nsfw).toBe(false);
    expect(state1.peers[0]?.mods.atlas?.audioLayer?.reportCount).toBe(3);

    // Push audioLayer over NSFW threshold (3 nsfw + 1 broken + 1 cheat = 5 reports)
    expect((await submitFlag(r3, "192.0.2.1", { sha256: audioSha, reason: "nsfw" })).accepted).toBe(true);
    expect((await submitFlag(r4, "198.18.1.1", { sha256: audioSha, reason: "nsfw" })).accepted).toBe(true);

    const ws2 = await connectToMatchRoom(env, ctx, "match-report-counts-2");
    await joinPeer(ws2, "match-report-counts-2", ["atlas"], { atlas: buildMod() });
    const state2 = ws2.lastMessage() as RoomStateMessage;
    expect(state2.peers[0]?.mods.atlas?.nsfw).toBe(false);
    expect(state2.peers[0]?.mods.atlas?.verifiedSfw).toBe(true);
    expect(state2.peers[0]?.mods.atlas?.reportCount).toBe(2);
    expect(state2.peers[0]?.mods.atlas?.audioLayer?.nsfw).toBe(true);
    expect(state2.peers[0]?.mods.atlas?.audioLayer?.verifiedSfw).toBe(false);
    expect(state2.peers[0]?.mods.atlas?.audioLayer?.reportCount).toBe(5);

    // Push audioLayer over cheat block threshold (5 cheat reports) -> ONLY audioLayer dropped, primary GB skin stays intact!
    expect((await submitFlag(r1, "198.51.100.1", { sha256: audioSha, reason: "cheat" })).accepted).toBe(true);
    expect((await submitFlag(r2, "203.0.113.1", { sha256: audioSha, reason: "cheat" })).accepted).toBe(true);
    expect((await submitFlag(r4, "198.18.1.1", { sha256: audioSha, reason: "cheat" })).accepted).toBe(true);
    const fifthCheat = await submitFlag(r5, "198.18.2.1", { sha256: audioSha, reason: "cheat" });
    expect(fifthCheat.accepted).toBe(true);
    expect(fifthCheat.blocked).toBe(true);

    const ws3 = await connectToMatchRoom(env, ctx, "match-report-counts-3");
    await joinPeer(ws3, "match-report-counts-3", ["atlas"], { atlas: buildMod() });
    const state3 = ws3.lastMessage() as RoomStateMessage;
    expect(state3.peers[0]?.mods.atlas?.source).toBe("gamebanana");
    expect(state3.peers[0]?.mods.atlas?.verifiedSfw).toBe(true);
    expect(state3.peers[0]?.mods.atlas?.reportCount).toBe(2);
    expect(state3.peers[0]?.mods.atlas?.hasAudio).toBe(false);
    expect(state3.peers[0]?.mods.atlas?.audioLayer).toBeUndefined();
  });

  it("blocks verifiedSfw forgery via /v1/flag gbModId fallback before R2 upload and accepts null optional descriptor fields", async () => {
    const { env, ctx } = createTestEnv();
    const attacker = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // Seed a legitimate clean SFW GameBanana mod.
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 650001,
      displayName: "Legit Clean GB Skin",
      nsfw: false,
      hasContentRatings: false,
      blocked: false,
      files: [
        {
          gbFileId: 2500001,
          fileName: "legit.zip",
          downloadUrl: "https://gamebanana.com/dl/2500001",
          byteSize: 4096,
          avPending: false,
          unsafe: false,
        },
      ],
      updatedAt: new Date(now * 1000).toISOString(),
    });

    // Attacker pre-flags their own unuploaded custom slice hash with the clean gbModId.
    const customBytes = makeVpkBytes("attacker-unverified-r2-slice");
    const customSha = await sha256Hex(customBytes);
    const flagBody = JSON.stringify({ sha256: customSha, reason: "broken", gbModId: 650001 });
    const flagHeaders = await buildSignedAuthHeaders(
      attacker.privateKey,
      attacker.pubKeyHex,
      now,
      AUTH_ACTIONS.FLAG,
      await sha256Hex(flagBody),
    );
    const flagRes = await callWorker(
      new Request("https://glamour.test/v1/flag", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "CF-Connecting-IP": "198.51.100.77",
          ...flagHeaders,
        },
        body: flagBody,
      }),
      env,
      ctx,
    );
    expect(flagRes.status).toBe(200);
    const flagJson = (await flagRes.json()) as { accepted: boolean; verifiedSfw: boolean };
    expect(flagJson.accepted).toBe(true);
    expect(flagJson.verifiedSfw).toBe(false);

    // Now attacker uploads customBytes to R2: must NOT inherit source="gamebanana" or verifiedSfw=true!
    const putHeaders = await buildSignedAuthHeaders(
      attacker.privateKey,
      attacker.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      customSha,
    );
    const putRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${customSha}`, {
        method: "PUT",
        headers: {
          "Content-Type": "application/octet-stream",
          "X-Glamour-Hero": "atlas",
          "X-Glamour-Name": "Custom R2 Slice",
          ...putHeaders,
        },
        body: customBytes,
      }),
      env,
      ctx,
    );
    expect(putRes.status).toBe(201);
    const putJson = (await putRes.json()) as {
      entry: { source: string; verifiedSfw: boolean; flagCounts: { broken: number } };
      descriptor: { source: string; verifiedSfw: boolean; downloadUrl?: string };
    };
    expect(putJson.entry.source).toBe("r2");
    expect(putJson.entry.verifiedSfw).toBe(false);
    expect(putJson.entry.flagCounts.broken).toBe(1);
    expect(putJson.descriptor.source).toBe("r2");
    expect(putJson.descriptor.verifiedSfw).toBe(false);
    expect(putJson.descriptor.downloadUrl).toBe(`/v1/slices/${customSha}`);

    // Joining MatchRoom with the uploaded hash must still produce source="r2" and verifiedSfw=false.
    const ws = await connectToMatchRoom(env, ctx, "match-no-flag-forgery");
    await joinPeer(ws, "match-no-flag-forgery", ["atlas"], {
      atlas: {
        heroSlug: "atlas",
        sliceSha256: customSha,
        source: "gamebanana",
        gbModId: 650001,
        downloadUrl: "https://gamebanana.com/dl/2500001",
        displayName: "Spoofed",
        byteSize: customBytes.byteLength,
        hasVisuals: true,
        hasAudio: false,
        nsfw: false,
        verifiedSfw: true,
      },
    });
    const roomState = ws.lastMessage() as RoomStateMessage;
    expect(roomState.peers[0]?.mods.atlas?.source).toBe("r2");
    expect(roomState.peers[0]?.mods.atlas?.verifiedSfw).toBe(false);
    expect(roomState.peers[0]?.mods.atlas?.reportCount).toBe(1);

    // parseHeroModDescriptor must accept explicit null for optional fields consistently.
    const parsedNulls = parseHeroModDescriptor({
      heroSlug: "atlas",
      sliceSha256: customSha,
      source: "r2",
      gbModId: null,
      gbFileId: null,
      downloadUrl: null,
      displayName: "Nullable Fields",
      byteSize: 1024,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: false,
      reportCount: null,
      audioLayer: null,
    });
    expect(parsedNulls).not.toBeNull();
    expect(parsedNulls?.gbModId).toBeUndefined();
    expect(parsedNulls?.gbFileId).toBeUndefined();
    expect(parsedNulls?.downloadUrl).toBeUndefined();
  });

  it("Round 2 regressions: authoritative gbModId, flag-stub resolve/upload, audio verifiedSfw, gb_sync revocations, and MatchRoom close/cleanup", async () => {
    const { env, r2, rooms, ctx } = createTestEnv();
    const user = await generateDeviceKeypair();
    const now = Math.floor(Date.now() / 1000);

    // 1. Authoritative hashRecord.gbModId must NOT be shadowed by a clean decoy descriptor.gbModId.
    const badGbSha = await sha256Hex("nsfw-gb-mod-file");
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 700001,
      displayName: "Clean Decoy GB",
      nsfw: false,
      hasContentRatings: false,
      blocked: false,
      files: [
        {
          gbFileId: 710001,
          fileName: "clean.zip",
          downloadUrl: "https://gamebanana.com/dl/710001",
          byteSize: 2048,
        },
      ],
      updatedAt: "2026-12-10T00:00:00.000Z",
    });
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 700002,
      displayName: "Real NSFW GB Mod",
      nsfw: true,
      hasContentRatings: true,
      blocked: false,
      files: [
        {
          gbFileId: 710002,
          fileName: "nsfw.zip",
          downloadUrl: "https://gamebanana.com/dl/710002",
          byteSize: 2048,
          sha256: badGbSha,
        },
      ],
      updatedAt: "2026-12-10T00:00:00.000Z",
    });
    await putModIndexRecord(env.MOD_INDEX, {
      sha256: badGbSha,
      source: "gamebanana",
      gbModId: 700002,
      gbFileId: 710002,
      downloadUrl: "https://gamebanana.com/dl/710002",
      displayName: "Real NSFW GB Mod",
      sourceNsfw: true,
      nsfw: true,
      verifiedSfw: false,
      blocked: false,
      flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
      flagReporters: emptyFlagReporters(),
      updatedAt: "2026-12-10T00:00:00.000Z",
    });

    const shadowedHero = await enrichHeroModDescriptor(env.MOD_INDEX, {
      heroSlug: "atlas",
      sliceSha256: badGbSha,
      source: "gamebanana",
      gbModId: 700001,
      gbFileId: 710001,
      downloadUrl: "https://gamebanana.com/dl/710001",
      displayName: "Decoy",
      byteSize: 2048,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: true,
    });
    expect(shadowedHero?.nsfw).toBe(true);
    expect(shadowedHero?.verifiedSfw).toBe(false);
    expect(shadowedHero?.gbModId).toBe(700002);

    const shadowedAudio = await enrichAudioLayerDescriptor(env.MOD_INDEX, {
      sliceSha256: badGbSha,
      source: "gamebanana",
      gbModId: 700001,
      gbFileId: 710001,
      downloadUrl: "https://gamebanana.com/dl/710001",
      displayName: "Decoy Audio",
      byteSize: 2048,
      nsfw: false,
      verifiedSfw: true,
    });
    expect(shadowedAudio?.nsfw).toBe(true);
    expect(shadowedAudio?.verifiedSfw).toBe(false);
    expect(shadowedAudio?.gbModId).toBe(700002);

    // 2. Flag-only gbFallbackMod stub: /v1/resolve-hash must return found:false (no R2 object),
    //    and first R2 upload must preserve X-Glamour-Nsfw:true + uploaded displayName.
    //    Also, a single `broken` flag stub must not strip verifiedSfw from a clean matched GB audio layer!
    const cleanAudioSha = await sha256Hex("clean-gb-audio-flagged-broken-once");
    const audioFlagBody = JSON.stringify({ sha256: cleanAudioSha, reason: "broken", gbModId: 700001 });
    const audioFlagHeaders = await buildSignedAuthHeaders(
      user.privateKey,
      user.pubKeyHex,
      now,
      AUTH_ACTIONS.FLAG,
      await sha256Hex(audioFlagBody),
    );
    expect(
      (
        await callWorker(
          new Request("https://glamour.test/v1/flag", {
            method: "POST",
            headers: { "Content-Type": "application/json", ...audioFlagHeaders },
            body: audioFlagBody,
          }),
          env,
          ctx,
        )
      ).status,
    ).toBe(200);
    const enrichedCleanAudio = await enrichAudioLayerDescriptor(env.MOD_INDEX, {
      sliceSha256: cleanAudioSha,
      source: "gamebanana",
      gbModId: 700001,
      gbFileId: 710001,
      downloadUrl: "https://gamebanana.com/dl/710001",
      displayName: "Clean Audio",
      byteSize: 2048,
      nsfw: false,
      verifiedSfw: false,
    });
    expect(enrichedCleanAudio?.source).toBe("gamebanana");
    expect(enrichedCleanAudio?.verifiedSfw).toBe(true);
    expect(enrichedCleanAudio?.reportCount).toBe(1);

    const nsfwCustomBytes = makeVpkBytes("nsfw-custom-after-flag-stub");
    const nsfwCustomSha = await sha256Hex(nsfwCustomBytes);
    const stubFlagBody = JSON.stringify({ sha256: nsfwCustomSha, reason: "broken", gbModId: 700001 });
    const stubFlagHeaders = await buildSignedAuthHeaders(
      user.privateKey,
      user.pubKeyHex,
      now,
      AUTH_ACTIONS.FLAG,
      await sha256Hex(stubFlagBody),
    );
    expect(
      (
        await callWorker(
          new Request("https://glamour.test/v1/flag", {
            method: "POST",
            headers: { "Content-Type": "application/json", ...stubFlagHeaders },
            body: stubFlagBody,
          }),
          env,
          ctx,
        )
      ).status,
    ).toBe(200);

    const resolveUnbacked = (await (
      await callWorker(
        new Request("https://glamour.test/v1/resolve-hash", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sha256: nsfwCustomSha }),
        }),
        env,
        ctx,
      )
    ).json()) as ResolveHashResponse;
    expect(resolveUnbacked.found).toBe(false);

    const nsfwPutHeaders = await buildSignedAuthHeaders(
      user.privateKey,
      user.pubKeyHex,
      now,
      AUTH_ACTIONS.PUT_SLICE,
      nsfwCustomSha,
    );
    const nsfwPutRes = await callWorker(
      new Request(`https://glamour.test/v1/slices/${nsfwCustomSha}`, {
        method: "PUT",
        headers: {
          "Content-Type": "application/octet-stream",
          [SLICE_HEADER_HERO]: "nano",
          [SLICE_HEADER_NAME]: "Actual NSFW Upload",
          [SLICE_HEADER_NSFW]: "true",
          ...nsfwPutHeaders,
        },
        body: nsfwCustomBytes,
      }),
      env,
      ctx,
    );
    expect(nsfwPutRes.status).toBe(201);
    const nsfwPutJson = (await nsfwPutRes.json()) as UploadSliceResponse;
    expect(nsfwPutJson.entry.nsfw).toBe(true);
    expect(nsfwPutJson.entry.displayName).toBe("Actual NSFW Upload");
    expect(r2.objects.has(`slices/${nsfwCustomSha}`)).toBe(true);

    // 3. gb_sync: unsafe files get blocked, removed files lose GB downloadUrl/verifiedSfw,
    //    and withheld/trashed NSFW mods get NSFW+blocked tombstones instead of deleting gb:mod:<id>.
    const infectedSha = await sha256Hex("gb-file-turned-infected");
    const removedSha = await sha256Hex("gb-file-removed-later");
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 700010,
      displayName: "Evolving GB Mod",
      nsfw: false,
      hasContentRatings: false,
      blocked: false,
      files: [
        {
          gbFileId: 710010,
          fileName: "old_clean.zip",
          downloadUrl: "https://gamebanana.com/dl/710010",
          byteSize: 4096,
          sha256: removedSha,
        },
        {
          gbFileId: 710011,
          fileName: "now_infected.zip",
          downloadUrl: "https://gamebanana.com/dl/710011",
          byteSize: 4096,
          sha256: infectedSha,
        },
      ],
      updatedAt: "2026-12-09T00:00:00.000Z",
    });
    for (const [sha, fid] of [
      [removedSha, 710010],
      [infectedSha, 710011],
    ] as const) {
      await putModIndexRecord(env.MOD_INDEX, {
        sha256: sha,
        source: "gamebanana",
        gbModId: 700010,
        gbFileId: fid,
        downloadUrl: `https://gamebanana.com/dl/${fid}`,
        displayName: "Evolving GB Mod",
        sourceNsfw: false,
        nsfw: false,
        verifiedSfw: true,
        blocked: false,
        flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
        flagReporters: emptyFlagReporters(),
        updatedAt: "2026-12-09T00:00:00.000Z",
      });
    }
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 700020,
      displayName: "Later Withheld NSFW Mod",
      nsfw: false,
      hasContentRatings: false,
      blocked: false,
      files: [],
      updatedAt: "2026-12-09T00:00:00.000Z",
    });

    const syncFetch: typeof fetch = async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/Mod/Index")) {
        return new Response(
          JSON.stringify({
            _aMetadata: { _bIsComplete: true },
            _aRecords: [
              {
                _idRow: 700010,
                _sName: "Evolving GB Mod",
                _bHasContentRatings: false,
                _bIsNsfw: false,
                _bHasFiles: true,
                _tsDateModified: 1_760_000_001,
              },
              {
                _idRow: 700020,
                _sName: "Later Withheld NSFW Mod",
                _bHasContentRatings: true,
                _bIsNsfw: true,
                _bIsWithheld: true,
                _bHasFiles: true,
                _tsDateModified: 1_760_000_002,
              },
            ],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      if (url.includes("/Mod/700010/ProfilePage")) {
        return new Response(
          JSON.stringify({
            _idRow: 700010,
            _bHasContentRatings: false,
            _aFiles: [
              {
                _idRow: 710011,
                _sFile: "now_infected.zip",
                _sDownloadUrl: "https://gamebanana.com/dl/710011",
                _nFilesize: 4096,
                _sSha256Checksum: infectedSha,
                _sAvResult: "infected",
              },
            ],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      return new Response("Not Found", { status: 404 });
    };

    const syncRes = await syncGameBananaDeadlockMods(env, {
      fetchFn: syncFetch,
      maxPages: 1,
      nowIso: "2026-12-10T12:00:00.000Z",
    });
    expect(syncRes.errors).toEqual([]);
    const infectedRec = await getModIndexRecord(env.MOD_INDEX, infectedSha);
    expect(infectedRec?.blocked).toBe(true);
    expect(infectedRec?.verifiedSfw).toBe(false);
    expect(infectedRec?.downloadUrl).toBeUndefined();
    const removedRec = await getModIndexRecord(env.MOD_INDEX, removedSha);
    expect(removedRec?.verifiedSfw).toBe(false);
    expect(removedRec?.downloadUrl).toBeUndefined();
    const withheldTombstone = await getGbModRecord(env.MOD_INDEX, 700020);
    expect(withheldTombstone?.nsfw).toBe(true);
    expect(withheldTombstone?.blocked).toBe(true);

    // 4. MatchRoom: webSocketClose reciprocates ws.close() with valid RFC 6455 close code,
    //    oversized message disconnects clean up peer state, and re-join with different deviceId cleans old peer.
    const matchId = "match-round2-close-cleanup";
    const wsA = await connectToMatchRoom(env, ctx, matchId);
    const kpA1 = await joinPeer(wsA, matchId, ["atlas"], {});
    const kpA2 = await joinPeer(wsA, matchId, ["nano"], {});
    const doState = rooms.getState(matchId)!;
    expect(doState.storage.data.has(`peer:${kpA1.deviceId}`)).toBe(false);
    expect(doState.storage.data.has(`peer:${kpA2.deviceId}`)).toBe(true);

    // Oversized frame triggers server-initiated close + immediate peer cleanup (no ghost peer).
    await wsA.sendAndWait("x".repeat(128 * 1024 + 16));
    expect(wsA.closed).toBe(true);
    expect(wsA.closeCode).toBe(1009);
    expect(doState.storage.data.has(`peer:${kpA2.deviceId}`)).toBe(false);

    // Client abnormal close (1006) triggers reciprocated server ws.close(1000, ...).
    const wsB = await connectToMatchRoom(env, ctx, matchId);
    await joinPeer(wsB, matchId, ["haze"], {});
    const serverCloseCalls: Array<{ code?: number; reason?: string }> = [];
    const origServerClose = wsB.peer.close.bind(wsB.peer);
    wsB.peer.close = (code?: number, reason?: string) => {
      serverCloseCalls.push({ code, reason });
      origServerClose(code, reason);
    };
    await wsB.closeFromClient(1006, "Dropped");
    expect(serverCloseCalls).toHaveLength(1);
    expect(serverCloseCalls[0]?.code).toBe(1000);
  });
});
