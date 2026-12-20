import { sha256Hex, verifySignedRequest } from "./auth";
import { enrichHeroModDescriptor } from "./index_store";
import {
  AUTH_ACTIONS,
  type HeroModDescriptor,
  MAX_MODS_PER_PEER,
  MAX_ROOM_PEERS,
  MAX_ROSTER_HEROES,
  type PeerState,
  type ServerRoomMessage,
  isValidHeroSlug,
  isValidMatchId,
  parseHeroModDescriptor,
} from "./protocol";
import type { Env } from "./index";

const MATCH_ID_STORAGE_KEY = "matchId";
const PEER_KEY_PREFIX = "peer:";
const MATCH_PATH_RE = /^\/v1\/match\/([^/]+)\/ws$/;
const MAX_TOTAL_SOCKETS = 24;
const MAX_WS_MESSAGE_BYTES = 128 * 1024;
export const UNAUTH_SOCKET_TIMEOUT_MS = 15_000;
const WS_RATE_WINDOW_MS = 10_000;
const WS_RATE_MAX_MESSAGES = 25;
const WS_RATE_DISCONNECT_THRESHOLD = 50;
const textDecoder = new TextDecoder();

/**
 * Minimal attachment serialized per WebSocket (< 200 bytes) to stay strictly
 * under Cloudflare Durable Object's 2,048-byte `ws.serializeAttachment()` cap.
 * Full `PeerState` (up to 64 mods) is stored in DO SQLite storage under `peer:<deviceId>`.
 */
interface RoomSocketAttachment {
  authenticated: boolean;
  matchId: string;
  deviceId?: string;
  connectedAt?: number;
}

interface SocketRateWindow {
  windowStartMs: number;
  count: number;
}

function peerStorageKey(deviceId: string): string {
  return `${PEER_KEY_PREFIX}${deviceId}`;
}

function buildWebSocketUpgradeResponse(client: WebSocket): Response {
  try {
    return new Response(null, { status: 101, webSocket: client });
  } catch {
    // Standard Node Fetch forbids status 101 in new Response(); workerd handles the try branch.
    return {
      status: 101,
      webSocket: client,
      headers: new Headers(),
    } as unknown as Response;
  }
}

function sendJson(ws: WebSocket, message: ServerRoomMessage): void {
  try {
    ws.send(JSON.stringify(message));
  } catch {
    // Socket may already be closing or closed.
  }
}

function readAttachment(ws: WebSocket): RoomSocketAttachment | null {
  try {
    const raw = ws.deserializeAttachment();
    if (!raw || typeof raw !== "object") {
      return null;
    }
    const obj = raw as Partial<RoomSocketAttachment>;
    if (typeof obj.authenticated !== "boolean" || typeof obj.matchId !== "string") {
      return null;
    }
    return {
      authenticated: obj.authenticated,
      matchId: obj.matchId,
      ...(typeof obj.deviceId === "string" ? { deviceId: obj.deviceId } : {}),
      ...(typeof obj.connectedAt === "number" ? { connectedAt: obj.connectedAt } : {}),
    };
  } catch {
    return null;
  }
}

function writeAttachmentSafely(ws: WebSocket, attachment: RoomSocketAttachment): boolean {
  try {
    ws.serializeAttachment(attachment);
    return true;
  } catch {
    return false;
  }
}

/**
 * Parses `matchId` strictly from the request URL path. Never trusts client-supplied
 * headers such as `X-Glamour-Match-Id`.
 */
function extractMatchId(request: Request): string | null {
  let url: URL;
  try {
    url = new URL(request.url);
  } catch {
    return null;
  }
  const match = MATCH_PATH_RE.exec(url.pathname);
  if (!match?.[1]) {
    return null;
  }
  let decoded: string;
  try {
    decoded = decodeURIComponent(match[1]);
  } catch {
    return null;
  }
  return isValidMatchId(decoded) ? decoded : null;
}

