/**
 * Glamour wire protocol schema shared between glamour-server and glamour-agent.
 *
 * Authentication scheme (Ed25519):
 *   deviceId        = lowercase hex SHA-256 of raw 32-byte Ed25519 public key
 *   signed message  = `${ts}:${action}:${payloadSha256}` (UTF-8)
 *   replay window   = +/- 300 seconds from server UTC epoch seconds
 *
 * HTTP auth headers:
 *   X-Glamour-PubKey : 64-char hex raw 32-byte Ed25519 public key
 *   X-Glamour-Ts     : integer Unix timestamp in seconds
 *   X-Glamour-Sig    : 128-char hex 64-byte Ed25519 signature
 *
 * Action + payload_sha256 pairs:
 *   PUT  /v1/slices/:sha256                                -> action = "put_slice",          payloadSha256 = :sha256 (SHA-256 of raw slice bytes)
 *   POST /v1/slices/:sha256/multipart/init                 -> action = "multipart_init",     payloadSha256 = SHA-256(`${sha256}:${bodySha256}`)
 *   PUT  /v1/slices/:sha256/multipart/:uploadId/part/:num  -> action = "multipart_part",     payloadSha256 = SHA-256(`${sha256}:${uploadId}:${partNumber}:${partSha256}`)
 *   POST /v1/slices/:sha256/multipart/:uploadId/complete   -> action = "multipart_complete", payloadSha256 = SHA-256(`${sha256}:${uploadId}:${bodySha256}`)
 *   DELETE /v1/slices/:sha256/multipart/:uploadId          -> action = "multipart_abort",    payloadSha256 = SHA-256(`${sha256}:${uploadId}`)
 *   POST /v1/flag                                          -> action = "flag",               payloadSha256 = SHA-256 of raw JSON request body
 *   WS join                                                -> action = "join",               payloadSha256 = SHA-256 of UTF-8 matchId
 */

export const SERVICE_NAME = "glamour-server" as const;

export const AUTH_HEADER_PUBKEY = "X-Glamour-PubKey";
export const AUTH_HEADER_TS = "X-Glamour-Ts";
export const AUTH_HEADER_SIG = "X-Glamour-Sig";
export const AUTH_HEADER_SERVER_TIME = "X-Glamour-Server-Time";

export const SLICE_HEADER_HERO = "X-Glamour-Hero";
export const SLICE_HEADER_NAME = "X-Glamour-Name";
export const SLICE_HEADER_HAS_VISUALS = "X-Glamour-Has-Visuals";
export const SLICE_HEADER_HAS_AUDIO = "X-Glamour-Has-Audio";
export const SLICE_HEADER_NSFW = "X-Glamour-Nsfw";

/** Reads a canonical `X-Glamour-*` header, falling back to legacy `X-Synclock-*` for smooth upgrades. */
export function getHeaderWithLegacy(headers: Headers, primary: string): string | null {
  const value = headers.get(primary);
  if (value !== null) {
    return value;
  }
  if (primary.startsWith("X-Glamour-")) {
    return headers.get(`X-Synclock-${primary.slice("X-Glamour-".length)}`);
  }
  return null;
}

export const AUTH_REPLAY_WINDOW_SECONDS = 300;
/** Maximum total slice size accepted across single-PUT or multipart upload (160 MiB). */
export const MAX_SLICE_BYTES = 160 * 1024 * 1024;
/** Maximum single-request PUT /v1/slices/:sha256 body size (32 MiB) to match Rust and keep Worker RAM bounded. */
export const MAX_SINGLE_PUT_BYTES = 32 * 1024 * 1024;
/** Maximum size of a single multipart part upload (8 MiB, matching Rust client; 20 × 8 MiB = 160 MiB cap with zero per-part KV writes). */
export const MAX_MULTIPART_PART_BYTES = 8 * 1024 * 1024;
/** Minimum size of non-final Cloudflare R2 multipart parts (5 MiB). */
export const MIN_MULTIPART_PART_BYTES = 5 * 1024 * 1024;
/** Maximum number of parts permitted for a single multipart slice upload (20 × 8 MiB = 160 MiB). */
export const MAX_MULTIPART_PARTS = 20;
export const MAX_JSON_BODY_BYTES = 16 * 1024;
export const MAX_ROOM_PEERS = 12;
export const MAX_MODS_PER_PEER = 64;
export const MAX_ROSTER_HEROES = 64;

