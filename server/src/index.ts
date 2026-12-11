import {
  type AuthVerificationResult,
  bytesToHex,
  precheckHttpAuthHeaders,
  sha256Hex,
  verifyHttpRequestAuth,
} from "./auth";
import { BRIDGE_HTML } from "./bridge_html";
import { syncGameBananaDeadlockMods } from "./gb_sync";
import {
  buildDescriptorFromIndex,
  deleteMultipartSession,
  getGbModRecord,
  getModIndexRecord,
  getMultipartSession,
  putMultipartSession,
  r2SliceKey,
  r2StagingKey,
  recordModFlag,
  resolveFlagThresholds,
  type SliceFormat,
  toPublicModIndexEntry,
  upsertUploadedSliceIndex,
  validateSliceMagic,
} from "./index_store";
import { MatchRoom } from "./match_room";
import {
  AUTH_ACTIONS,
  AUTH_HEADER_SERVER_TIME,
  type ErrorResponse,
  type FlagResponse,
  type HealthResponse,
  MAX_JSON_BODY_BYTES,
  MAX_MULTIPART_PARTS,
  MAX_MULTIPART_PART_BYTES,
  MAX_SINGLE_PUT_BYTES,
  MAX_SLICE_BYTES,
  MIN_MULTIPART_PART_BYTES,
  type ModIndexEntry,
  type MultipartAbortResponse,
  type MultipartCompletePart,
  type MultipartInitResponse,
  type MultipartPartResponse,
  type ResolveHashResponse,
  SERVICE_NAME,
  SLICE_HEADER_HAS_AUDIO,
  SLICE_HEADER_HAS_VISUALS,
  SLICE_HEADER_HERO,
  SLICE_HEADER_NAME,
  SLICE_HEADER_NSFW,
  type UploadSliceResponse,
  getHeaderWithLegacy,
  isAllowedGameBananaUrl,
  isValidFlagReason,
  isValidHeroSlug,
  isValidMatchId,
  isValidSha256,
  sanitizeDisplayName,
  sliceDownloadRoute,
} from "./protocol";

export { MatchRoom };

export interface Env {
  MATCH_ROOMS: DurableObjectNamespace;
  MOD_SLICES: R2Bucket;
  MOD_INDEX: KVNamespace;
  NSFW_FLAG_THRESHOLD?: string;
  CHEAT_FLAG_THRESHOLD?: string;
  GAMEBANANA_GAME_ID?: string;
  GB_SYNC_MAX_KV_WRITES?: string;
}

/** Cap Worker Cache API response.clone() to <= 16 MiB so 160 MiB streams cannot tee-buffer into 128 MiB isolate RAM. */
const MAX_EDGE_CACHE_SLICE_BYTES = 16 * 1024 * 1024;

const SLICE_PATH_RE = /^\/v1\/slices\/([^/]+)$/;
const SLICE_MP_INIT_RE = /^\/v1\/slices\/([^/]+)\/multipart\/init$/;
const SLICE_MP_PART_RE = /^\/v1\/slices\/([^/]+)\/multipart\/([^/]+)\/part\/([^/]+)$/;
const SLICE_MP_COMPLETE_RE = /^\/v1\/slices\/([^/]+)\/multipart\/([^/]+)\/complete$/;
const SLICE_MP_ABORT_RE = /^\/v1\/slices\/([^/]+)\/multipart\/([^/]+)$/;
const MATCH_WS_PATH_RE = /^\/v1\/match\/([^/]+)\/ws$/;
const SESSION_ID_RE = /^[0-9a-f]{32}$/;

// ---------------------------------------------------------------------------
// In-isolate fixed-window rate limiter & IP prefix bucketing
// ---------------------------------------------------------------------------

interface RateLimitBucketConfig {
  limit: number;
  windowMs: number;
}

const RATE_LIMITS = {
  resolve_hash: { limit: 360, windowMs: 60_000 },
  flag: { limit: 30, windowMs: 60_000 },
  upload: { limit: 120, windowMs: 60_000 },
  get_slice: { limit: 240, windowMs: 60_000 },
  match_ws: { limit: 60, windowMs: 60_000 },
} as const satisfies Record<string, RateLimitBucketConfig>;

type RateLimitRoute = keyof typeof RATE_LIMITS;

interface RateLimitEntry {
  windowStartMs: number;
  count: number;
}

const MAX_RATE_LIMIT_ENTRIES = 4096;
const rateLimitStore = new Map<string, RateLimitEntry>();

/** Resets in-isolate rate limiter state (for deterministic unit tests). */
export function resetRateLimiter(): void {
  rateLimitStore.clear();
}

function extractClientIp(request: Request): string | null {
  const cfIp = request.headers.get("CF-Connecting-IP")?.trim();
  if (cfIp) {
    return cfIp;
  }
  const xff = request.headers.get("X-Forwarded-For")?.trim();
  if (xff) {
    const first = xff.split(",")[0]?.trim();
    if (first) {
      return first;
    }
  }
  return null;
}

function parseIpv4Octets(raw: string): [number, number, number, number] | null {
  const parts = raw.split(".");
  if (parts.length !== 4) {
    return null;
  }
  const nums: number[] = [];
  for (const p of parts) {
    if (!/^\d{1,3}$/.test(p)) {
      return null;
    }
    const n = Number.parseInt(p, 10);
    if (n < 0 || n > 255) {
      return null;
    }
    nums.push(n);
  }
  return [nums[0]!, nums[1]!, nums[2]!, nums[3]!];
}

function normalizeIpToPrefix(rawIp: string): string {
  let cleaned = rawIp.trim();
  if (cleaned.startsWith("[") && cleaned.endsWith("]")) {
    cleaned = cleaned.slice(1, -1);
  }
  const zoneIdx = cleaned.indexOf("%");
  if (zoneIdx !== -1) {
    cleaned = cleaned.slice(0, zoneIdx);
  }

  const v4 = parseIpv4Octets(cleaned);
  if (v4) {
    return `v4:${v4[0]}.${v4[1]}.${v4[2]}.0/24`;
  }

  // Handle IPv6 (including :: compression and IPv4-mapped ::ffff:a.b.c.d).
  if (cleaned.includes(":")) {
    const lower = cleaned.toLowerCase();
    const mappedMatch = /^::ffff:(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})$/.exec(lower);
    if (mappedMatch?.[1]) {
      const mappedV4 = parseIpv4Octets(mappedMatch[1]);
      if (mappedV4) {
        return `v4:${mappedV4[0]}.${mappedV4[1]}.${mappedV4[2]}.0/24`;
      }
    }

    // Expand :: into full 8-hextet form to extract canonical /48 prefix.
    let working = lower;
    const lastColon = working.lastIndexOf(":");
    if (lastColon !== -1 && working.slice(lastColon + 1).includes(".")) {
      const tailV4 = parseIpv4Octets(working.slice(lastColon + 1));
      if (tailV4) {
        const hi = ((tailV4[0] << 8) | tailV4[1]).toString(16);
        const lo = ((tailV4[2] << 8) | tailV4[3]).toString(16);
        working = `${working.slice(0, lastColon)}:${hi}:${lo}`;
      }
    }

    const halves = working.split("::");
    if (halves.length <= 2) {
      const left = halves[0] ? halves[0].split(":").filter(Boolean) : [];
      const right = halves[1] ? halves[1].split(":").filter(Boolean) : [];
      const missing = halves.length === 2 ? 8 - (left.length + right.length) : 0;
      if (missing >= 0 && left.length + right.length + missing === 8) {
        const full = [...left, ...Array<string>(missing).fill("0"), ...right];
        if (full.every((h) => /^[0-9a-f]{1,4}$/.test(h))) {
          const padded = full.map((h) => h.padStart(4, "0"));
          // Normalize hex IPv4-mapped IPv6 (`::ffff:XXXX:YYYY`) identically to IPv4 /24.
          if (
            padded[0] === "0000" &&
            padded[1] === "0000" &&
            padded[2] === "0000" &&
            padded[3] === "0000" &&
            padded[4] === "0000" &&
            padded[5] === "ffff"
          ) {
            const hi = Number.parseInt(padded[6]!, 16);
            const lo = Number.parseInt(padded[7]!, 16);
            return `v4:${(hi >> 8) & 0xff}.${hi & 0xff}.${(lo >> 8) & 0xff}.0/24`;
          }
          const prefix = padded.slice(0, 3).join(":");
          return `v6:${prefix}::/48`;
        }
      }
    }
  }

  return `raw:${cleaned.slice(0, 64)}`;
}