function sanitizeRosterHeroes(value: unknown): string[] | null {
  if (!Array.isArray(value) || value.length > MAX_ROSTER_HEROES) {
    return null;
  }
  const seen = new Set<string>();
  const heroes: string[] = [];
  for (const entry of value) {
    if (!isValidHeroSlug(entry)) {
      return null;
    }
    const slug = entry.toLowerCase();
    if (!seen.has(slug)) {
      seen.add(slug);
      heroes.push(slug);
    }
  }
  return heroes;
}

export class MatchRoom implements DurableObject {
  private readonly ctx: DurableObjectState;
  private readonly env: Env;
  private matchId: string | null = null;
  private readonly peersCache = new Map<string, PeerState>();
  private readonly joinSeqByDevice = new Map<string, number>();
  private readonly socketRateState = new WeakMap<WebSocket, SocketRateWindow>();

  constructor(ctx: DurableObjectState, env: Env) {
    this.ctx = ctx;
    this.env = env;

    // Handle exact JSON ping/pong inside workerd without waking a hibernated Durable Object.
    const pairCtor = (
      globalThis as unknown as {
        WebSocketRequestResponsePair?: typeof WebSocketRequestResponsePair;
      }
    ).WebSocketRequestResponsePair;
    if (
      typeof this.ctx.setWebSocketAutoResponse === "function" &&
      typeof pairCtor === "function"
    ) {
      this.ctx.setWebSocketAutoResponse(
        new pairCtor(JSON.stringify({ type: "ping" }), JSON.stringify({ type: "pong" })),
      );
    }
  }

  async fetch(request: Request): Promise<Response> {
    if (request.method !== "GET") {
      return new Response(JSON.stringify({ error: "Method not allowed" }), {
        status: 405,
        headers: { "Content-Type": "application/json" },
      });
    }

    const matchId = extractMatchId(request);
    if (!matchId) {
      return new Response(JSON.stringify({ error: "Invalid matchId" }), {
        status: 400,
        headers: { "Content-Type": "application/json" },
      });
    }

    const upgrade = request.headers.get("Upgrade");
    if (!upgrade || upgrade.toLowerCase() !== "websocket") {
      return new Response(JSON.stringify({ error: "Expected WebSocket upgrade" }), {
        status: 426,
        headers: { "Content-Type": "application/json" },
      });
    }

    if (this.ctx.getWebSockets().length >= MAX_TOTAL_SOCKETS) {
      return new Response(JSON.stringify({ error: "Too many connections to match room" }), {
        status: 429,
        headers: {
          "Content-Type": "application/json",
          "Retry-After": "5",
        },
      });
    }

    const existingMatchId = await this.resolveMatchId(null);
    if (existingMatchId !== null && existingMatchId !== matchId) {
      return new Response(JSON.stringify({ error: "Match room ID mismatch" }), {
        status: 400,
        headers: { "Content-Type": "application/json" },
      });
    }
    if (existingMatchId === null) {
      this.matchId = matchId;
      await this.ctx.storage.put(MATCH_ID_STORAGE_KEY, matchId);
    }

    const pair = new WebSocketPair();
    const client = pair[0];
    const server = pair[1];

    const now = Date.now();
    this.ctx.acceptWebSocket(server);
    const initialAttachment: RoomSocketAttachment = {
      authenticated: false,
      matchId,
      connectedAt: now,
    };
    server.serializeAttachment(initialAttachment);

    await this.scheduleAlarmIfEarlier(now + UNAUTH_SOCKET_TIMEOUT_MS);

    return buildWebSocketUpgradeResponse(client);
  }

