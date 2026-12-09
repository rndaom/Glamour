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
const MATCH_PATH_RE = /^\/v1\/match\/([^/]+)\/ws$/;
const textDecoder = new TextDecoder();

interface RoomSocketAttachment {
  authenticated: boolean;
  matchId: string;
  peer?: PeerState;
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
      ...(obj.peer ? { peer: obj.peer } : {}),
    };
  } catch {
    return null;
  }
}

function extractMatchId(request: Request): string | null {
  const headerId = request.headers.get("X-Synclock-Match-Id")?.trim();
  if (headerId && isValidMatchId(headerId)) {
    return headerId;
  }
  const url = new URL(request.url);
  const match = MATCH_PATH_RE.exec(url.pathname);
  if (!match?.[1]) {
    return null;
  }
  const decoded = decodeURIComponent(match[1]);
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

  constructor(ctx: DurableObjectState, env: Env) {
    this.ctx = ctx;
    this.env = env;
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

    this.matchId = matchId;
    await this.ctx.storage.put(MATCH_ID_STORAGE_KEY, matchId);

    const pair = new WebSocketPair();
    const client = pair[0];
    const server = pair[1];

    this.ctx.acceptWebSocket(server);
    const initialAttachment: RoomSocketAttachment = {
      authenticated: false,
      matchId,
    };
    server.serializeAttachment(initialAttachment);

    return buildWebSocketUpgradeResponse(client);
  }

  async webSocketMessage(ws: WebSocket, rawMessage: string | ArrayBuffer): Promise<void> {
    const MAX_WS_MESSAGE_BYTES = 128 * 1024;
    const rawLen = typeof rawMessage === "string" ? rawMessage.length : rawMessage.byteLength;
    if (rawLen > MAX_WS_MESSAGE_BYTES) {
      sendJson(ws, { type: "error", message: "Message exceeds 128 KiB limit" });
      ws.close(1009, "Message too large");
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
    _code: number,
    _reason: string,
    _wasClean: boolean,
  ): Promise<void> {
    await this.cleanupDisconnectedSocket(ws);
  }

  async webSocketError(ws: WebSocket, _error: unknown): Promise<void> {
    await this.cleanupDisconnectedSocket(ws);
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

  private async handleJoin(ws: WebSocket, msg: Record<string, unknown>): Promise<void> {
    const existingAttachment = readAttachment(ws);
    const matchId = await this.resolveMatchId(existingAttachment);
    if (!matchId) {
      sendJson(ws, { type: "error", message: "Match room not initialized" });
      ws.close(4000, "Match room not initialized");
      return;
    }

    if (
      typeof msg.deviceId !== "string" ||
      typeof msg.pubKeyHex !== "string" ||
      typeof msg.ts !== "number" ||
      typeof msg.sig !== "string"
    ) {
      sendJson(ws, { type: "error", message: "Missing required join authentication fields" });
      ws.close(4001, "Missing authentication fields");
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
      ws.close(4001, auth.error);
      return;
    }

    // Replace stale socket for the same deviceId or enforce MAX_ROOM_PEERS.
    const sockets = this.ctx.getWebSockets();
    let otherAuthenticatedPeers = 0;
    for (const otherWs of sockets) {
      if (otherWs === ws) {
        continue;
      }
      const otherAttachment = readAttachment(otherWs);
      if (!otherAttachment?.authenticated || !otherAttachment.peer) {
        continue;
      }
      if (otherAttachment.peer.deviceId === auth.deviceId) {
        otherWs.serializeAttachment({
          authenticated: false,
          matchId,
        } satisfies RoomSocketAttachment);
        try {
          otherWs.close(4002, "Replaced by newer connection");
        } catch {
          // Ignore close errors on stale socket.
        }
      } else {
        otherAuthenticatedPeers++;
      }
    }

    if (otherAuthenticatedPeers >= MAX_ROOM_PEERS) {
      sendJson(ws, { type: "error", message: "Match room is full" });
      ws.close(4003, "Match room is full");
      return;
    }

    const enrichedList = await Promise.all(
      parsedMods.map((descriptor) => enrichHeroModDescriptor(this.env.MOD_INDEX, descriptor)),
    );
    const enrichedMods: Record<string, HeroModDescriptor> = {};
    for (const enriched of enrichedList) {
      if (enriched) {
        enrichedMods[enriched.heroSlug] = enriched;
      }
    }

    const priorPeer =
      existingAttachment?.authenticated && existingAttachment.peer?.deviceId === auth.deviceId
        ? existingAttachment.peer
        : undefined;

    const peer: PeerState = {
      deviceId: auth.deviceId,
      rosterHeroes,
      ...(priorPeer?.confirmedHero ? { confirmedHero: priorPeer.confirmedHero } : {}),
      mods: enrichedMods,
      joinedAt: priorPeer?.joinedAt ?? new Date().toISOString(),
    };

    ws.serializeAttachment({
      authenticated: true,
      matchId,
      peer,
    } satisfies RoomSocketAttachment);

    this.broadcastRoomState(matchId);
  }

  private async handleHeroConfirmed(ws: WebSocket, msg: Record<string, unknown>): Promise<void> {
    const attachment = readAttachment(ws);
    if (!attachment?.authenticated || !attachment.peer) {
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

    const updatedPeer: PeerState = {
      ...attachment.peer,
      confirmedHero: msg.heroSlug.toLowerCase(),
    };

    ws.serializeAttachment({
      authenticated: true,
      matchId,
      peer: updatedPeer,
    } satisfies RoomSocketAttachment);

    this.broadcastRoomState(matchId);
  }

  private async handleLeave(ws: WebSocket): Promise<void> {
    const attachment = readAttachment(ws);
    const wasAuthenticated = Boolean(attachment?.authenticated);
    const matchId = await this.resolveMatchId(attachment);

    if (matchId) {
      ws.serializeAttachment({
        authenticated: false,
        matchId,
      } satisfies RoomSocketAttachment);
    }

    try {
      ws.close(1000, "Client left");
    } catch {
      // Ignore already-closed socket.
    }

    if (wasAuthenticated && matchId) {
      this.broadcastRoomState(matchId, ws);
    }
  }

  private async cleanupDisconnectedSocket(ws: WebSocket): Promise<void> {
    const attachment = readAttachment(ws);
    if (!attachment?.authenticated) {
      return;
    }
    const matchId = await this.resolveMatchId(attachment);
    ws.serializeAttachment({
      authenticated: false,
      matchId: matchId ?? attachment.matchId,
    } satisfies RoomSocketAttachment);

    if (matchId) {
      this.broadcastRoomState(matchId, ws);
    }
  }

  private broadcastRoomState(matchId: string, excludeWs?: WebSocket): void {
    const activeSockets: WebSocket[] = [];
    const peers: PeerState[] = [];

    for (const socket of this.ctx.getWebSockets()) {
      if (socket === excludeWs) {
        continue;
      }
      const attachment = readAttachment(socket);
      if (!attachment?.authenticated || !attachment.peer) {
        continue;
      }
      activeSockets.push(socket);
      peers.push(attachment.peer);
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
