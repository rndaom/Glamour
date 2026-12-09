import { sha256Hex, verifyHttpRequestAuth } from "./auth";
import { BRIDGE_HTML } from "./bridge_html";
import { syncGameBananaDeadlockMods } from "./gb_sync";
import {
  buildDescriptorFromIndex,
  getModIndexRecord,
  r2SliceKey,
  recordModFlag,
  resolveFlagThresholds,
  toPublicModIndexEntry,
  upsertUploadedSliceIndex,
  validateSliceMagic,
} from "./index_store";
import { MatchRoom } from "./match_room";
import {
  AUTH_ACTIONS,
  type ErrorResponse,
  type FlagResponse,
  type HealthResponse,
  MAX_JSON_BODY_BYTES,
  MAX_SLICE_BYTES,
  type ResolveHashResponse,
  SERVICE_NAME,
  SLICE_HEADER_HAS_AUDIO,
  SLICE_HEADER_HAS_VISUALS,
  SLICE_HEADER_HERO,
  SLICE_HEADER_NAME,
  SLICE_HEADER_NSFW,
  type UploadSliceResponse,
  isValidFlagReason,
  isValidHeroSlug,
  isValidMatchId,
  isValidSha256,
} from "./protocol";

export { MatchRoom };

export interface Env {
  MATCH_ROOMS: DurableObjectNamespace;
  MOD_SLICES: R2Bucket;
  MOD_INDEX: KVNamespace;
  NSFW_FLAG_THRESHOLD?: string;
  CHEAT_FLAG_THRESHOLD?: string;
  GAMEBANANA_GAME_ID?: string;
}

const SLICE_PATH_RE = /^\/v1\/slices\/([^/]+)$/;
const MATCH_WS_PATH_RE = /^\/v1\/match\/([^/]+)\/ws$/;

function jsonResponse<T>(body: T, status = 200, extraHeaders?: Record<string, string>): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      ...extraHeaders,
    },
  });
}

function errorResponse(message: string, status: number): Response {
  return jsonResponse<ErrorResponse>({ error: message }, status);
}

type ReadBodyResult =
  | { ok: true; bytes: Uint8Array }
  | { ok: false; status: 413; error: string };

async function readBodyWithLimit(request: Request, maxBytes: number): Promise<ReadBodyResult> {
  const contentLengthRaw = request.headers.get("Content-Length");
  if (contentLengthRaw !== null && /^\d+$/.test(contentLengthRaw.trim())) {
    const declared = Number.parseInt(contentLengthRaw.trim(), 10);
    if (declared > maxBytes) {
      return { ok: false, status: 413, error: `Payload exceeds ${maxBytes} byte limit` };
    }
  }

  if (!request.body) {
    return { ok: true, bytes: new Uint8Array(0) };
  }

  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;

  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      if (!value || value.byteLength === 0) {
        continue;
      }
      total += value.byteLength;
      if (total > maxBytes) {
        await reader.cancel();
        return { ok: false, status: 413, error: `Payload exceeds ${maxBytes} byte limit` };
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }

  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return { ok: true, bytes: out };
}

function parseBoolHeader(value: string | null, fallback: boolean): boolean {
  if (value === null) {
    return fallback;
  }
  const normalized = value.trim().toLowerCase();
  if (normalized === "true" || normalized === "1") {
    return true;
  }
  if (normalized === "false" || normalized === "0") {
    return false;
  }
  return fallback;
}

async function handleResolveHash(request: Request, env: Env): Promise<Response> {
  const bodyRead = await readBodyWithLimit(request, MAX_JSON_BODY_BYTES);
  if (!bodyRead.ok) {
    return errorResponse(bodyRead.error, bodyRead.status);
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(new TextDecoder().decode(bodyRead.bytes));
  } catch {
    return errorResponse("Invalid JSON body", 400);
  }

  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return errorResponse("Expected JSON object", 400);
  }

  const sha256 = (parsed as Record<string, unknown>).sha256;
  if (!isValidSha256(sha256)) {
    return errorResponse("Invalid sha256 hash", 400);
  }

  const record = await getModIndexRecord(env.MOD_INDEX, sha256);
  if (!record) {
    return jsonResponse<ResolveHashResponse>({ found: false }, 200);
  }

  return jsonResponse<ResolveHashResponse>(
    {
      found: true,
      entry: toPublicModIndexEntry(record),
    },
    200,
  );
}