export const DEFAULT_NSFW_FLAG_THRESHOLD = 3;
export const DEFAULT_CHEAT_FLAG_THRESHOLD = 5;

/** Source / Source 2 VPK signature stored little-endian as bytes [0x34, 0x12, 0xAA, 0x55]. */
export const VPK_MAGIC_U32_LE = 0x55aa1234;
/** Glamour slice bundle magic header ASCII "SYNC" ([0x53, 0x59, 0x4E, 0x43]). */
export const GLAMOUR_BUNDLE_MAGIC = "SYNC";

export const GAMEBANANA_DEADLOCK_GAME_ID = 20948;

export const AUTH_ACTIONS = {
  PUT_SLICE: "put_slice",
  MULTIPART_INIT: "multipart_init",
  MULTIPART_PART: "multipart_part",
  MULTIPART_COMPLETE: "multipart_complete",
  MULTIPART_ABORT: "multipart_abort",
  FLAG: "flag",
  MATCH_JOIN: "join",
} as const;

export type AuthAction = (typeof AUTH_ACTIONS)[keyof typeof AUTH_ACTIONS];

export type ModSource = "gamebanana" | "r2";

export type FlagReason = "nsfw" | "broken" | "cheat";

export interface AudioLayerDescriptor {
  sliceSha256: string;
  source: ModSource;
  gbModId?: number;
  gbFileId?: number;
  downloadUrl?: string;
  displayName: string;
  byteSize: number;
  nsfw: boolean;
  verifiedSfw: boolean;
  reportCount?: number;
}

export interface HeroModDescriptor {
  heroSlug: string;
  sliceSha256: string;
  source: ModSource;
  gbModId?: number;
  gbFileId?: number;
  downloadUrl?: string;
  displayName: string;
  byteSize: number;
  hasVisuals: boolean;
  hasAudio: boolean;
  nsfw: boolean;
  verifiedSfw: boolean;
  audioLayer?: AudioLayerDescriptor;
  reportCount?: number;
}

export interface ModFlagCounts {
  nsfw: number;
  broken: number;
  cheat: number;
}

export interface ModIndexEntry {
  sha256: string;
  source: ModSource;
  gbModId?: number;
  gbFileId?: number;
  downloadUrl?: string;
  displayName?: string;
  heroSlug?: string;
  byteSize?: number;
  hasVisuals?: boolean;
  hasAudio?: boolean;
  nsfw: boolean;
  verifiedSfw: boolean;
  blocked: boolean;
  flagCounts: ModFlagCounts;
  updatedAt: string;
}

export interface PeerState {
  deviceId: string;
  rosterHeroes: string[];
  confirmedHero?: string;
  mods: Record<string, HeroModDescriptor>;
  joinedAt: string;
}

export interface JoinMessage {
  type: "join";
  deviceId: string;
  pubKeyHex: string;
  ts: number;
  sig: string;
  rosterHeroes: string[];
  mods: Record<string, HeroModDescriptor>;
}

export interface HeroConfirmedMessage {
  type: "hero_confirmed";
  heroSlug: string;
}

export interface LeaveMessage {
  type: "leave";
}

export interface PingMessage {
  type: "ping";
}

export type ClientRoomMessage =
  | JoinMessage
  | HeroConfirmedMessage
  | LeaveMessage
  | PingMessage;

export interface RoomStateMessage {
  type: "room_state";
  matchId: string;
  peers: PeerState[];
}

export interface PongMessage {
  type: "pong";
}

export interface ErrorMessage {
  type: "error";
  message: string;
}

export type ServerRoomMessage = RoomStateMessage | PongMessage | ErrorMessage;

export interface HealthResponse {
  ok: true;
  service: typeof SERVICE_NAME;
}

export interface ResolveHashRequest {
  sha256: string;
}

export interface ResolveHashResponse {
  found: boolean;
  entry?: ModIndexEntry;
}