async function deriveReporterIpBucket(request: Request): Promise<string | null> {
  const ip = extractClientIp(request);
  if (!ip) {
    return null;
  }
  const prefix = normalizeIpToPrefix(ip);
  const hash = await sha256Hex(`glamour:ip-bucket:v1:${prefix}`);
  return hash.slice(0, 32);
}

function checkRateLimit(
  request: Request,
  route: RateLimitRoute,
  nowMs = Date.now(),
): { ok: true } | { ok: false; retryAfterSeconds: number } {
  const cfg = RATE_LIMITS[route];
  const clientIp = extractClientIp(request);
  // Use /24 & /48 subnet bucketing for /v1/flag (Sybil defense), and exact client IP for
  // normal gameplay routes so players sharing a CGNAT/campus ISP block do not throttle each other.
  const clientKey = clientIp
    ? route === "flag"
      ? normalizeIpToPrefix(clientIp)
      : clientIp.toLowerCase()
    : "no-ip";
  const key = `${route}:${clientKey}`;

  if (rateLimitStore.size >= MAX_RATE_LIMIT_ENTRIES && !rateLimitStore.has(key)) {
    for (const [entryKey, entry] of rateLimitStore) {
      if (nowMs - entry.windowStartMs >= cfg.windowMs) {
        rateLimitStore.delete(entryKey);
      }
    }
    if (rateLimitStore.size >= MAX_RATE_LIMIT_ENTRIES) {
      const oldestKey = rateLimitStore.keys().next().value;
      if (oldestKey !== undefined) {
        rateLimitStore.delete(oldestKey);
      }
    }
  }

  const existing = rateLimitStore.get(key);
  if (!existing || nowMs - existing.windowStartMs >= cfg.windowMs) {
    rateLimitStore.set(key, { windowStartMs: nowMs, count: 1 });
    return { ok: true };
  }

  if (existing.count >= cfg.limit) {
    const remainingMs = Math.max(1000, cfg.windowMs - (nowMs - existing.windowStartMs));
    return { ok: false, retryAfterSeconds: Math.ceil(remainingMs / 1000) };
  }

  existing.count++;
  return { ok: true };
}

function rateLimitResponse(retryAfterSeconds: number): Response {
  return jsonResponse<ErrorResponse>({ error: "Rate limit exceeded" }, 429, {
    "Retry-After": String(retryAfterSeconds),
  });
}

// ---------------------------------------------------------------------------
// Response & security header helpers
// ---------------------------------------------------------------------------

function jsonResponse<T>(body: T, status = 200, extraHeaders?: Record<string, string>): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      ...extraHeaders,
    },
  });
}

function errorResponse(
  message: string,
  status: number,
  extraHeaders?: Record<string, string>,
): Response {
  return jsonResponse<ErrorResponse>({ error: message }, status, extraHeaders);
}

function authErrorResponse(auth: Extract<AuthVerificationResult, { ok: false }> | { ok: false; status: 401; error: string }): Response {
  const extraHeaders: Record<string, string> | undefined =
    auth.status === 401
      ? { [AUTH_HEADER_SERVER_TIME]: String(Math.floor(Date.now() / 1000)) }
      : undefined;
  return errorResponse(auth.error, auth.status, extraHeaders);
}

let cachedBridgeCsp: string | null = null;

async function getBridgeCsp(): Promise<string> {
  if (cachedBridgeCsp !== null) {
    return cachedBridgeCsp;
  }
  const scriptMatch = /<script>([\s\S]*?)<\/script>/i.exec(BRIDGE_HTML);
  if (scriptMatch?.[1] !== undefined) {
    const encoded = new TextEncoder().encode(scriptMatch[1]);
    const view =
      encoded.buffer instanceof ArrayBuffer
        ? new Uint8Array(encoded.buffer, encoded.byteOffset, encoded.byteLength)
        : new Uint8Array(encoded);
    const digest = await crypto.subtle.digest("SHA-256", view);
    const hashBytes = new Uint8Array(digest);
    let binary = "";
    for (let i = 0; i < hashBytes.length; i++) {
      binary += String.fromCharCode(hashBytes[i]!);
    }
    const b64 = btoa(binary);
    cachedBridgeCsp = `default-src 'none'; script-src 'sha256-${b64}'; connect-src http://127.0.0.1:* ws://127.0.0.1:*; frame-ancestors 'none'; base-uri 'none'; form-action 'none'`;
  } else {
    cachedBridgeCsp =
      "default-src 'none'; script-src 'unsafe-inline'; connect-src http://127.0.0.1:* ws://127.0.0.1:*; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
  }
  return cachedBridgeCsp;
}

function sliceDownloadHeaders(
  normalizedSha256: string,
  contentType: string,
  contentLength?: number,
): Record<string, string> {
  return {
    "Content-Type": contentType,
    ...(contentLength !== undefined ? { "Content-Length": String(contentLength) } : {}),
    "Cache-Control": "public, max-age=31536000, immutable",
    ETag: `"${normalizedSha256}"`,
    "X-Content-Type-Options": "nosniff",
    "Content-Disposition": `attachment; filename="${normalizedSha256}.bin"`,
    "Content-Security-Policy": "default-src 'none'; sandbox",
  };
}

function generateSessionId(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return bytesToHex(bytes);
}

type ReadBodyResult =
  | { ok: true; bytes: Uint8Array }
  | { ok: false; status: 413; error: string };