async function handlePutSlice(request: Request, env: Env, rawSha256: string): Promise<Response> {
  if (!isValidSha256(rawSha256)) {
    return errorResponse("Invalid sha256 path parameter", 400);
  }
  const expectedSha256 = rawSha256.toLowerCase();

  // Check Content-Length before verifying or buffering oversized bodies.
  const contentLengthRaw = request.headers.get("Content-Length");
  if (contentLengthRaw !== null && /^\d+$/.test(contentLengthRaw.trim())) {
    if (Number.parseInt(contentLengthRaw.trim(), 10) > MAX_SLICE_BYTES) {
      return errorResponse("Slice exceeds 40 MiB limit", 413);
    }
  }

  const auth = await verifyHttpRequestAuth(request, AUTH_ACTIONS.PUT_SLICE, expectedSha256);
  if (!auth.ok) {
    return errorResponse(auth.error, auth.status);
  }

  const bodyRead = await readBodyWithLimit(request, MAX_SLICE_BYTES);
  if (!bodyRead.ok) {
    return errorResponse("Slice exceeds 40 MiB limit", 413);
  }
  const bodyBytes = bodyRead.bytes;

  if (bodyBytes.byteLength < 4) {
    return errorResponse("Slice body too small", 400);
  }

  const actualSha256 = await sha256Hex(bodyBytes);
  if (actualSha256 !== expectedSha256) {
    return errorResponse("Uploaded bytes SHA-256 does not match URL hash", 400);
  }

  const sliceFormat = validateSliceMagic(bodyBytes);
  if (!sliceFormat) {
    return errorResponse("Invalid slice format: expected VPK (0x55AA1234) or SYNC header", 400);
  }

  const existingIndex = await getModIndexRecord(env.MOD_INDEX, expectedSha256);
  if (existingIndex?.blocked) {
    return errorResponse("Slice is blocked", 403);
  }

  const objectKey = r2SliceKey(expectedSha256);
  const existingHead = await env.MOD_SLICES.head(objectKey);
  const deduplicated = existingHead !== null;

  if (!deduplicated) {
    await env.MOD_SLICES.put(objectKey, bodyBytes, {
      httpMetadata: {
        contentType: "application/octet-stream",
      },
      customMetadata: {
        sha256: expectedSha256,
        format: sliceFormat,
        uploaderDeviceId: auth.deviceId,
      },
    });
  }

  const rawHero = request.headers.get(SLICE_HEADER_HERO)?.trim();
  const heroSlug = rawHero && isValidHeroSlug(rawHero) ? rawHero.toLowerCase() : undefined;
  const displayName = request.headers.get(SLICE_HEADER_NAME)?.trim().slice(0, 128) || undefined;
  const hasVisuals = parseBoolHeader(request.headers.get(SLICE_HEADER_HAS_VISUALS), true);
  const hasAudio = parseBoolHeader(request.headers.get(SLICE_HEADER_HAS_AUDIO), false);
  const uploaderNsfw = parseBoolHeader(request.headers.get(SLICE_HEADER_NSFW), false);

  const thresholds = resolveFlagThresholds(env);
  const storedRecord = await upsertUploadedSliceIndex(
    env.MOD_INDEX,
    expectedSha256,
    {
      ...(heroSlug ? { heroSlug } : {}),
      ...(displayName ? { displayName } : {}),
      byteSize: bodyBytes.byteLength,
      hasVisuals,
      hasAudio,
      uploaderNsfw,
    },
    thresholds,
  );

  const entry = toPublicModIndexEntry(storedRecord);
  const descriptor = buildDescriptorFromIndex(entry, {
    ...(heroSlug ? { heroSlug } : {}),
    ...(displayName ? { displayName } : {}),
    byteSize: bodyBytes.byteLength,
    hasVisuals,
    hasAudio,
  });

  return jsonResponse<UploadSliceResponse>(
    {
      deduplicated,
      descriptor,
      entry,
    },
    deduplicated ? 200 : 201,
  );
}

async function handleGetSlice(request: Request, env: Env, rawSha256: string): Promise<Response> {
  if (!isValidSha256(rawSha256)) {
    return errorResponse("Invalid sha256 path parameter", 400);
  }
  const normalizedSha256 = rawSha256.toLowerCase();

  const indexRecord = await getModIndexRecord(env.MOD_INDEX, normalizedSha256);
  if (indexRecord?.blocked) {
    return errorResponse("Slice is blocked", 403);
  }

  const etag = `"${normalizedSha256}"`;
  const cacheControl = "public, max-age=31536000, immutable";

  const ifNoneMatch = request.headers.get("If-None-Match")?.trim();
  if (ifNoneMatch === etag) {
    return new Response(null, {
      status: 304,
      headers: {
        "Cache-Control": cacheControl,
        ETag: etag,
      },
    });
  }

  const obj = await env.MOD_SLICES.get(r2SliceKey(normalizedSha256));
  if (!obj) {
    return errorResponse("Slice not found", 404);
  }

  return new Response(obj.body, {
    status: 200,
    headers: {
      "Content-Type": obj.httpMetadata?.contentType ?? "application/octet-stream",
      "Content-Length": String(obj.size),
      "Cache-Control": cacheControl,
      ETag: etag,
    },
  });
}