export interface UploadSliceResponse {
  deduplicated: boolean;
  descriptor: HeroModDescriptor;
  entry: ModIndexEntry;
}

export interface MultipartInitRequest {
  totalBytes?: number;
}

export type MultipartInitResponse =
  | {
      deduplicated: true;
      descriptor: HeroModDescriptor;
      entry: ModIndexEntry;
    }
  | {
      deduplicated: false;
      uploadId: string;
      maxPartBytes: number;
      minPartBytes: number;
      maxSliceBytes: number;
    };

export interface MultipartPartResponse {
  partNumber: number;
  etag: string;
  byteSize: number;
}

export interface MultipartCompletePart {
  partNumber: number;
  etag: string;
}

export interface MultipartCompleteRequest {
  parts: MultipartCompletePart[];
}

export interface MultipartAbortResponse {
  aborted: boolean;
}

export interface FlagRequest {
  sha256: string;
  reason: FlagReason;
  gbModId?: number;
}

export interface FlagResponse {
  sha256: string;
  reason: FlagReason;
  accepted: boolean;
  nsfw: boolean;
  verifiedSfw: boolean;
  blocked: boolean;
  flagCounts: ModFlagCounts;
}

export interface ErrorResponse {
  error: string;
}

const HEX_RE = /^[0-9a-f]+$/i;
const MATCH_ID_RE = /^[a-zA-Z0-9_-]{1,64}$/;
const HERO_SLUG_RE = /^[a-z0-9_-]{1,64}$/;

export function isHexOfLength(value: unknown, length: number): value is string {
  return typeof value === "string" && value.length === length && HEX_RE.test(value);
}

export function isValidSha256(value: unknown): value is string {
  return isHexOfLength(value, 64);
}

export function isValidMatchId(value: unknown): value is string {
  return typeof value === "string" && MATCH_ID_RE.test(value);
}

export function isValidHeroSlug(value: unknown): value is string {
  return typeof value === "string" && HERO_SLUG_RE.test(value.toLowerCase());
}

export function isValidFlagReason(value: unknown): value is FlagReason {
  return value === "nsfw" || value === "broken" || value === "cheat";
}

export function sliceDownloadRoute(sha256: string): string {
  return `/v1/slices/${sha256.toLowerCase()}`;
}

export function buildAuthMessage(ts: number, action: AuthAction, payloadSha256: string): string {
  return `${ts}:${action}:${payloadSha256.toLowerCase()}`;
}