async function readBodyWithLimit(request: Request, maxBytes: number): Promise<ReadBodyResult> {
  const contentLengthRaw = request.headers.get("Content-Length");
  let declaredLength: number | null = null;
  if (contentLengthRaw !== null && /^\d+$/.test(contentLengthRaw.trim())) {
    declaredLength = Number.parseInt(contentLengthRaw.trim(), 10);
    if (declaredLength > maxBytes) {
      return { ok: false, status: 413, error: `Payload exceeds ${maxBytes} byte limit` };
    }
  }

  if (!request.body) {
    return { ok: true, bytes: new Uint8Array(0) };
  }

  const reader = request.body.getReader();

  // Only pre-allocate when Content-Length is small (<= 1 MiB) so a spoofed Content-Length
  // header on a tiny/empty body cannot allocate up to 32 MiB and OOM the 128 MiB Worker isolate.
  const MAX_PREALLOC_BYTES = 1024 * 1024;
  if (declaredLength !== null && declaredLength > 0 && declaredLength <= MAX_PREALLOC_BYTES) {
    const prealloc = new Uint8Array(declaredLength);
    let offset = 0;
    let overflowChunks: Uint8Array[] | null = null;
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
        if (overflowChunks === null && offset + value.byteLength <= declaredLength) {
          prealloc.set(value, offset);
          offset += value.byteLength;
        } else {
          if (overflowChunks === null) {
            overflowChunks = offset > 0 ? [prealloc.subarray(0, offset)] : [];
          }
          overflowChunks.push(value);
        }
      }
    } finally {
      reader.releaseLock();
    }

    if (overflowChunks === null) {
      return {
        ok: true,
        bytes: offset === declaredLength ? prealloc : prealloc.subarray(0, offset),
      };
    }

    const out = new Uint8Array(total);
    let outOffset = 0;
    for (const chunk of overflowChunks) {
      out.set(chunk, outOffset);
      outOffset += chunk.byteLength;
    }
    return { ok: true, bytes: out };
  }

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

  if (chunks.length === 0) {
    return { ok: true, bytes: new Uint8Array(0) };
  }
  if (chunks.length === 1) {
    return { ok: true, bytes: chunks[0]! };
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

function extractSliceMetadataHeaders(request: Request): {
  heroSlug?: string;
  displayName?: string;
  hasVisuals: boolean;
  hasAudio: boolean;
  uploaderNsfw: boolean;
} {
  const rawHero = getHeaderWithLegacy(request.headers, SLICE_HEADER_HERO)?.trim();
  const heroSlug = rawHero && isValidHeroSlug(rawHero) ? rawHero.toLowerCase() : undefined;
  const rawName = getHeaderWithLegacy(request.headers, SLICE_HEADER_NAME);
  const displayName =
    rawName && rawName.trim().length > 0 ? sanitizeDisplayName(rawName, 64) : undefined;
  const hasVisuals = parseBoolHeader(
    getHeaderWithLegacy(request.headers, SLICE_HEADER_HAS_VISUALS),
    true,
  );
  const hasAudio = parseBoolHeader(
    getHeaderWithLegacy(request.headers, SLICE_HEADER_HAS_AUDIO),
    false,
  );
  const uploaderNsfw = parseBoolHeader(
    getHeaderWithLegacy(request.headers, SLICE_HEADER_NSFW),
    false,
  );
  return {
    ...(heroSlug ? { heroSlug } : {}),
    ...(displayName ? { displayName } : {}),
    hasVisuals,
    hasAudio,
    uploaderNsfw,
  };
}

function decodeUploadId(raw: string): string | null {
  try {
    const decoded = decodeURIComponent(raw).trim().toLowerCase();
    if (!SESSION_ID_RE.test(decoded)) {
      return null;
    }
    return decoded;
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------------------
// Route handlers
// ---------------------------------------------------------------------------

async function handleResolveHash(request: Request, env: Env): Promise<Response> {
  const rl = checkRateLimit(request, "resolve_hash");
  if (!rl.ok) {
    return rateLimitResponse(rl.retryAfterSeconds);
  }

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

  const normalizedSha256 = sha256.toLowerCase();
  const record = await getModIndexRecord(env.MOD_INDEX, normalizedSha256);
  if (!record) {
    return jsonResponse<ResolveHashResponse>({ found: false }, 200);
  }

  // Always verify the R2 object actually exists unless the record is blocked or has a clean,
  // verified direct GameBanana download URL (so unbacked flag-only stubs, avPending GB files,
  // and orphaned R2 records self-heal via upload instead of blackholing peers).
  // Blocked records still return found:true with blocked:true so clients never waste upload bandwidth.
  const hasDirectCleanGbUrl =
    record.source === "gamebanana" &&
    record.avPending !== true &&
    record.downloadUrl !== undefined &&
    isAllowedGameBananaUrl(record.downloadUrl);
  const requiresR2Verification = !record.blocked && !hasDirectCleanGbUrl;
  if (requiresR2Verification) {
    const head = await env.MOD_SLICES.head(r2SliceKey(normalizedSha256));
    if (!head) {
      return jsonResponse<ResolveHashResponse>({ found: false }, 200);
    }
  }

  const publicEntry: ModIndexEntry =
    !record.blocked && record.source === "gamebanana" && !hasDirectCleanGbUrl
      ? {
          ...toPublicModIndexEntry(record),
          source: "r2",
          downloadUrl: sliceDownloadRoute(normalizedSha256),
          verifiedSfw: false,
        }
      : toPublicModIndexEntry(record);

  return jsonResponse<ResolveHashResponse>(
    {
      found: true,
      entry: publicEntry,
    },
    200,
  );
}

async function handlePutSlice(request: Request, env: Env, rawSha256: string): Promise<Response> {
  const rl = checkRateLimit(request, "upload");
  if (!rl.ok) {
    return rateLimitResponse(rl.retryAfterSeconds);
  }

  if (!isValidSha256(rawSha256)) {
    return errorResponse("Invalid sha256 path parameter", 400);
  }
  const expectedSha256 = rawSha256.toLowerCase();

  // Check Content-Length before verifying or buffering oversized bodies.
  const contentLengthRaw = request.headers.get("Content-Length");
  if (contentLengthRaw !== null && /^\d+$/.test(contentLengthRaw.trim())) {
    if (Number.parseInt(contentLengthRaw.trim(), 10) > MAX_SINGLE_PUT_BYTES) {
      return errorResponse(
        `Slice exceeds ${MAX_SINGLE_PUT_BYTES / (1024 * 1024)} MiB single-PUT limit (use multipart upload)`,
        413,
      );
    }
  }

  // Verify auth BEFORE reading request body.
  const auth = await verifyHttpRequestAuth(request, AUTH_ACTIONS.PUT_SLICE, expectedSha256);
  if (!auth.ok) {
    return authErrorResponse(auth);
  }

  // Reject blocked slices BEFORE reading request body.
  const existingIndex = await getModIndexRecord(env.MOD_INDEX, expectedSha256);
  if (existingIndex?.blocked) {
    return errorResponse("Slice is blocked", 403);
  }

  const bodyRead = await readBodyWithLimit(request, MAX_SINGLE_PUT_BYTES);
  if (!bodyRead.ok) {
    return errorResponse(
      `Slice exceeds ${MAX_SINGLE_PUT_BYTES / (1024 * 1024)} MiB single-PUT limit (use multipart upload)`,
      413,
    );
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

  const objectKey = r2SliceKey(expectedSha256);
  const existingHead = await env.MOD_SLICES.head(objectKey);
  let deduplicated = existingHead !== null;

  if (!deduplicated) {
    const putResult = await env.MOD_SLICES.put(objectKey, bodyBytes, {
      onlyIf: { etagDoesNotMatch: "*" },
      httpMetadata: {
        contentType: "application/octet-stream",
      },
      customMetadata: {
        sha256: expectedSha256,
        format: sliceFormat,
        uploaderDeviceId: auth.deviceId,
      },
    });
    if (putResult === null) {
      deduplicated = true;
    }
  }

  const meta = extractSliceMetadataHeaders(request);
  const thresholds = resolveFlagThresholds(env);
  const storedRecord = await upsertUploadedSliceIndex(
    env.MOD_INDEX,
    expectedSha256,
    {
      ...meta,
      byteSize: bodyBytes.byteLength,
      // Duplicate/re-uploaders must NEVER mutate sourceNsfw; require /v1/flag.
      allowNsfwMutation: !deduplicated,
    },
    thresholds,
  );

  const entry = toPublicModIndexEntry(storedRecord);
  const descriptor = buildDescriptorFromIndex(entry, {
    ...(meta.heroSlug ? { heroSlug: meta.heroSlug } : {}),
    ...(meta.displayName ? { displayName: meta.displayName } : {}),
    byteSize: bodyBytes.byteLength,
    hasVisuals: meta.hasVisuals,
    hasAudio: meta.hasAudio,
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

type StreamVerifyResult =
  | { ok: true; sha256: string; format: SliceFormat; totalBytes: number }
  | { ok: false; status: 400 | 413; error: string };

/**
 * Verifies the magic header and full SHA-256 of an assembled R2 slice without buffering
 * the entire payload in Worker RAM (streams directly through Cloudflare `crypto.DigestStream`
 * in workerd, with a bounded fallback for Node.js unit tests).
 */
async function verifyAssembledSliceStream(
  stream: ReadableStream,
  maxBytes: number,
): Promise<StreamVerifyResult> {
  const magicBuf = new Uint8Array(4);
  let magicFilled = 0;
  let totalBytes = 0;

  const DigestStreamCtor = (
    crypto as unknown as { DigestStream?: typeof DigestStream }
  ).DigestStream;

  if (typeof DigestStreamCtor === "function") {
    const digestStream = new DigestStreamCtor("SHA-256");
    // Prevent unhandled promise rejection in workerd if the pipeline aborts or errors early.
    digestStream.digest.catch(() => undefined);

    let oversized = false;
    const inspectStream = new TransformStream<Uint8Array, Uint8Array>({
      transform(chunk, controller) {
        const view =
          chunk instanceof Uint8Array
            ? chunk
            : new Uint8Array(chunk as ArrayBufferLike);
        totalBytes += view.byteLength;
        if (totalBytes > maxBytes) {
          oversized = true;
          controller.error(new Error("OVERSIZED"));
          return;
        }
        if (magicFilled < 4) {
          const take = Math.min(4 - magicFilled, view.byteLength);
          magicBuf.set(view.subarray(0, take), magicFilled);
          magicFilled += take;
        }
        controller.enqueue(view);
      },
    });

    try {
      await (stream as ReadableStream<Uint8Array>).pipeThrough(inspectStream).pipeTo(digestStream);
    } catch {
      if (oversized) {
        return { ok: false, status: 413, error: `Slice exceeds ${maxBytes} byte limit` };
      }
      return { ok: false, status: 400, error: "Failed to read assembled slice stream" };
    }

    if (magicFilled < 4) {
      return { ok: false, status: 400, error: "Slice body too small" };
    }
    const format = validateSliceMagic(magicBuf);
    if (!format) {
      return {
        ok: false,
        status: 400,
        error: "Invalid slice format: expected VPK (0x55AA1234) or SYNC header",
      };
    }
    const digestBuf = await digestStream.digest;
    return {
      ok: true,
      sha256: bytesToHex(new Uint8Array(digestBuf)),
      format,
      totalBytes,
    };
  }

  // Fallback for Node.js Vitest runtime where `crypto.DigestStream` is absent.
  const reader = (stream as ReadableStream<Uint8Array>).getReader();
  const chunks: Uint8Array[] = [];
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      if (!value || value.byteLength === 0) {
        continue;
      }
      totalBytes += value.byteLength;
      if (totalBytes > maxBytes) {
        await reader.cancel();
        return { ok: false, status: 413, error: `Slice exceeds ${maxBytes} byte limit` };
      }
      if (magicFilled < 4) {
        const take = Math.min(4 - magicFilled, value.byteLength);
        magicBuf.set(value.subarray(0, take), magicFilled);
        magicFilled += take;
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }

  if (magicFilled < 4) {
    return { ok: false, status: 400, error: "Slice body too small" };
  }
  const format = validateSliceMagic(magicBuf);
  if (!format) {
    return {
      ok: false,
      status: 400,
      error: "Invalid slice format: expected VPK (0x55AA1234) or SYNC header",
    };
  }

  const all = new Uint8Array(totalBytes);
  let offset = 0;
  for (const chunk of chunks) {
    all.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return {
    ok: true,
    sha256: await sha256Hex(all),
    format,
    totalBytes,
  };
}

async function handleMultipartInit(
  request: Request,
  env: Env,
  rawSha256: string,
): Promise<Response> {
  const rl = checkRateLimit(request, "upload");
  if (!rl.ok) {
    return rateLimitResponse(rl.retryAfterSeconds);
  }

  if (!isValidSha256(rawSha256)) {
    return errorResponse("Invalid sha256 path parameter", 400);
  }
  const expectedSha256 = rawSha256.toLowerCase();

  // Pre-check auth header syntax and replay window before buffering request body.
  const precheck = await precheckHttpAuthHeaders(request);
  if (!precheck.ok) {
    return authErrorResponse(precheck);
  }

  const bodyRead = await readBodyWithLimit(request, MAX_JSON_BODY_BYTES);
  if (!bodyRead.ok) {
    return errorResponse(bodyRead.error, bodyRead.status);
  }

  // Bind both :sha256 and raw request body SHA-256 into multipart_init signature.
  const bodySha256 = await sha256Hex(bodyRead.bytes);
  const authPayload = await sha256Hex(`${expectedSha256}:${bodySha256}`);
  const auth = await verifyHttpRequestAuth(request, AUTH_ACTIONS.MULTIPART_INIT, authPayload);
  if (!auth.ok) {
    return authErrorResponse(auth);
  }

  let declaredTotalBytes: number | undefined;
  if (bodyRead.bytes.byteLength > 0) {
    let parsed: unknown;
    try {
      parsed = JSON.parse(new TextDecoder().decode(bodyRead.bytes));
    } catch {
      return errorResponse("Invalid JSON body", 400);
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return errorResponse("Expected JSON object", 400);
    }
    const rawTotal = (parsed as Record<string, unknown>).totalBytes;
    if (rawTotal !== undefined) {
      if (typeof rawTotal !== "number" || !Number.isInteger(rawTotal) || rawTotal < 4) {
        return errorResponse("Invalid totalBytes", 400);
      }
      if (rawTotal > MAX_SLICE_BYTES) {
        return errorResponse(
          `Slice exceeds ${MAX_SLICE_BYTES / (1024 * 1024)} MiB limit`,
          413,
        );
      }
      declaredTotalBytes = rawTotal;
    }
  }

  const existingIndex = await getModIndexRecord(env.MOD_INDEX, expectedSha256);
  if (existingIndex?.blocked) {
    return errorResponse("Slice is blocked", 403);
  }

  const meta = extractSliceMetadataHeaders(request);
  const objectKey = r2SliceKey(expectedSha256);
  const existingHead = await env.MOD_SLICES.head(objectKey);
  if (existingHead !== null) {
    const thresholds = resolveFlagThresholds(env);
    const storedRecord = await upsertUploadedSliceIndex(
      env.MOD_INDEX,
      expectedSha256,
      {
        ...meta,
        byteSize: existingHead.size,
        // Never allow a re-uploader on a deduplicated object to mutate sourceNsfw.
        allowNsfwMutation: false,
      },
      thresholds,
    );
    const entry = toPublicModIndexEntry(storedRecord);
    const descriptor = buildDescriptorFromIndex(entry, {
      ...(meta.heroSlug ? { heroSlug: meta.heroSlug } : {}),
      ...(meta.displayName ? { displayName: meta.displayName } : {}),
      byteSize: existingHead.size,
      hasVisuals: meta.hasVisuals,
      hasAudio: meta.hasAudio,
    });
    return jsonResponse<MultipartInitResponse>(
      {
        deduplicated: true,
        descriptor,
        entry,
      },
      200,
    );
  }

  // Stage multipart uploads under a private per-session key so unverified bytes are never live.
  const sessionId = generateSessionId();
  const stagingKey = r2StagingKey(sessionId);

  let mpu: R2MultipartUpload;
  try {
    mpu = await env.MOD_SLICES.createMultipartUpload(stagingKey, {
      httpMetadata: {
        contentType: "application/octet-stream",
      },
      customMetadata: {
        sha256: expectedSha256,
        uploaderDeviceId: auth.deviceId,
      },
    });
  } catch {
    return errorResponse("Failed to initialize multipart upload", 502);
  }

  try {
    await putMultipartSession(env.MOD_INDEX, {
      uploadId: sessionId,
      r2UploadId: mpu.uploadId,
      stagingKey,
      sha256: expectedSha256,
      deviceId: auth.deviceId,
      ...meta,
      ...(declaredTotalBytes !== undefined ? { totalBytes: declaredTotalBytes } : {}),
      createdAt: new Date().toISOString(),
    });
  } catch {
    await mpu.abort().catch(() => undefined);
    return errorResponse("Failed to persist multipart upload session", 503);
  }

  return jsonResponse<MultipartInitResponse>(
    {
      deduplicated: false,
      uploadId: sessionId,
      maxPartBytes: MAX_MULTIPART_PART_BYTES,
      minPartBytes: MIN_MULTIPART_PART_BYTES,
      maxSliceBytes: MAX_SLICE_BYTES,
    },
    201,
  );
}

async function handleMultipartPart(
  request: Request,
  env: Env,
  rawSha256: string,
  rawUploadId: string,
  rawPartNumber: string,
): Promise<Response> {
  const rl = checkRateLimit(request, "upload");
  if (!rl.ok) {
    return rateLimitResponse(rl.retryAfterSeconds);
  }

  if (!isValidSha256(rawSha256)) {
    return errorResponse("Invalid sha256 path parameter", 400);
  }
  const expectedSha256 = rawSha256.toLowerCase();

  const uploadId = decodeUploadId(rawUploadId);
  if (!uploadId) {
    return errorResponse("Invalid uploadId", 400);
  }

  if (!/^\d+$/.test(rawPartNumber)) {
    return errorResponse("Invalid partNumber", 400);
  }
  const partNumber = Number.parseInt(rawPartNumber, 10);
  if (partNumber < 1 || partNumber > MAX_MULTIPART_PARTS) {
    return errorResponse(`partNumber must be between 1 and ${MAX_MULTIPART_PARTS}`, 400);
  }

  // Enforce per-part size cap before buffering (20 parts × 8 MiB = 160 MiB hard ceiling with
  // zero per-part KV writes, avoiding Cloudflare KV's 1 write/sec/key limit on fast uplinks).
  const contentLengthRaw = request.headers.get("Content-Length");
  if (contentLengthRaw !== null && /^\d+$/.test(contentLengthRaw.trim())) {
    const declaredPartLen = Number.parseInt(contentLengthRaw.trim(), 10);
    if (declaredPartLen > MAX_MULTIPART_PART_BYTES) {
      return errorResponse(
        `Multipart part exceeds ${MAX_MULTIPART_PART_BYTES / (1024 * 1024)} MiB limit`,
        413,
      );
    }
  }

  // Validate auth header syntax/window AND verify multipart session ownership BEFORE reading body!
  const precheck = await precheckHttpAuthHeaders(request);
  if (!precheck.ok) {
    return authErrorResponse(precheck);
  }

  const session = await getMultipartSession(env.MOD_INDEX, uploadId);
  if (!session) {
    return errorResponse("Multipart upload session not found or expired", 404);
  }
  if (session.sha256 !== expectedSha256 || session.deviceId !== precheck.deviceId) {
    return errorResponse("Multipart upload session mismatch", 403);
  }

  const bodyRead = await readBodyWithLimit(request, MAX_MULTIPART_PART_BYTES);
  if (!bodyRead.ok) {
    return errorResponse(
      `Multipart part exceeds ${MAX_MULTIPART_PART_BYTES / (1024 * 1024)} MiB limit`,
      413,
    );
  }
  const partBytes = bodyRead.bytes;
  if (partBytes.byteLength === 0) {
    return errorResponse("Multipart part body cannot be empty", 400);
  }

  const partSha256 = await sha256Hex(partBytes);
  const authPayload = await sha256Hex(`${expectedSha256}:${uploadId}:${partNumber}:${partSha256}`);
  const auth = await verifyHttpRequestAuth(request, AUTH_ACTIONS.MULTIPART_PART, authPayload);
  if (!auth.ok) {
    return authErrorResponse(auth);
  }

  if (partNumber === 1 && !validateSliceMagic(partBytes)) {
    return errorResponse("Invalid slice format: expected VPK (0x55AA1234) or SYNC header", 400);
  }

  const mpu = env.MOD_SLICES.resumeMultipartUpload(session.stagingKey, session.r2UploadId);
  let uploaded: R2UploadedPart;
  try {
    uploaded = await mpu.uploadPart(partNumber, partBytes);
  } catch (err) {
    const msg = err instanceof Error ? err.message : "";
    if (/NoSuchUpload/i.test(msg)) {
      return errorResponse("Multipart upload session not found in storage", 404);
    }
    return errorResponse("Failed to upload multipart part", 502);
  }

  return jsonResponse<MultipartPartResponse>(
    {
      partNumber: uploaded.partNumber,
      etag: uploaded.etag,
      byteSize: partBytes.byteLength,
    },
    200,
  );
}

async function handleMultipartComplete(
  request: Request,
  env: Env,
  rawSha256: string,
  rawUploadId: string,
): Promise<Response> {
  const rl = checkRateLimit(request, "upload");
  if (!rl.ok) {
    return rateLimitResponse(rl.retryAfterSeconds);
  }

  if (!isValidSha256(rawSha256)) {
    return errorResponse("Invalid sha256 path parameter", 400);
  }
  const expectedSha256 = rawSha256.toLowerCase();

  const uploadId = decodeUploadId(rawUploadId);
  if (!uploadId) {
    return errorResponse("Invalid uploadId", 400);
  }

  const precheck = await precheckHttpAuthHeaders(request);
  if (!precheck.ok) {
    return authErrorResponse(precheck);
  }

  const bodyRead = await readBodyWithLimit(request, MAX_JSON_BODY_BYTES);
  if (!bodyRead.ok) {
    return errorResponse(bodyRead.error, bodyRead.status);
  }

  // Bind :sha256, :uploadId, and raw JSON body SHA-256 into multipart_complete signature.
  const bodySha256 = await sha256Hex(bodyRead.bytes);
  const authPayload = await sha256Hex(`${expectedSha256}:${uploadId}:${bodySha256}`);
  const auth = await verifyHttpRequestAuth(request, AUTH_ACTIONS.MULTIPART_COMPLETE, authPayload);
  if (!auth.ok) {
    return authErrorResponse(auth);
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

  const rawParts = (parsed as Record<string, unknown>).parts;
  if (
    !Array.isArray(rawParts) ||
    rawParts.length === 0 ||
    rawParts.length > MAX_MULTIPART_PARTS
  ) {
    return errorResponse("Invalid multipart parts list", 400);
  }

  const parts: MultipartCompletePart[] = [];
  for (const item of rawParts) {
    if (!item || typeof item !== "object" || Array.isArray(item)) {
      return errorResponse("Invalid multipart part entry", 400);
    }
    const p = item as Record<string, unknown>;
    if (
      typeof p.partNumber !== "number" ||
      !Number.isInteger(p.partNumber) ||
      p.partNumber < 1 ||
      p.partNumber > MAX_MULTIPART_PARTS ||
      typeof p.etag !== "string" ||
      p.etag.trim().length === 0 ||
      p.etag.length > 256
    ) {
      return errorResponse("Invalid multipart partNumber or etag", 400);
    }
    parts.push({ partNumber: p.partNumber, etag: p.etag });
  }
  parts.sort((a, b) => a.partNumber - b.partNumber);
  for (let i = 0; i < parts.length; i++) {
    if (parts[i]!.partNumber !== i + 1) {
      return errorResponse("Multipart parts must be contiguous starting at 1", 400);
    }
  }

  const session = await getMultipartSession(env.MOD_INDEX, uploadId);
  if (!session) {
    return errorResponse("Multipart upload session not found or expired", 404);
  }
  if (session.sha256 !== expectedSha256 || session.deviceId !== auth.deviceId) {
    return errorResponse("Multipart upload session mismatch", 403);
  }

  const objectKey = r2SliceKey(expectedSha256);
  const mpu = env.MOD_SLICES.resumeMultipartUpload(session.stagingKey, session.r2UploadId);

  const existingIndex = await getModIndexRecord(env.MOD_INDEX, expectedSha256);
  if (existingIndex?.blocked) {
    await mpu.abort().catch(() => undefined);
    await env.MOD_SLICES.delete(session.stagingKey).catch(() => undefined);
    await deleteMultipartSession(env.MOD_INDEX, uploadId);
    return errorResponse("Slice is blocked", 403);
  }

  const existingHead = await env.MOD_SLICES.head(objectKey);
  if (existingHead !== null) {
    await mpu.abort().catch(() => undefined);
    await env.MOD_SLICES.delete(session.stagingKey).catch(() => undefined);
    await deleteMultipartSession(env.MOD_INDEX, uploadId);
    const thresholds = resolveFlagThresholds(env);
    const storedRecord = await upsertUploadedSliceIndex(
      env.MOD_INDEX,
      expectedSha256,
      {
        ...(session.heroSlug ? { heroSlug: session.heroSlug } : {}),
        ...(session.displayName ? { displayName: session.displayName } : {}),
        byteSize: existingHead.size,
        hasVisuals: session.hasVisuals,
        hasAudio: session.hasAudio,
        uploaderNsfw: session.uploaderNsfw,
        allowNsfwMutation: false,
      },
      thresholds,
    );
    const entry = toPublicModIndexEntry(storedRecord);
    const descriptor = buildDescriptorFromIndex(entry, {
      ...(session.heroSlug ? { heroSlug: session.heroSlug } : {}),
      ...(session.displayName ? { displayName: session.displayName } : {}),
      byteSize: existingHead.size,
      hasVisuals: session.hasVisuals,
      hasAudio: session.hasAudio,
    });
    return jsonResponse<UploadSliceResponse>({ deduplicated: true, descriptor, entry }, 200);
  }

  let stagingAssembled = false;
  try {
    let completedObj: R2Object;
    try {
      completedObj = await mpu.complete(parts);
      stagingAssembled = true;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      const isPermanentClientError =
        /InvalidPart|InvalidPartOrder|EntityTooSmall|NoSuchUpload|MalformedXML|etag|part/i.test(msg);
      if (isPermanentClientError) {
        await mpu.abort().catch(() => undefined);
        await deleteMultipartSession(env.MOD_INDEX, uploadId);
        return errorResponse("Failed to complete multipart upload", 400);
      }
      return errorResponse("Temporary storage error completing multipart upload; please retry", 503);
    }

    if (completedObj.size < 4 || completedObj.size > MAX_SLICE_BYTES) {
      await deleteMultipartSession(env.MOD_INDEX, uploadId);
      return errorResponse(
        completedObj.size > MAX_SLICE_BYTES
          ? `Slice exceeds ${MAX_SLICE_BYTES / (1024 * 1024)} MiB limit`
          : "Slice body too small",
        completedObj.size > MAX_SLICE_BYTES ? 413 : 400,
      );
    }

    const assembled = await env.MOD_SLICES.get(session.stagingKey);
    if (!assembled) {
      await deleteMultipartSession(env.MOD_INDEX, uploadId);
      return errorResponse("Assembled slice missing in storage", 500);
    }

    const verified = await verifyAssembledSliceStream(assembled.body, MAX_SLICE_BYTES);
    if (!verified.ok) {
      await deleteMultipartSession(env.MOD_INDEX, uploadId);
      return errorResponse(verified.error, verified.status);
    }

    if (verified.sha256 !== expectedSha256) {
      await deleteMultipartSession(env.MOD_INDEX, uploadId);
      return errorResponse("Uploaded bytes SHA-256 does not match URL hash", 400);
    }

    // Stream-copy verified bytes from private staging key into live slices/<sha256> atomically.
    const copySource = await env.MOD_SLICES.get(session.stagingKey);
    if (!copySource) {
      await deleteMultipartSession(env.MOD_INDEX, uploadId);
      return errorResponse("Assembled slice missing in storage", 500);
    }

    let deduplicated = false;
    const putResult = await env.MOD_SLICES.put(objectKey, copySource.body, {
      onlyIf: { etagDoesNotMatch: "*" },
      httpMetadata: {
        contentType: "application/octet-stream",
      },
      customMetadata: {
        sha256: expectedSha256,
        format: verified.format,
        uploaderDeviceId: auth.deviceId,
      },
    });
    if (putResult === null) {
      deduplicated = true;
      if (!copySource.body.locked) {
        await copySource.body.cancel().catch(() => undefined);
      }
    }

    await deleteMultipartSession(env.MOD_INDEX, uploadId);

    const thresholds = resolveFlagThresholds(env);
    const storedRecord = await upsertUploadedSliceIndex(
      env.MOD_INDEX,
      expectedSha256,
      {
        ...(session.heroSlug ? { heroSlug: session.heroSlug } : {}),
        ...(session.displayName ? { displayName: session.displayName } : {}),
        byteSize: verified.totalBytes,
        hasVisuals: session.hasVisuals,
        hasAudio: session.hasAudio,
        uploaderNsfw: session.uploaderNsfw,
        allowNsfwMutation: !deduplicated,
      },
      thresholds,
    );

    const entry = toPublicModIndexEntry(storedRecord);
    const descriptor = buildDescriptorFromIndex(entry, {
      ...(session.heroSlug ? { heroSlug: session.heroSlug } : {}),
      ...(session.displayName ? { displayName: session.displayName } : {}),
      byteSize: verified.totalBytes,
      hasVisuals: session.hasVisuals,
      hasAudio: session.hasAudio,
    });

    return jsonResponse<UploadSliceResponse>(
      { deduplicated, descriptor, entry },
      deduplicated ? 200 : 201,
    );
  } finally {
    if (stagingAssembled) {
      await env.MOD_SLICES.delete(session.stagingKey).catch(() => undefined);
    }
  }
}

async function handleMultipartAbort(
  request: Request,
  env: Env,
  rawSha256: string,
  rawUploadId: string,
): Promise<Response> {
  const rl = checkRateLimit(request, "upload");
  if (!rl.ok) {
    return rateLimitResponse(rl.retryAfterSeconds);
  }

  if (!isValidSha256(rawSha256)) {
    return errorResponse("Invalid sha256 path parameter", 400);
  }
  const expectedSha256 = rawSha256.toLowerCase();

  const uploadId = decodeUploadId(rawUploadId);
  if (!uploadId) {
    return errorResponse("Invalid uploadId", 400);
  }

  const authPayload = await sha256Hex(`${expectedSha256}:${uploadId}`);
  const auth = await verifyHttpRequestAuth(request, AUTH_ACTIONS.MULTIPART_ABORT, authPayload);
  if (!auth.ok) {
    return authErrorResponse(auth);
  }

  const session = await getMultipartSession(env.MOD_INDEX, uploadId);
  if (!session) {
    return errorResponse("Multipart upload session not found or expired", 404);
  }
  if (session.sha256 !== expectedSha256 || session.deviceId !== auth.deviceId) {
    return errorResponse("Multipart upload session mismatch", 403);
  }

  const mpu = env.MOD_SLICES.resumeMultipartUpload(session.stagingKey, session.r2UploadId);
  try {
    await mpu.abort();
  } catch {
    // Ignore storage abort errors if already expired or completed.
  }
  await env.MOD_SLICES.delete(session.stagingKey).catch(() => undefined);
  await deleteMultipartSession(env.MOD_INDEX, uploadId);

  return jsonResponse<MultipartAbortResponse>({ aborted: true }, 200);
}

async function handleGetSlice(
  request: Request,
  env: Env,
  ctx: ExecutionContext,
  url: URL,
  rawSha256: string,
): Promise<Response> {
  const rl = checkRateLimit(request, "get_slice");
  if (!rl.ok) {
    return rateLimitResponse(rl.retryAfterSeconds);
  }

  if (!isValidSha256(rawSha256)) {
    return errorResponse("Invalid sha256 path parameter", 400);
  }
  const normalizedSha256 = rawSha256.toLowerCase();

  // Always check blocked status before serving from edge cache or R2.
  const indexRecord = await getModIndexRecord(env.MOD_INDEX, normalizedSha256);
  if (indexRecord?.blocked) {
    return errorResponse("Slice is blocked", 403);
  }

  const etag = `"${normalizedSha256}"`;
  const ifNoneMatch = request.headers.get("If-None-Match")?.trim();
  const edgeCache = (
    globalThis as unknown as { caches?: { default?: Cache } }
  ).caches?.default;
  const cacheReq = new Request(`${url.origin}/v1/slices/${normalizedSha256}`, { method: "GET" });

  if (request.method === "HEAD") {
    const head = await env.MOD_SLICES.head(r2SliceKey(normalizedSha256));
    if (!head) {
      return errorResponse("Slice not found", 404);
    }
    if (ifNoneMatch === etag) {
      return new Response(null, {
        status: 304,
        headers: sliceDownloadHeaders(
          normalizedSha256,
          head.httpMetadata?.contentType ?? "application/octet-stream",
        ),
      });
    }
    return new Response(null, {
      status: 200,
      headers: sliceDownloadHeaders(
        normalizedSha256,
        head.httpMetadata?.contentType ?? "application/octet-stream",
        head.size,
      ),
    });
  }

  if (edgeCache) {
    const cached = await edgeCache.match(cacheReq);
    if (cached) {
      if (ifNoneMatch === etag) {
        return new Response(null, {
          status: 304,
          headers: sliceDownloadHeaders(normalizedSha256, "application/octet-stream"),
        });
      }
      return cached;
    }
  }

  if (ifNoneMatch === etag) {
    const head = await env.MOD_SLICES.head(r2SliceKey(normalizedSha256));
    if (!head) {
      return errorResponse("Slice not found", 404);
    }
    return new Response(null, {
      status: 304,
      headers: sliceDownloadHeaders(
        normalizedSha256,
        head.httpMetadata?.contentType ?? "application/octet-stream",
      ),
    });
  }

  const obj = await env.MOD_SLICES.get(r2SliceKey(normalizedSha256));
  if (!obj) {
    return errorResponse("Slice not found", 404);
  }

  const response = new Response(obj.body, {
    status: 200,
    headers: sliceDownloadHeaders(
      normalizedSha256,
      obj.httpMetadata?.contentType ?? "application/octet-stream",
      obj.size,
    ),
  });

  if (edgeCache && obj.size <= MAX_EDGE_CACHE_SLICE_BYTES) {
    ctx.waitUntil(edgeCache.put(cacheReq, response.clone()).catch(() => undefined));
  }

  return response;
}

async function handleFlag(request: Request, env: Env): Promise<Response> {
  const rl = checkRateLimit(request, "flag");
  if (!rl.ok) {
    return rateLimitResponse(rl.retryAfterSeconds);
  }

  const precheck = await precheckHttpAuthHeaders(request);
  if (!precheck.ok) {
    return authErrorResponse(precheck);
  }

  const bodyRead = await readBodyWithLimit(request, MAX_JSON_BODY_BYTES);
  if (!bodyRead.ok) {
    return errorResponse(bodyRead.error, bodyRead.status);
  }

  const bodySha256 = await sha256Hex(bodyRead.bytes);
  const auth = await verifyHttpRequestAuth(request, AUTH_ACTIONS.FLAG, bodySha256);
  if (!auth.ok) {
    return authErrorResponse(auth);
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

  const { sha256, reason, gbModId } = parsed as Record<string, unknown>;
  if (!isValidSha256(sha256)) {
    return errorResponse("Invalid sha256 hash", 400);
  }
  if (!isValidFlagReason(reason)) {
    return errorResponse("Invalid flag reason: expected 'nsfw', 'broken', or 'cheat'", 400);
  }
  if (
    gbModId !== undefined &&
    (typeof gbModId !== "number" || !Number.isInteger(gbModId) || gbModId <= 0)
  ) {
    return errorResponse("Invalid gbModId", 400);
  }

  const normalizedSha256 = sha256.toLowerCase();
  const existingIndex = await getModIndexRecord(env.MOD_INDEX, normalizedSha256);
  let r2FallbackSize: number | undefined;
  let gbFallbackMod = undefined;
  if (!existingIndex) {
    const r2Head = await env.MOD_SLICES.head(r2SliceKey(normalizedSha256));
    if (r2Head) {
      r2FallbackSize = r2Head.size;
    } else if (typeof gbModId === "number") {
      const gbMod = await getGbModRecord(env.MOD_INDEX, gbModId);
      if (!gbMod) {
        return errorResponse("Slice not found", 404);
      }
      gbFallbackMod = gbMod;
    } else {
      return errorResponse("Slice not found", 404);
    }
  }

  const reporterIpBucket = await deriveReporterIpBucket(request);
  const thresholds = resolveFlagThresholds(env);
  const result = await recordModFlag(
    env.MOD_INDEX,
    normalizedSha256,
    auth.deviceId,
    reason,
    thresholds,
    {
      reporterIpBucket,
      ...(r2FallbackSize !== undefined ? { r2FallbackSize } : {}),
      ...(gbFallbackMod !== undefined ? { gbFallbackMod } : {}),
    },
  );
  if (!result) {
    return errorResponse("Slice not found", 404);
  }
  return jsonResponse<FlagResponse>(result, 200);
}

async function handleMatchWs(request: Request, env: Env, rawMatchId: string): Promise<Response> {
  const rl = checkRateLimit(request, "match_ws");
  if (!rl.ok) {
    return rateLimitResponse(rl.retryAfterSeconds);
  }

  let matchId: string;
  try {
    matchId = decodeURIComponent(rawMatchId);
  } catch {
    return errorResponse("Invalid matchId", 400);
  }

  if (!isValidMatchId(matchId)) {
    return errorResponse("Invalid matchId", 400);
  }

  const upgrade = request.headers.get("Upgrade");
  if (!upgrade || upgrade.toLowerCase() !== "websocket") {
    return errorResponse("Expected WebSocket upgrade", 426);
  }

  // Strip untrusted client-supplied X-Glamour-Match-Id (and legacy X-Synclock-Match-Id) before forwarding to the Durable Object.
  const cleanHeaders = new Headers(request.headers);
  cleanHeaders.delete("X-Glamour-Match-Id");
  cleanHeaders.delete("X-Synclock-Match-Id");
  const url = new URL(request.url);
  const canonicalUrl = `${url.origin}/v1/match/${encodeURIComponent(matchId)}/ws`;
  const forwarded = new Request(canonicalUrl, {
    method: "GET",
    headers: cleanHeaders,
  });

  const roomId = env.MATCH_ROOMS.idFromName(matchId);
  const stub = env.MATCH_ROOMS.get(roomId);
  return stub.fetch(forwarded);
}

const worker: ExportedHandler<Env> = {
  async fetch(request: Request, env: Env, ctx: ExecutionContext): Promise<Response> {
    try {
      const url = new URL(request.url);
      const { pathname } = url;

      if (pathname === "/health") {
        const serverTimeHeader = {
          [AUTH_HEADER_SERVER_TIME]: String(Math.floor(Date.now() / 1000)),
        };
        if (request.method === "HEAD") {
          return new Response(null, {
            status: 200,
            headers: {
              "Content-Type": "application/json; charset=utf-8",
              ...serverTimeHeader,
            },
          });
        }
        if (request.method !== "GET") {
          return errorResponse("Method not allowed", 405);
        }
        return jsonResponse<HealthResponse>(
          { ok: true, service: SERVICE_NAME },
          200,
          serverTimeHeader,
        );
      }

      if (pathname === "/bridge.html") {
        if (request.method !== "GET" && request.method !== "HEAD") {
          return errorResponse("Method not allowed", 405);
        }
        const csp = await getBridgeCsp();
        return new Response(request.method === "HEAD" ? null : BRIDGE_HTML, {
          status: 200,
          headers: {
            "Content-Type": "text/html; charset=utf-8",
            "Cache-Control": "public, max-age=300",
            "Referrer-Policy": "no-referrer",
            "X-Content-Type-Options": "nosniff",
            "X-Frame-Options": "DENY",
            "Content-Security-Policy": csp,
          },
        });
      }

      if (pathname === "/v1/resolve-hash") {
        if (request.method !== "POST") {
          return errorResponse("Method not allowed", 405);
        }
        return await handleResolveHash(request, env);
      }

      if (pathname === "/v1/flag") {
        if (request.method !== "POST") {
          return errorResponse("Method not allowed", 405);
        }
        return await handleFlag(request, env);
      }

      const mpInitMatch = SLICE_MP_INIT_RE.exec(pathname);
      if (mpInitMatch?.[1]) {
        if (request.method !== "POST") {
          return errorResponse("Method not allowed", 405);
        }
        return await handleMultipartInit(request, env, mpInitMatch[1]);
      }

      const mpPartMatch = SLICE_MP_PART_RE.exec(pathname);
      if (mpPartMatch?.[1] && mpPartMatch[2] && mpPartMatch[3]) {
        if (request.method !== "PUT") {
          return errorResponse("Method not allowed", 405);
        }
        return await handleMultipartPart(
          request,
          env,
          mpPartMatch[1],
          mpPartMatch[2],
          mpPartMatch[3],
        );
      }

      const mpCompleteMatch = SLICE_MP_COMPLETE_RE.exec(pathname);
      if (mpCompleteMatch?.[1] && mpCompleteMatch[2]) {
        if (request.method !== "POST") {
          return errorResponse("Method not allowed", 405);
        }
        return await handleMultipartComplete(request, env, mpCompleteMatch[1], mpCompleteMatch[2]);
      }

      const mpAbortMatch = SLICE_MP_ABORT_RE.exec(pathname);
      if (mpAbortMatch?.[1] && mpAbortMatch[2]) {
        if (request.method !== "DELETE") {
          return errorResponse("Method not allowed", 405);
        }
        return await handleMultipartAbort(request, env, mpAbortMatch[1], mpAbortMatch[2]);
      }

      const sliceMatch = SLICE_PATH_RE.exec(pathname);
      if (sliceMatch?.[1]) {
        if (request.method === "PUT") {
          return await handlePutSlice(request, env, sliceMatch[1]);
        }
        if (request.method === "GET" || request.method === "HEAD") {
          return await handleGetSlice(request, env, ctx, url, sliceMatch[1]);
        }
        return errorResponse("Method not allowed", 405);
      }

      const matchWs = MATCH_WS_PATH_RE.exec(pathname);
      if (matchWs?.[1]) {
        if (request.method !== "GET") {
          return errorResponse("Method not allowed", 405);
        }
        return await handleMatchWs(request, env, matchWs[1]);
      }

      return errorResponse("Not found", 404);
    } catch {
      return errorResponse("Internal server error", 500);
    }
  },

  async scheduled(_controller: ScheduledController, env: Env, _ctx: ExecutionContext): Promise<void> {
    await syncGameBananaDeadlockMods(env);
  },
};

export default worker;