async function handleFlag(request: Request, env: Env): Promise<Response> {
  const bodyRead = await readBodyWithLimit(request, MAX_JSON_BODY_BYTES);
  if (!bodyRead.ok) {
    return errorResponse(bodyRead.error, bodyRead.status);
  }

  const bodySha256 = await sha256Hex(bodyRead.bytes);
  const auth = await verifyHttpRequestAuth(request, AUTH_ACTIONS.FLAG, bodySha256);
  if (!auth.ok) {
    return errorResponse(auth.error, auth.status);
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(new TextDecoder().decode(bodyRead.bytes));
  } catch {
    return errorResponse("Invalid JSON body", 400);
  }

  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return errorResponse("Expected JSON object", 400);
  }

  const { sha256, reason } = parsed as Record<string, unknown>;
  if (!isValidSha256(sha256)) {
    return errorResponse("Invalid sha256 hash", 400);
  }
  if (!isValidFlagReason(reason)) {
    return errorResponse("Invalid flag reason: expected 'nsfw', 'broken', or 'cheat'", 400);
  }

  const thresholds = resolveFlagThresholds(env);
  const result = await recordModFlag(env.MOD_INDEX, sha256, auth.deviceId, reason, thresholds);
  return jsonResponse<FlagResponse>(result, 200);
}

async function handleMatchWs(request: Request, env: Env, rawMatchId: string): Promise<Response> {
  const matchId = decodeURIComponent(rawMatchId);
  if (!isValidMatchId(matchId)) {
    return errorResponse("Invalid matchId", 400);
  }

  const upgrade = request.headers.get("Upgrade");
  if (!upgrade || upgrade.toLowerCase() !== "websocket") {
    return errorResponse("Expected WebSocket upgrade", 426);
  }

  const roomId = env.MATCH_ROOMS.idFromName(matchId);
  const stub = env.MATCH_ROOMS.get(roomId);
  return stub.fetch(request);
}

const worker: ExportedHandler<Env> = {
  async fetch(request: Request, env: Env, _ctx: ExecutionContext): Promise<Response> {
    const url = new URL(request.url);
    const { pathname } = url;

    if (pathname === "/health") {
      if (request.method !== "GET") {
        return errorResponse("Method not allowed", 405);
      }
      return jsonResponse<HealthResponse>({ ok: true, service: SERVICE_NAME }, 200);
    }

    if (pathname === "/bridge.html") {
      if (request.method !== "GET" && request.method !== "HEAD") {
        return errorResponse("Method not allowed", 405);
      }
      return new Response(request.method === "HEAD" ? null : BRIDGE_HTML, {
        status: 200,
        headers: {
          "Content-Type": "text/html; charset=utf-8",
          "Cache-Control": "public, max-age=300",
          "Access-Control-Allow-Origin": "*",
          "Referrer-Policy": "no-referrer",
        },
      });
    }

    if (pathname === "/v1/resolve-hash") {
      if (request.method !== "POST") {
        return errorResponse("Method not allowed", 405);
      }
      return handleResolveHash(request, env);
    }

    if (pathname === "/v1/flag") {
      if (request.method !== "POST") {
        return errorResponse("Method not allowed", 405);
      }
      return handleFlag(request, env);
    }

    const sliceMatch = SLICE_PATH_RE.exec(pathname);
    if (sliceMatch?.[1]) {
      if (request.method === "PUT") {
        return handlePutSlice(request, env, sliceMatch[1]);
      }
      if (request.method === "GET") {
        return handleGetSlice(request, env, sliceMatch[1]);
      }
      return errorResponse("Method not allowed", 405);
    }

    const matchWs = MATCH_WS_PATH_RE.exec(pathname);
    if (matchWs?.[1]) {
      if (request.method !== "GET") {
        return errorResponse("Method not allowed", 405);
      }
      return handleMatchWs(request, env, matchWs[1]);
    }

    return errorResponse("Not found", 404);
  },

  async scheduled(_controller: ScheduledController, env: Env, _ctx: ExecutionContext): Promise<void> {
    await syncGameBananaDeadlockMods(env);
  },
};

export default worker;