  async webSocketMessage(ws: WebSocket, rawMessage: string | ArrayBuffer): Promise<void> {
    const rl = this.checkSocketRateLimit(ws);
    if (rl === "disconnect") {
      await this.cleanupDisconnectedSocket(ws);
      return;
    }
    if (rl === "drop") {
      return;
    }
    const rawLen = typeof rawMessage === "string" ? rawMessage.length : rawMessage.byteLength;
    if (rawLen > MAX_WS_MESSAGE_BYTES) {
      sendJson(ws, { type: "error", message: "Message exceeds 128 KiB limit" });
      try {
        ws.close(1009, "Message too large");
      } catch {
        // Ignore already-closed socket.
      }
      await this.cleanupDisconnectedSocket(ws);
      return;
    }
    const text =
      typeof rawMessage === "string"
        ? rawMessage
        : textDecoder.decode(new Uint8Array(rawMessage));

    let parsed: unknown;
    try {
      parsed = JSON.parse(text);
    } catch {
      sendJson(ws, { type: "error", message: "Invalid JSON message" });
      return;
    }

    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      sendJson(ws, { type: "error", message: "Expected JSON object message" });
      return;
    }

    const msg = parsed as Record<string, unknown>;
    switch (msg.type) {
      case "ping": {
        sendJson(ws, { type: "pong" });
        return;
      }
      case "join": {
        await this.handleJoin(ws, msg);
        return;
      }
      case "hero_confirmed": {
        await this.handleHeroConfirmed(ws, msg);
        return;
      }
      case "leave": {
        await this.handleLeave(ws);
        return;
      }
      default: {
        sendJson(ws, { type: "error", message: "Unknown message type" });
      }
    }
  }

  async webSocketClose(
    ws: WebSocket,
    code: number,
    reason: string,
    _wasClean: boolean,
  ): Promise<void> {
    // Under compatibility_date < 2026-04-07 (web_socket_auto_reply_to_close disabled),
    // hibernatable DO sockets stay in CLOSING until the DO reciprocates ws.close().
    const replyCode =
      code === 1000 || (code >= 3000 && code <= 4999) ? code : 1000;
    try {
      ws.close(replyCode, reason.slice(0, 120));
    } catch {
      // Ignore already-closed socket.
    }
    await this.cleanupDisconnectedSocket(ws);
  }

  async webSocketError(ws: WebSocket, _error: unknown): Promise<void> {
    try {
      ws.close(1011, "WebSocket error");
    } catch {
      // Ignore already-closed socket.
    }
    await this.cleanupDisconnectedSocket(ws);
  }

  async alarm(): Promise<void> {
    const now = Date.now();
    const sockets = this.ctx.getWebSockets();
    const kicked = new Set<WebSocket>();
    let earliestNextExpiry: number | null = null;

    for (const ws of sockets) {
      const attachment = readAttachment(ws);
      if (attachment?.authenticated) {
        continue;
      }
      const connectedAt = attachment?.connectedAt ?? 0;
      const expiresAt = connectedAt + UNAUTH_SOCKET_TIMEOUT_MS;
      if (now >= expiresAt) {
        sendJson(ws, { type: "error", message: "Authentication timeout" });
        try {
          ws.close(4008, "Authentication timeout");
        } catch {
          // Ignore already-closed socket.
        }
        kicked.add(ws);
      } else if (earliestNextExpiry === null || expiresAt < earliestNextExpiry) {
        earliestNextExpiry = expiresAt;
      }
    }

    const remaining = this.ctx.getWebSockets().filter((s) => !kicked.has(s));
    if (remaining.length === 0) {
      await this.wipeEmptyRoomStorage(kicked);
      return;
    }

    if (earliestNextExpiry !== null) {
      await this.scheduleAlarmIfEarlier(earliestNextExpiry);
    }
  }

  private checkSocketRateLimit(ws: WebSocket): "allow" | "drop" | "disconnect" {
    const now = Date.now();
    const existing = this.socketRateState.get(ws);
    if (!existing || now - existing.windowStartMs >= WS_RATE_WINDOW_MS) {
      this.socketRateState.set(ws, { windowStartMs: now, count: 1 });
      return "allow";
    }
    existing.count++;
    if (existing.count > WS_RATE_DISCONNECT_THRESHOLD) {
      sendJson(ws, { type: "error", message: "Rate limit exceeded" });
      try {
        ws.close(4008, "Rate limit exceeded");
      } catch {
        // Ignore close errors.
      }
      return "disconnect";
    }
    if (existing.count > WS_RATE_MAX_MESSAGES) {
      sendJson(ws, { type: "error", message: "Rate limit exceeded" });
      return "drop";
    }
    return "allow";
  }

  private async scheduleAlarmIfEarlier(targetTimeMs: number): Promise<void> {
    if (typeof this.ctx.storage.setAlarm !== "function") {
      return;
    }
    try {
      const existing =
        typeof this.ctx.storage.getAlarm === "function"
          ? await this.ctx.storage.getAlarm()
          : null;
      if (existing === null || targetTimeMs < existing) {
        await this.ctx.storage.setAlarm(targetTimeMs);
      }
    } catch {
      // Ignore alarm scheduling failures in minimal test stubs.
    }
  }

  private async wipeEmptyRoomStorage(excluded?: Set<WebSocket>): Promise<void> {
    const isRoomStillEmpty = () =>
      this.ctx.getWebSockets().filter((s) => !excluded?.has(s)).length === 0;
    if (!isRoomStillEmpty()) {
      return;
    }
    try {
      if (typeof this.ctx.storage.deleteAlarm === "function") {
        await this.ctx.storage.deleteAlarm();
      }
    } catch {
      // Ignore alarm cleanup errors.
    }
    // Re-check after awaiting deleteAlarm so a new peer that joined concurrently is never wiped.
    if (!isRoomStillEmpty()) {
      return;
    }
    this.matchId = null;
    this.peersCache.clear();
    this.joinSeqByDevice.clear();
    try {
      if (typeof this.ctx.storage.deleteAll === "function") {
        await this.ctx.storage.deleteAll();
      }
    } catch {
      // Ignore storage cleanup errors.
    }
  }

  private async cleanupStorageIfRoomEmpty(excludeWs?: WebSocket): Promise<void> {
    const excluded = excludeWs ? new Set([excludeWs]) : undefined;
    const remaining = this.ctx.getWebSockets().filter((s) => !excluded?.has(s));
    if (remaining.length === 0) {
      await this.wipeEmptyRoomStorage(excluded);
    }
  }

  private async resolveMatchId(attachment: RoomSocketAttachment | null): Promise<string | null> {
    if (this.matchId) {
      return this.matchId;
    }
    if (attachment?.matchId) {
      this.matchId = attachment.matchId;
      return this.matchId;
    }
    const stored = await this.ctx.storage.get<string>(MATCH_ID_STORAGE_KEY);
    if (stored) {
      this.matchId = stored;
      return stored;
    }
    return null;
  }

  private async getPeerState(deviceId: string): Promise<PeerState | null> {
    const cached = this.peersCache.get(deviceId);
    if (cached) {
      return cached;
    }
    const stored = await this.ctx.storage.get<PeerState>(peerStorageKey(deviceId));
    if (stored) {
      this.peersCache.set(deviceId, stored);
      return stored;
    }
    return null;
  }

  private async setPeerState(peer: PeerState): Promise<void> {
    this.peersCache.set(peer.deviceId, peer);
    await this.ctx.storage.put(peerStorageKey(peer.deviceId), peer);
  }

  private async deletePeerStateIfUnreferenced(
    deviceId: string,
    excludeWs?: WebSocket,
  ): Promise<void> {
    for (const socket of this.ctx.getWebSockets()) {
      if (socket === excludeWs) {
        continue;
      }
      const otherAttachment = readAttachment(socket);
      if (otherAttachment?.authenticated && otherAttachment.deviceId === deviceId) {
        return;
      }
    }
    this.peersCache.delete(deviceId);
    if (typeof this.ctx.storage.delete === "function") {
      await this.ctx.storage.delete(peerStorageKey(deviceId));
    }
  }

  private isSocketActive(ws: WebSocket): boolean {
    return this.ctx.getWebSockets().includes(ws);
  }

  private countOtherAuthenticatedPeers(ws: WebSocket, selfDeviceId: string): number {
    let count = 0;
    for (const otherWs of this.ctx.getWebSockets()) {
      if (otherWs === ws) {
        continue;
      }
      const otherAttachment = readAttachment(otherWs);
      if (!otherAttachment?.authenticated || !otherAttachment.deviceId) {
        continue;
      }
      if (otherAttachment.deviceId !== selfDeviceId) {
        count++;
      }
    }
    return count;
  }

  private async handleJoin(ws: WebSocket, msg: Record<string, unknown>): Promise<void> {
    const existingAttachment = readAttachment(ws);
    const matchId = await this.resolveMatchId(existingAttachment);
    if (!matchId) {
      sendJson(ws, { type: "error", message: "Match room not initialized" });
      try {
        ws.close(4000, "Match room not initialized");
      } catch {
        // Ignore close errors.
      }
      return;
    }

    if (
      typeof msg.deviceId !== "string" ||
      typeof msg.pubKeyHex !== "string" ||
      typeof msg.ts !== "number" ||
      typeof msg.sig !== "string"
    ) {
      sendJson(ws, { type: "error", message: "Missing required join authentication fields" });
      try {
        ws.close(4001, "Missing authentication fields");
      } catch {
        // Ignore close errors.
      }
      await this.cleanupDisconnectedSocket(ws);
      return;
    }

    const rosterHeroes = sanitizeRosterHeroes(msg.rosterHeroes);
    if (!rosterHeroes) {
      sendJson(ws, { type: "error", message: "Invalid rosterHeroes list" });
      return;
    }

    if (!msg.mods || typeof msg.mods !== "object" || Array.isArray(msg.mods)) {
      sendJson(ws, { type: "error", message: "Invalid mods map" });
      return;
    }

    const modEntries = Object.entries(msg.mods as Record<string, unknown>);
    if (modEntries.length > MAX_MODS_PER_PEER) {
      sendJson(ws, { type: "error", message: "Too many mod descriptors" });
      return;
    }

    const parsedMods: HeroModDescriptor[] = [];
    for (const [heroKey, rawDescriptor] of modEntries) {
      if (!isValidHeroSlug(heroKey)) {
        sendJson(ws, { type: "error", message: "Invalid hero key in mods map" });
        return;
      }
      const descriptor = parseHeroModDescriptor(rawDescriptor);
      if (!descriptor) {
        sendJson(ws, { type: "error", message: `Invalid mod descriptor for hero '${heroKey}'` });
        return;
      }
      parsedMods.push({
        ...descriptor,
        heroSlug: heroKey.toLowerCase(),
      });
    }

    const matchPayloadHash = await sha256Hex(matchId);
    const auth = await verifySignedRequest({
      pubKeyHex: msg.pubKeyHex,
      ts: msg.ts,
      sigHex: msg.sig,
      action: AUTH_ACTIONS.MATCH_JOIN,
      payloadSha256: matchPayloadHash,
      expectedDeviceId: msg.deviceId,
    });

    if (!auth.ok) {
      sendJson(ws, { type: "error", message: auth.error });
      try {
        ws.close(4001, auth.error);
      } catch {
        // Ignore close errors.
      }
      await this.cleanupDisconnectedSocket(ws);
      return;
    }

    // Fast-fail if room is already full before hitting KV for descriptor enrichment.
    if (this.countOtherAuthenticatedPeers(ws, auth.deviceId) >= MAX_ROOM_PEERS) {
      sendJson(ws, { type: "error", message: "Match room is full" });
      try {
        ws.close(4003, "Match room is full");
      } catch {
        // Ignore close errors.
      }
      await this.cleanupDisconnectedSocket(ws);
      return;
    }

    const joinSeq = (this.joinSeqByDevice.get(auth.deviceId) ?? 0) + 1;
    this.joinSeqByDevice.set(auth.deviceId, joinSeq);

    const enrichedList = await Promise.all(
      parsedMods.map((descriptor) =>
        // Omit an unverifiable mod without losing the rest of the roster.
        enrichHeroModDescriptor(this.env.MOD_INDEX, descriptor, this.env.MOD_SLICES).catch(() => null),
      ),
    );
    const enrichedMods: Record<string, HeroModDescriptor> = {};
    for (const enriched of enrichedList) {
      if (enriched) {
        enrichedMods[enriched.heroSlug] = enriched;
      }
    }

    // Load prior peer state (if any) from cache/DO SQLite storage AFTER async KV enrichment
    // so concurrent `hero_confirmed` updates are preserved rather than clobbered.
    const storedPriorPeer = await this.getPeerState(auth.deviceId);

    // Abort if a newer `join` from this same device superseded us while awaiting KV/storage.
    if (this.joinSeqByDevice.get(auth.deviceId) !== joinSeq) {
      return;
    }

    // Re-check socket liveness, peer capacity, and duplicate device eviction synchronously
    // after all async awaits to eliminate TOCTOU races.
    if (!this.isSocketActive(ws)) {
      return;
    }

    const sockets = this.ctx.getWebSockets();
    let otherAuthenticatedPeers = 0;
    const duplicateSockets: WebSocket[] = [];
    for (const otherWs of sockets) {
      if (otherWs === ws) {
        continue;
      }
      const otherAttachment = readAttachment(otherWs);
      if (!otherAttachment?.authenticated || !otherAttachment.deviceId) {
        continue;
      }
      if (otherAttachment.deviceId === auth.deviceId) {
        duplicateSockets.push(otherWs);
      } else {
        otherAuthenticatedPeers++;
      }
    }

    if (otherAuthenticatedPeers >= MAX_ROOM_PEERS) {
      sendJson(ws, { type: "error", message: "Match room is full" });
      try {
        ws.close(4003, "Match room is full");
      } catch {
        // Ignore close errors.
      }
      await this.cleanupDisconnectedSocket(ws);
      return;
    }

    // Evict stale sockets for the same deviceId cleanly before updating peer storage.
    for (const otherWs of duplicateSockets) {
      writeAttachmentSafely(otherWs, {
        authenticated: false,
        matchId,
      });
      try {
        otherWs.close(4002, "Replaced by newer connection");
      } catch {
        // Ignore close errors on stale socket.
      }
    }

    const latestPrior = this.peersCache.get(auth.deviceId) ?? storedPriorPeer;
    const peer: PeerState = {
      deviceId: auth.deviceId,
      rosterHeroes,
      ...(latestPrior?.confirmedHero ? { confirmedHero: latestPrior.confirmedHero } : {}),
      mods: enrichedMods,
      joinedAt: latestPrior?.joinedAt ?? new Date().toISOString(),
    };

    const prevDeviceId =
      existingAttachment?.authenticated &&
      existingAttachment.deviceId &&
      existingAttachment.deviceId !== auth.deviceId
        ? existingAttachment.deviceId
        : undefined;

    const attached = writeAttachmentSafely(ws, {
      authenticated: true,
      matchId,
      deviceId: auth.deviceId,
    });
    if (!attached) {
      return;
    }

    if (prevDeviceId) {
      await this.deletePeerStateIfUnreferenced(prevDeviceId, ws);
    }

    await this.setPeerState(peer);
    await this.broadcastRoomState(matchId);
  }

  private async handleHeroConfirmed(ws: WebSocket, msg: Record<string, unknown>): Promise<void> {
    const attachment = readAttachment(ws);
    if (!attachment?.authenticated || !attachment.deviceId) {
      sendJson(ws, { type: "error", message: "Must join room before confirming hero" });
      return;
    }

    if (!isValidHeroSlug(msg.heroSlug)) {
      sendJson(ws, { type: "error", message: "Invalid heroSlug" });
      return;
    }

    const matchId = await this.resolveMatchId(attachment);
    if (!matchId) {
      sendJson(ws, { type: "error", message: "Match room not initialized" });
      return;
    }

    const existingPeer = await this.getPeerState(attachment.deviceId);
    if (!existingPeer || !this.isSocketActive(ws)) {
      if (!existingPeer) {
        sendJson(ws, { type: "error", message: "Must join room before confirming hero" });
      }
      return;
    }

    const latestPeer = this.peersCache.get(attachment.deviceId) ?? existingPeer;
    const updatedPeer: PeerState = {
      ...latestPeer,
      confirmedHero: msg.heroSlug.toLowerCase(),
    };

    await this.setPeerState(updatedPeer);
    await this.broadcastRoomState(matchId);
  }

  private async handleLeave(ws: WebSocket): Promise<void> {
    const attachment = readAttachment(ws);
    const wasAuthenticated = Boolean(attachment?.authenticated);
    const deviceId = attachment?.deviceId;
    const matchId = await this.resolveMatchId(attachment);

    if (matchId) {
      writeAttachmentSafely(ws, {
        authenticated: false,
        matchId,
      });
    }

    try {
      ws.close(1000, "Client left");
    } catch {
      // Ignore already-closed socket.
    }

    if (deviceId) {
      await this.deletePeerStateIfUnreferenced(deviceId, ws);
    }

    if (wasAuthenticated && matchId) {
      await this.broadcastRoomState(matchId, ws);
    }

    await this.cleanupStorageIfRoomEmpty(ws);
  }

  private async cleanupDisconnectedSocket(ws: WebSocket): Promise<void> {
    const attachment = readAttachment(ws);
    const wasAuthenticated = Boolean(attachment?.authenticated);
    const deviceId = attachment?.deviceId;
    const matchId = await this.resolveMatchId(attachment);

    if (wasAuthenticated) {
      writeAttachmentSafely(ws, {
        authenticated: false,
        matchId: matchId ?? attachment?.matchId ?? "",
      });
    }

    if (deviceId) {
      await this.deletePeerStateIfUnreferenced(deviceId, ws);
    }

    if (wasAuthenticated && matchId) {
      await this.broadcastRoomState(matchId, ws);
    }

    await this.cleanupStorageIfRoomEmpty(ws);
  }

  private async broadcastRoomState(matchId: string, excludeWs?: WebSocket): Promise<void> {
    const activeEntries: Array<{ socket: WebSocket; deviceId: string }> = [];

    for (const socket of this.ctx.getWebSockets()) {
      if (socket === excludeWs) {
        continue;
      }
      const attachment = readAttachment(socket);
      if (!attachment?.authenticated || !attachment.deviceId) {
        continue;
      }
      activeEntries.push({ socket, deviceId: attachment.deviceId });
    }

    const loadedPeers = await Promise.all(
      activeEntries.map((entry) => this.getPeerState(entry.deviceId)),
    );

    const activeSockets: WebSocket[] = [];
    const peers: PeerState[] = [];
    for (let i = 0; i < activeEntries.length; i++) {
      const peer = loadedPeers[i];
      if (!peer) {
        continue;
      }
      activeSockets.push(activeEntries[i]!.socket);
      peers.push(peer);
    }

    peers.sort((a, b) => {
      const timeCmp = a.joinedAt.localeCompare(b.joinedAt);
      return timeCmp !== 0 ? timeCmp : a.deviceId.localeCompare(b.deviceId);
    });

    const payload = JSON.stringify({
      type: "room_state",
      matchId,
      peers,
    } satisfies ServerRoomMessage);

    for (const socket of activeSockets) {
      try {
        socket.send(payload);
      } catch {
        // Ignore broken sockets; close/error callbacks clean them up.
      }
    }
  }
}