export function sanitizeDisplayName(value: string, maxLen = 64): string {
  const cleaned = value
    .replace(/[\u0000-\u001f\u007f<>'"`\\]/g, "")
    .trim()
    .slice(0, maxLen);
  return cleaned || "Unnamed";
}

const GB_DL_PATH_RE = /^\/dl\/\d+\/?$/;

export function isAllowedGameBananaUrl(value: unknown): value is string {
  if (typeof value !== "string" || value.length === 0 || value.length > 512) {
    return false;
  }
  if (/[\u0000-\u001f\u007f\\]/.test(value)) {
    return false;
  }
  try {
    const parsed = new URL(value);
    if (parsed.protocol !== "https:" || parsed.username || parsed.password) {
      return false;
    }
    if (parsed.port && parsed.port !== "443") {
      return false;
    }
    const host = parsed.hostname.toLowerCase();
    if (host === "gamebanana.com") {
      if (parsed.search || parsed.hash || value.includes("?") || value.includes("#")) {
        return false;
      }
      return GB_DL_PATH_RE.test(parsed.pathname);
    }
    if (host === "files.gamebanana.com") {
      if (parsed.pathname.length <= 1) {
        return false;
      }
      // Check raw path BEFORE URL dot-segment normalization as well as parsed & decoded forms.
      const schemeIdx = value.indexOf("://");
      const afterScheme = schemeIdx === -1 ? "" : value.slice(schemeIdx + 3);
      const rawPathIdx = afterScheme.indexOf("/");
      const rawPathWithSuffix = rawPathIdx === -1 ? "" : afterScheme.slice(rawPathIdx);
      const rawPath = rawPathWithSuffix.split(/[?#]/, 1)[0] ?? "";

      let decodedRawPath: string;
      let decodedParsedPath: string;
      try {
        decodedRawPath = decodeURIComponent(rawPath);
        decodedParsedPath = decodeURIComponent(parsed.pathname);
      } catch {
        return false;
      }
      for (const variant of [rawPath, decodedRawPath, parsed.pathname, decodedParsedPath]) {
        if (variant.includes("\\") || variant.includes("\0")) {
          return false;
        }
        if (variant.split("/").some((seg) => seg === "." || seg === "..")) {
          return false;
        }
      }
      return true;
    }
    return false;
  } catch {
    return false;
  }
}

const SLICE_ROUTE_RE = /^\/v1\/slices\/([0-9a-f]{64})$/i;

export function isAllowedSliceDownloadUrl(
  value: unknown,
  expectedSha256?: string,
): value is string {
  if (typeof value !== "string" || value.length === 0 || value.length > 512) {
    return false;
  }
  const rawUrl: string = value;
  if (/[\u0000-\u001f\u007f\\]/.test(rawUrl)) {
    return false;
  }
  const relMatch = SLICE_ROUTE_RE.exec(rawUrl);
  if (relMatch?.[1]) {
    return !expectedSha256 || relMatch[1].toLowerCase() === expectedSha256.toLowerCase();
  }
  if (isAllowedGameBananaUrl(rawUrl as unknown)) {
    return true;
  }
  try {
    const parsed = new URL(rawUrl);
    if (parsed.username || parsed.password || parsed.search || parsed.hash) {
      return false;
    }
    if (rawUrl.includes("?") || rawUrl.includes("#")) {
      return false;
    }
    const host = parsed.hostname.toLowerCase();
    const isHttps = parsed.protocol === "https:";
    const isLocalHttp =
      parsed.protocol === "http:" &&
      (host === "127.0.0.1" || host === "localhost" || host === "[::1]" || host === "::1");
    if (!isHttps && !isLocalHttp) {
      return false;
    }
    const pathMatch = SLICE_ROUTE_RE.exec(parsed.pathname);
    if (!pathMatch?.[1]) {
      return false;
    }
    return !expectedSha256 || pathMatch[1].toLowerCase() === expectedSha256.toLowerCase();
  } catch {
    return false;
  }
}

export function parseAudioLayerDescriptor(value: unknown): AudioLayerDescriptor | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return null;
  }
  const raw = value as Record<string, unknown>;

  if (!isValidSha256(raw.sliceSha256)) {
    return null;
  }
  if (raw.source !== "gamebanana" && raw.source !== "r2") {
    return null;
  }
  if (typeof raw.displayName !== "string" || raw.displayName.trim().length === 0) {
    return null;
  }
  if (
    typeof raw.byteSize !== "number" ||
    !Number.isFinite(raw.byteSize) ||
    !Number.isInteger(raw.byteSize) ||
    raw.byteSize <= 0 ||
    raw.byteSize > MAX_SLICE_BYTES
  ) {
    return null;
  }
  if (typeof raw.nsfw !== "boolean" || typeof raw.verifiedSfw !== "boolean") {
    return null;
  }

  let gbModId: number | undefined;
  if (raw.gbModId !== undefined && raw.gbModId !== null) {
    if (typeof raw.gbModId !== "number" || !Number.isInteger(raw.gbModId) || raw.gbModId <= 0) {
      return null;
    }
    gbModId = raw.gbModId;
  }

  let gbFileId: number | undefined;
  if (raw.gbFileId !== undefined && raw.gbFileId !== null) {
    if (typeof raw.gbFileId !== "number" || !Number.isInteger(raw.gbFileId) || raw.gbFileId <= 0) {
      return null;
    }
    gbFileId = raw.gbFileId;
  }

  const normalizedSha256 = raw.sliceSha256.toLowerCase();

  let downloadUrl: string | undefined;
  if (raw.downloadUrl !== undefined && raw.downloadUrl !== null) {
    if (!isAllowedSliceDownloadUrl(raw.downloadUrl, normalizedSha256)) {
      return null;
    }
    downloadUrl = raw.downloadUrl;
  }

  if (raw.reportCount !== undefined && raw.reportCount !== null) {
    if (
      typeof raw.reportCount !== "number" ||
      !Number.isFinite(raw.reportCount) ||
      !Number.isInteger(raw.reportCount) ||
      raw.reportCount < 0
    ) {
      return null;
    }
  }

  return {
    sliceSha256: normalizedSha256,
    source: raw.source,
    ...(gbModId !== undefined ? { gbModId } : {}),
    ...(gbFileId !== undefined ? { gbFileId } : {}),
    ...(downloadUrl !== undefined ? { downloadUrl } : {}),
    displayName: sanitizeDisplayName(raw.displayName, 64),
    byteSize: raw.byteSize,
    nsfw: raw.nsfw,
    verifiedSfw: raw.verifiedSfw,
  };
}

export function parseHeroModDescriptor(value: unknown): HeroModDescriptor | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return null;
  }
  const raw = value as Record<string, unknown>;

  if (!isValidHeroSlug(raw.heroSlug)) {
    return null;
  }
  if (!isValidSha256(raw.sliceSha256)) {
    return null;
  }
  if (raw.source !== "gamebanana" && raw.source !== "r2") {
    return null;
  }
  if (typeof raw.displayName !== "string" || raw.displayName.trim().length === 0) {
    return null;
  }
  if (
    typeof raw.byteSize !== "number" ||
    !Number.isFinite(raw.byteSize) ||
    !Number.isInteger(raw.byteSize) ||
    raw.byteSize < 0 ||
    raw.byteSize > MAX_SLICE_BYTES
  ) {
    return null;
  }
  if (typeof raw.hasVisuals !== "boolean" || typeof raw.hasAudio !== "boolean") {
    return null;
  }
  if (typeof raw.nsfw !== "boolean" || typeof raw.verifiedSfw !== "boolean") {
    return null;
  }

  let gbModId: number | undefined;
  if (raw.gbModId !== undefined && raw.gbModId !== null) {
    if (typeof raw.gbModId !== "number" || !Number.isInteger(raw.gbModId) || raw.gbModId <= 0) {
      return null;
    }
    gbModId = raw.gbModId;
  }

  let gbFileId: number | undefined;
  if (raw.gbFileId !== undefined && raw.gbFileId !== null) {
    if (typeof raw.gbFileId !== "number" || !Number.isInteger(raw.gbFileId) || raw.gbFileId <= 0) {
      return null;
    }
    gbFileId = raw.gbFileId;
  }

  let downloadUrl: string | undefined;
  if (raw.downloadUrl !== undefined && raw.downloadUrl !== null) {
    if (typeof raw.downloadUrl !== "string" || raw.downloadUrl.length > 512) {
      return null;
    }
    downloadUrl = raw.downloadUrl;
  }

  if (raw.reportCount !== undefined && raw.reportCount !== null) {
    if (
      typeof raw.reportCount !== "number" ||
      !Number.isFinite(raw.reportCount) ||
      !Number.isInteger(raw.reportCount) ||
      raw.reportCount < 0
    ) {
      return null;
    }
  }

  let audioLayer: AudioLayerDescriptor | undefined;
  let strippedMalformedAudioLayer = false;
  if (raw.audioLayer !== undefined && raw.audioLayer !== null) {
    const parsedAudio = parseAudioLayerDescriptor(raw.audioLayer);
    if (parsedAudio !== null) {
      audioLayer = parsedAudio;
    } else {
      strippedMalformedAudioLayer = true;
    }
  }

  return {
    heroSlug: raw.heroSlug.toLowerCase(),
    sliceSha256: raw.sliceSha256.toLowerCase(),
    source: raw.source,
    ...(gbModId !== undefined ? { gbModId } : {}),
    ...(gbFileId !== undefined ? { gbFileId } : {}),
    ...(downloadUrl !== undefined ? { downloadUrl } : {}),
    displayName: sanitizeDisplayName(raw.displayName, 64),
    byteSize: raw.byteSize,
    hasVisuals: raw.hasVisuals,
    hasAudio: strippedMalformedAudioLayer && raw.hasVisuals ? false : raw.hasAudio,
    nsfw: raw.nsfw,
    verifiedSfw: raw.verifiedSfw,
    ...(audioLayer !== undefined ? { audioLayer } : {}),
  };
}
