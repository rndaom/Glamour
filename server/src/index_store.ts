import {
  type AudioLayerDescriptor,
  DEFAULT_CHEAT_FLAG_THRESHOLD,
  DEFAULT_NSFW_FLAG_THRESHOLD,
  type FlagReason,
  type FlagResponse,
  type HeroModDescriptor,
  type ModFlagCounts,
  type ModIndexEntry,
  type ModSource,
  GLAMOUR_BUNDLE_MAGIC,
  VPK_MAGIC_U32_LE,
  isAllowedGameBananaUrl,
  isValidHeroSlug,
  isValidSha256,
  sanitizeDisplayName,
  sliceDownloadRoute,
} from "./protocol";

export const MAX_STORED_FLAG_REPORTERS = 32;

export interface FlagThresholds {
  nsfw: number;
  cheat: number;
}

export interface StoredModIndexRecord extends ModIndexEntry {
  sourceNsfw: boolean;
  r2Stored?: boolean;
  avPending?: boolean;
  flagReporters: Record<FlagReason, string[]>;
  flagReporterIps?: Record<FlagReason, string[]>;
}

export interface GbIndexedFile {
  gbFileId: number;
  fileName: string;
  downloadUrl: string;
  byteSize: number;
  md5Checksum?: string;
  sha256?: string;
  avPending?: boolean;
  unsafe?: boolean;
}

export interface GbModMetaRecord {
  gbModId: number;
  displayName: string;
  nsfw: boolean;
  hasContentRatings: boolean;
  blocked?: boolean;
  categoryName?: string;
  dateModified?: number;
  files: GbIndexedFile[];
  updatedAt: string;
}

export type SliceFormat = "vpk" | "glamour_bundle";

export const GB_SYNC_STATE_KEY = "gb:sync:state";
export const MULTIPART_SESSION_TTL_SECONDS = 3600;

export interface MultipartUploadSession {
  uploadId: string;
  r2UploadId: string;
  stagingKey: string;
  sha256: string;
  deviceId: string;
  heroSlug?: string;
  displayName?: string;
  hasVisuals: boolean;
  hasAudio: boolean;
  uploaderNsfw: boolean;
  totalBytes?: number;
  createdAt: string;
}

export function multipartSessionKey(uploadId: string): string {
  return `mp:${uploadId}`;
}

export async function getMultipartSession(
  kv: KVNamespace,
  uploadId: string,
): Promise<MultipartUploadSession | null> {
  if (!uploadId || uploadId.length > 128) {
    return null;
  }
  const raw = await kv.get(multipartSessionKey(uploadId), "json");
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return null;
  }
  const obj = raw as Record<string, unknown>;
  if (
    typeof obj.uploadId !== "string" ||
    typeof obj.r2UploadId !== "string" ||
    obj.r2UploadId.length === 0 ||
    typeof obj.stagingKey !== "string" ||
    !obj.stagingKey.startsWith("staging/") ||
    !isValidSha256(obj.sha256) ||
    !isValidSha256(obj.deviceId) ||
    typeof obj.hasVisuals !== "boolean" ||
    typeof obj.hasAudio !== "boolean" ||
    typeof obj.uploaderNsfw !== "boolean"
  ) {
    return null;
  }

  return {
    uploadId: obj.uploadId,
    r2UploadId: obj.r2UploadId,
    stagingKey: obj.stagingKey,
    sha256: obj.sha256.toLowerCase(),
    deviceId: obj.deviceId.toLowerCase(),
    ...(typeof obj.heroSlug === "string" ? { heroSlug: obj.heroSlug } : {}),
    ...(typeof obj.displayName === "string" ? { displayName: obj.displayName } : {}),
    hasVisuals: obj.hasVisuals,
    hasAudio: obj.hasAudio,
    uploaderNsfw: obj.uploaderNsfw,
    ...(typeof obj.totalBytes === "number" ? { totalBytes: obj.totalBytes } : {}),
    createdAt: typeof obj.createdAt === "string" ? obj.createdAt : new Date().toISOString(),
  };
}

export async function putMultipartSession(
  kv: KVNamespace,
  session: MultipartUploadSession,
): Promise<void> {
  await kv.put(multipartSessionKey(session.uploadId), JSON.stringify(session), {
    expirationTtl: MULTIPART_SESSION_TTL_SECONDS,
  });
}

export async function deleteMultipartSession(
  kv: KVNamespace,
  uploadId: string,
): Promise<void> {
  await kv.delete(multipartSessionKey(uploadId));
}

export function modIndexKey(sha256: string): string {
  return `sha256:${sha256.toLowerCase()}`;
}

export function gbModKey(gbModId: number): string {
  return `gb:mod:${gbModId}`;
}

export function r2SliceKey(sha256: string): string {
  return `slices/${sha256.toLowerCase()}`;
}

export function r2StagingKey(sessionId: string): string {
  return `staging/${sessionId}`;
}

function parsePositiveInt(raw: string | undefined, fallback: number): number {
  if (!raw || !/^\d+$/.test(raw.trim())) {
    return fallback;
  }
  const parsed = Number.parseInt(raw.trim(), 10);
  return parsed > 0 ? parsed : fallback;
}

export function resolveFlagThresholds(env: {
  NSFW_FLAG_THRESHOLD?: string;
  CHEAT_FLAG_THRESHOLD?: string;
}): FlagThresholds {
  return {
    nsfw: parsePositiveInt(env.NSFW_FLAG_THRESHOLD, DEFAULT_NSFW_FLAG_THRESHOLD),
    cheat: parsePositiveInt(env.CHEAT_FLAG_THRESHOLD, DEFAULT_CHEAT_FLAG_THRESHOLD),
  };
}

export function validateSliceMagic(bytes: Uint8Array): SliceFormat | null {
  if (bytes.byteLength < 4) {
    return null;
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, 4);
  if (view.getUint32(0, true) === VPK_MAGIC_U32_LE) {
    return "vpk";
  }
  if (
    bytes[0] === GLAMOUR_BUNDLE_MAGIC.charCodeAt(0) &&
    bytes[1] === GLAMOUR_BUNDLE_MAGIC.charCodeAt(1) &&
    bytes[2] === GLAMOUR_BUNDLE_MAGIC.charCodeAt(2) &&
    bytes[3] === GLAMOUR_BUNDLE_MAGIC.charCodeAt(3)
  ) {
    return "glamour_bundle";
  }
  return null;
}

export function emptyFlagReporters(): Record<FlagReason, string[]> {
  return {
    nsfw: [],
    broken: [],
    cheat: [],
  };
}

export function computeFlagCounts(reporters: Record<FlagReason, string[]>): ModFlagCounts {
  return {
    nsfw: reporters.nsfw.length,
    broken: reporters.broken.length,
    cheat: reporters.cheat.length,
  };
}

export function recomputeModSafety(
  record: StoredModIndexRecord,
  thresholds: FlagThresholds,
): StoredModIndexRecord {
  const flagCounts = computeFlagCounts(record.flagReporters);
  const blocked = record.blocked || flagCounts.cheat >= thresholds.cheat;
  const nsfw = record.sourceNsfw || record.nsfw || flagCounts.nsfw >= thresholds.nsfw;
  const hasVerifiedGbUrl =
    record.source === "gamebanana" &&
    record.downloadUrl !== undefined &&
    isAllowedGameBananaUrl(record.downloadUrl);
  const verifiedSfw = hasVerifiedGbUrl && !nsfw && !blocked && !record.avPending;

  return {
    ...record,
    nsfw,
    verifiedSfw,
    blocked,
    flagCounts,
  };
}

export function toPublicModIndexEntry(record: StoredModIndexRecord): ModIndexEntry {
  const serveAvPendingFromR2 =
    !record.blocked &&
    record.source === "gamebanana" &&
    record.avPending === true &&
    record.r2Stored === true;
  const hasVerifiedGbUrl =
    record.source === "gamebanana" &&
    record.downloadUrl !== undefined &&
    isAllowedGameBananaUrl(record.downloadUrl);
  return {
    sha256: record.sha256,
    source: serveAvPendingFromR2 ? "r2" : record.source,
    ...(record.gbModId !== undefined ? { gbModId: record.gbModId } : {}),
    ...(record.gbFileId !== undefined ? { gbFileId: record.gbFileId } : {}),
    ...(serveAvPendingFromR2
      ? { downloadUrl: sliceDownloadRoute(record.sha256) }
      : record.downloadUrl !== undefined
        ? { downloadUrl: record.downloadUrl }
        : {}),
    ...(record.displayName !== undefined ? { displayName: record.displayName } : {}),
    ...(record.heroSlug !== undefined ? { heroSlug: record.heroSlug } : {}),
    ...(record.byteSize !== undefined ? { byteSize: record.byteSize } : {}),
    ...(record.hasVisuals !== undefined ? { hasVisuals: record.hasVisuals } : {}),
    ...(record.hasAudio !== undefined ? { hasAudio: record.hasAudio } : {}),
    nsfw: record.nsfw,
    verifiedSfw: serveAvPendingFromR2 || !hasVerifiedGbUrl ? false : record.verifiedSfw,
    blocked: record.blocked,
    flagCounts: {
      nsfw: record.flagCounts.nsfw,
      broken: record.flagCounts.broken,
      cheat: record.flagCounts.cheat,
    },
    updatedAt: record.updatedAt,
  };
}

function normalizeReporterMap(raw: unknown): Record<FlagReason, string[]> {
  const rawReporters = (raw && typeof raw === "object" && !Array.isArray(raw)
    ? raw
    : {}) as Partial<Record<FlagReason, unknown>>;
  const clean = (entry: unknown): string[] =>
    Array.isArray(entry)
      ? entry
          .filter((v): v is string => typeof v === "string" && v.length > 0)
          .slice(0, MAX_STORED_FLAG_REPORTERS)
      : [];
  return {
    nsfw: clean(rawReporters.nsfw),
    broken: clean(rawReporters.broken),
    cheat: clean(rawReporters.cheat),
  };
}

function normalizeStoredRecord(raw: unknown): StoredModIndexRecord | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return null;
  }
  const obj = raw as Record<string, unknown>;
  if (!isValidSha256(obj.sha256)) {
    return null;
  }
  const source = obj.source === "gamebanana" ? "gamebanana" : "r2";
  const reporters = normalizeReporterMap(obj.flagReporters);
  const reporterIps = normalizeReporterMap(obj.flagReporterIps);

  const rawCounts = (obj.flagCounts ?? {}) as Partial<ModFlagCounts>;
  const flagCounts: ModFlagCounts = {
    nsfw: typeof rawCounts.nsfw === "number" ? rawCounts.nsfw : reporters.nsfw.length,
    broken: typeof rawCounts.broken === "number" ? rawCounts.broken : reporters.broken.length,
    cheat: typeof rawCounts.cheat === "number" ? rawCounts.cheat : reporters.cheat.length,
  };

  const nsfw = Boolean(obj.nsfw);
  const blocked = Boolean(obj.blocked);
  const avPending = Boolean(obj.avPending);
  const sourceNsfw = typeof obj.sourceNsfw === "boolean" ? obj.sourceNsfw : nsfw;
  const byteSize = typeof obj.byteSize === "number" ? obj.byteSize : undefined;
  const r2Stored =
    typeof obj.r2Stored === "boolean"
      ? obj.r2Stored
      : source === "r2" && byteSize !== undefined && byteSize > 0;
  const verifiedSfw =
    source === "gamebanana" &&
    !nsfw &&
    !blocked &&
    !avPending &&
    (obj.verifiedSfw === undefined ? true : Boolean(obj.verifiedSfw));

  return {
    sha256: obj.sha256.toLowerCase(),
    source,
    ...(typeof obj.gbModId === "number" ? { gbModId: obj.gbModId } : {}),
    ...(typeof obj.gbFileId === "number" ? { gbFileId: obj.gbFileId } : {}),
    ...(typeof obj.downloadUrl === "string" ? { downloadUrl: obj.downloadUrl } : {}),
    ...(typeof obj.displayName === "string" ? { displayName: obj.displayName } : {}),
    ...(typeof obj.heroSlug === "string" ? { heroSlug: obj.heroSlug } : {}),
    ...(byteSize !== undefined ? { byteSize } : {}),
    ...(typeof obj.hasVisuals === "boolean" ? { hasVisuals: obj.hasVisuals } : {}),
    ...(typeof obj.hasAudio === "boolean" ? { hasAudio: obj.hasAudio } : {}),
    sourceNsfw,
    r2Stored,
    ...(avPending ? { avPending: true } : {}),
    nsfw,
    verifiedSfw,
    blocked,
    flagCounts,
    flagReporters: reporters,
    flagReporterIps: reporterIps,
    updatedAt: typeof obj.updatedAt === "string" ? obj.updatedAt : new Date().toISOString(),
  };
}

export async function getModIndexRecord(
  kv: KVNamespace,
  sha256: string,
): Promise<StoredModIndexRecord | null> {
  if (!isValidSha256(sha256)) {
    return null;
  }
  const raw = await kv.get(modIndexKey(sha256), "json");
  return normalizeStoredRecord(raw);
}

export async function putModIndexRecord(
  kv: KVNamespace,
  record: StoredModIndexRecord,
): Promise<void> {
  await kv.put(modIndexKey(record.sha256), JSON.stringify(record));
}

export async function getGbModRecord(
  kv: KVNamespace,
  gbModId: number,
): Promise<GbModMetaRecord | null> {
  if (!Number.isInteger(gbModId) || gbModId <= 0) {
    return null;
  }
  const raw = await kv.get(gbModKey(gbModId), "json");
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return null;
  }
  return raw as GbModMetaRecord;
}

export async function putGbModRecord(
  kv: KVNamespace,
  record: GbModMetaRecord,
): Promise<void> {
  await kv.put(gbModKey(record.gbModId), JSON.stringify(record));
}

export interface SliceUploadMetadata {
  heroSlug?: string;
  displayName?: string;
  byteSize: number;
  hasVisuals: boolean;
  hasAudio: boolean;
  uploaderNsfw: boolean;
  /** False on deduplicated/re-upload paths so re-uploaders can never flip sourceNsfw. */
  allowNsfwMutation?: boolean;
}

export async function upsertUploadedSliceIndex(
  kv: KVNamespace,
  sha256: string,
  meta: SliceUploadMetadata,
  thresholds: FlagThresholds,
  nowIso = new Date().toISOString(),
): Promise<StoredModIndexRecord> {
  const normalizedHash = sha256.toLowerCase();
  const existing = await getModIndexRecord(kv, normalizedHash);

  const heroSlug =
    meta.heroSlug && isValidHeroSlug(meta.heroSlug)
      ? meta.heroSlug.toLowerCase()
      : existing?.heroSlug ?? "unknown";
  const sanitizedMetaName =
    meta.displayName && meta.displayName.trim().length > 0
      ? sanitizeDisplayName(meta.displayName, 64)
      : undefined;
  const displayName =
    sanitizedMetaName || existing?.displayName || `slice-${normalizedHash.slice(0, 12)}`;

  const initialSourceNsfw = meta.allowNsfwMutation === false ? false : meta.uploaderNsfw;

  // Never allow duplicate/re-uploaders to mutate sourceNsfw on an existing index record,
  // and never let an R2 slice upload inherit source="gamebanana"/verifiedSfw from an unbacked
  // flag-only stub created via /v1/flag gbModId fallback.
  const existingHasVerifiedGbUrl =
    existing !== null &&
    existing.source === "gamebanana" &&
    existing.downloadUrl !== undefined &&
    isAllowedGameBananaUrl(existing.downloadUrl);
  const existingIsUnbackedStub =
    existing !== null && !existingHasVerifiedGbUrl && existing.r2Stored !== true;
  const base: StoredModIndexRecord = existing
    ? {
        ...existing,
        source: existingHasVerifiedGbUrl ? "gamebanana" : "r2",
        ...(existingHasVerifiedGbUrl
          ? {}
          : { gbModId: undefined, gbFileId: undefined, verifiedSfw: false }),
        r2Stored: true,
        downloadUrl: existingHasVerifiedGbUrl
          ? existing.downloadUrl
          : sliceDownloadRoute(normalizedHash),
        heroSlug: existing.heroSlug && existing.heroSlug !== "unknown" ? existing.heroSlug : heroSlug,
        displayName: existingIsUnbackedStub
          ? sanitizedMetaName || existing.displayName || `slice-${normalizedHash.slice(0, 12)}`
          : existing.displayName ?? displayName,
        byteSize: existing.byteSize ?? meta.byteSize,
        hasVisuals: existing.hasVisuals ?? meta.hasVisuals,
        hasAudio: existing.hasAudio ?? meta.hasAudio,
        sourceNsfw: existingIsUnbackedStub
          ? existing.sourceNsfw || initialSourceNsfw
          : existing.sourceNsfw,
        updatedAt: nowIso,
      }
    : {
        sha256: normalizedHash,
        source: "r2",
        r2Stored: true,
        downloadUrl: sliceDownloadRoute(normalizedHash),
        heroSlug,
        displayName,
        byteSize: meta.byteSize,
        hasVisuals: meta.hasVisuals,
        hasAudio: meta.hasAudio,
        sourceNsfw: initialSourceNsfw,
        nsfw: initialSourceNsfw,
        verifiedSfw: false,
        blocked: false,
        flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
        flagReporters: emptyFlagReporters(),
        flagReporterIps: emptyFlagReporters(),
        updatedAt: nowIso,
      };

  const finalized = recomputeModSafety(base, thresholds);
  // Skip redundant KV writes on unchanged deduplicated uploads (saves KV write quota and
  // avoids Cloudflare KV's 1 write/sec/key limit when multiple players share a popular mod).
  if (
    existing !== null &&
    existing.source === finalized.source &&
    existing.r2Stored === finalized.r2Stored &&
    existing.downloadUrl === finalized.downloadUrl &&
    existing.heroSlug === finalized.heroSlug &&
    existing.displayName === finalized.displayName &&
    existing.byteSize === finalized.byteSize &&
    existing.hasVisuals === finalized.hasVisuals &&
    existing.hasAudio === finalized.hasAudio &&
    existing.sourceNsfw === finalized.sourceNsfw &&
    existing.nsfw === finalized.nsfw &&
    existing.verifiedSfw === finalized.verifiedSfw &&
    existing.blocked === finalized.blocked
  ) {
    return existing;
  }
  await putModIndexRecord(kv, finalized);
  return finalized;
}

export function buildDescriptorFromIndex(
  entry: ModIndexEntry,
  fallbackMeta?: Partial<Pick<HeroModDescriptor, "heroSlug" | "displayName" | "byteSize" | "hasVisuals" | "hasAudio">>,
): HeroModDescriptor {
  return {
    heroSlug: entry.heroSlug ?? fallbackMeta?.heroSlug ?? "unknown",
    sliceSha256: entry.sha256,
    source: entry.source,
    ...(entry.gbModId !== undefined ? { gbModId: entry.gbModId } : {}),
    ...(entry.gbFileId !== undefined ? { gbFileId: entry.gbFileId } : {}),
    downloadUrl: entry.downloadUrl ?? sliceDownloadRoute(entry.sha256),
    displayName: entry.displayName ?? fallbackMeta?.displayName ?? `slice-${entry.sha256.slice(0, 12)}`,
    byteSize: entry.byteSize ?? fallbackMeta?.byteSize ?? 0,
    hasVisuals: entry.hasVisuals ?? fallbackMeta?.hasVisuals ?? true,
    hasAudio: entry.hasAudio ?? fallbackMeta?.hasAudio ?? false,
    nsfw: entry.nsfw,
    verifiedSfw: entry.verifiedSfw,
  };
}

export interface RecordModFlagOptions {
  nowIso?: string;
  reporterIpBucket?: string | null;
  /** Size of an existing R2 object when MOD_INDEX has no entry yet. If omitted and KV misses, returns null. */
  r2FallbackSize?: number;
  /** Verified GameBanana mod record when flagging a GB mod hash not yet indexed under sha256:<hash>. */
  gbFallbackMod?: GbModMetaRecord;
}

export async function recordModFlag(
  kv: KVNamespace,
  sha256: string,
  deviceId: string,
  reason: FlagReason,
  thresholds: FlagThresholds,
  optionsOrNowIso: RecordModFlagOptions | string = {},
): Promise<FlagResponse | null> {
  const options: RecordModFlagOptions =
    typeof optionsOrNowIso === "string" ? { nowIso: optionsOrNowIso } : optionsOrNowIso;
  const nowIso = options.nowIso ?? new Date().toISOString();
  const reporterIpBucket = options.reporterIpBucket ?? null;

  const normalizedHash = sha256.toLowerCase();
  const normalizedDevice = deviceId.toLowerCase();
  const existing = await getModIndexRecord(kv, normalizedHash);

  if (!existing && options.r2FallbackSize === undefined && !options.gbFallbackMod) {
    // Reject flagging unknown/unbacked hashes so attackers cannot create phantom KV records.
    return null;
  }

  const record: StoredModIndexRecord = existing
    ? existing
    : options.gbFallbackMod
      ? {
          sha256: normalizedHash,
          source: "gamebanana",
          gbModId: options.gbFallbackMod.gbModId,
          displayName: options.gbFallbackMod.displayName,
          sourceNsfw: options.gbFallbackMod.nsfw,
          nsfw: options.gbFallbackMod.nsfw,
          verifiedSfw: !options.gbFallbackMod.nsfw && !options.gbFallbackMod.blocked,
          blocked: Boolean(options.gbFallbackMod.blocked),
          flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
          flagReporters: emptyFlagReporters(),
          flagReporterIps: emptyFlagReporters(),
          updatedAt: nowIso,
        }
      : {
          sha256: normalizedHash,
          source: "r2",
          r2Stored: true,
          downloadUrl: sliceDownloadRoute(normalizedHash),
          byteSize: options.r2FallbackSize,
          sourceNsfw: false,
          nsfw: false,
          verifiedSfw: false,
          blocked: false,
          flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
          flagReporters: emptyFlagReporters(),
          flagReporterIps: emptyFlagReporters(),
          updatedAt: nowIso,
        };

  if (!record.flagReporterIps) {
    record.flagReporterIps = emptyFlagReporters();
  }

  const deviceList = record.flagReporters[reason];
  const ipList = record.flagReporterIps[reason];
  const alreadyReportedByDevice = deviceList.includes(normalizedDevice);
  const alreadyReportedByIp =
    reporterIpBucket !== null && ipList.includes(reporterIpBucket);
  const atCap = deviceList.length >= MAX_STORED_FLAG_REPORTERS;

  if (!alreadyReportedByDevice && !alreadyReportedByIp && !atCap) {
    deviceList.push(normalizedDevice);
    if (reporterIpBucket !== null && ipList.length < MAX_STORED_FLAG_REPORTERS) {
      ipList.push(reporterIpBucket);
    }
    record.updatedAt = nowIso;
    const updated = recomputeModSafety(record, thresholds);
    await putModIndexRecord(kv, updated);
    return {
      sha256: normalizedHash,
      reason,
      accepted: true,
      nsfw: updated.nsfw,
      verifiedSfw: updated.verifiedSfw,
      blocked: updated.blocked,
      flagCounts: updated.flagCounts,
    };
  }

  const unchanged = recomputeModSafety(record, thresholds);
  return {
    sha256: normalizedHash,
    reason,
    accepted: false,
    nsfw: unchanged.nsfw,
    verifiedSfw: unchanged.verifiedSfw,
    blocked: unchanged.blocked,
    flagCounts: unchanged.flagCounts,
  };
}

export function computeReportCount(flagCounts?: ModFlagCounts): number {
  if (!flagCounts) {
    return 0;
  }
  return (flagCounts.nsfw ?? 0) + (flagCounts.broken ?? 0) + (flagCounts.cheat ?? 0);
}

/**
 * Enriches and validates a decoupled AudioLayerDescriptor against authoritative
 * KV MOD_INDEX and R2 MOD_SLICES state.
 * Clients can never forge verifiedSfw, source="gamebanana", downloadUrl, or reportCount.
 * Returns null if the audio layer is blocked, has an unverified/invalid GameBanana claim
 * with no R2 fallback, or is an R2 audio layer absent from MOD_SLICES.
 */
export async function enrichAudioLayerDescriptor(
  kv: KVNamespace,
  audioLayer: AudioLayerDescriptor,
  r2?: R2Bucket,
): Promise<AudioLayerDescriptor | null> {
  const sha256 = audioLayer.sliceSha256.toLowerCase();
  const [hashRecord, initialGbRecord] = await Promise.all([
    getModIndexRecord(kv, sha256),
    audioLayer.gbModId !== undefined
      ? getGbModRecord(kv, audioLayer.gbModId)
      : Promise.resolve(null),
  ]);
  const authoritativeGbRecord =
    hashRecord?.gbModId !== undefined
      ? hashRecord.gbModId === audioLayer.gbModId
        ? initialGbRecord
        : await getGbModRecord(kv, hashRecord.gbModId)
      : null;
  const gbRecord =
    hashRecord?.gbModId !== undefined ? authoritativeGbRecord : initialGbRecord;

  if (hashRecord?.blocked || gbRecord?.blocked) {
    return null;
  }

  const gbNsfw = gbRecord?.nsfw ?? false;
  const indexNsfw = hashRecord?.nsfw ?? false;
  const nsfw = Boolean(audioLayer.nsfw) || indexNsfw || gbNsfw;
  const reportCount = computeReportCount(hashRecord?.flagCounts);

  const effectiveGbFileId = hashRecord?.gbFileId ?? audioLayer.gbFileId;
  const matchedCleanGbFile =
    gbRecord && !gbRecord.blocked && effectiveGbFileId !== undefined
      ? gbRecord.files.find(
          (f) =>
            f.gbFileId === effectiveGbFileId &&
            !f.avPending &&
            !f.unsafe &&
            (!f.sha256 || f.sha256 === sha256) &&
            isAllowedGameBananaUrl(f.downloadUrl),
        )
      : undefined;

  let source: ModSource;
  let gbModId: number | undefined;
  let gbFileId: number | undefined;
  let downloadUrl: string | undefined;
  let verifiedSfw = false;
  let r2HeadSize: number | undefined;

  if (hashRecord) {
    if (hashRecord.source === "gamebanana" && !hashRecord.avPending) {
      if (hashRecord.downloadUrl && isAllowedGameBananaUrl(hashRecord.downloadUrl)) {
        source = "gamebanana";
        gbModId = hashRecord.gbModId ?? audioLayer.gbModId;
        gbFileId = hashRecord.gbFileId ?? audioLayer.gbFileId;
        downloadUrl = hashRecord.downloadUrl;
        verifiedSfw = !nsfw && !hashRecord.nsfw && !hashRecord.blocked && hashRecord.verifiedSfw;
      } else if (matchedCleanGbFile) {
        source = "gamebanana";
        gbModId = hashRecord.gbModId ?? gbRecord?.gbModId;
        gbFileId = matchedCleanGbFile.gbFileId;
        downloadUrl = matchedCleanGbFile.downloadUrl;
        verifiedSfw =
          !nsfw &&
          !hashRecord.nsfw &&
          !hashRecord.blocked &&
          !(gbRecord?.nsfw ?? false);
      } else {
        const head = r2 ? await r2.head(r2SliceKey(sha256)) : null;
        const hasVerifiedR2 = r2 ? head !== null : Boolean(hashRecord.r2Stored);
        if (!hasVerifiedR2) {
          return null;
        }
        source = "r2";
        downloadUrl = sliceDownloadRoute(sha256);
        verifiedSfw = false;
        r2HeadSize = head?.size;
      }
    } else if (hashRecord.source === "gamebanana") {
      // Pending AV scan on hash-indexed GameBanana audio file: never grant verifiedSfw.
      verifiedSfw = false;
      const head = r2 ? await r2.head(r2SliceKey(sha256)) : null;
      const hasVerifiedR2 = r2 ? head !== null : Boolean(hashRecord.r2Stored);
      if (hasVerifiedR2) {
        source = "r2";
        downloadUrl = sliceDownloadRoute(sha256);
        r2HeadSize = head?.size;
      } else if (hashRecord.downloadUrl && isAllowedGameBananaUrl(hashRecord.downloadUrl)) {
        source = "gamebanana";
        gbModId = hashRecord.gbModId ?? audioLayer.gbModId;
        gbFileId = hashRecord.gbFileId ?? audioLayer.gbFileId;
        downloadUrl = hashRecord.downloadUrl;
      } else {
        return null;
      }
    } else {
      const head = r2 ? await r2.head(r2SliceKey(sha256)) : null;
      const hasVerifiedR2 = r2 ? head !== null : hashRecord.r2Stored !== false;
      if (!hasVerifiedR2) {
        return null;
      }
      source = "r2";
      downloadUrl = sliceDownloadRoute(sha256);
      verifiedSfw = false;
      r2HeadSize = head?.size;
    }
  } else if (audioLayer.source === "gamebanana") {
    if (gbRecord && !gbRecord.blocked && matchedCleanGbFile) {
      source = "gamebanana";
      gbModId = gbRecord.gbModId;
      gbFileId = matchedCleanGbFile.gbFileId;
      downloadUrl = matchedCleanGbFile.downloadUrl;
      verifiedSfw = !nsfw && !gbRecord.nsfw;
    } else {
      const head = r2 ? await r2.head(r2SliceKey(sha256)) : null;
      if (!head) {
        return null;
      }
      source = "r2";
      downloadUrl = sliceDownloadRoute(sha256);
      verifiedSfw = false;
      r2HeadSize = head.size;
    }
  } else {
    if (r2) {
      const head = await r2.head(r2SliceKey(sha256));
      if (!head) {
        return null;
      }
      r2HeadSize = head.size;
    }
    source = "r2";
    downloadUrl = sliceDownloadRoute(sha256);
    verifiedSfw = false;
  }

  const byteSize =
    hashRecord?.byteSize !== undefined && hashRecord.byteSize > 0
      ? hashRecord.byteSize
      : r2HeadSize !== undefined && r2HeadSize > 0
        ? r2HeadSize
        : audioLayer.byteSize;

  return {
    sliceSha256: sha256,
    source,
    ...(gbModId !== undefined ? { gbModId } : {}),
    ...(gbFileId !== undefined ? { gbFileId } : {}),
    ...(downloadUrl !== undefined ? { downloadUrl } : {}),
    displayName: sanitizeDisplayName(audioLayer.displayName, 64),
    byteSize,
    nsfw,
    verifiedSfw,
    reportCount,
  };
}

/**
 * Enriches a client-submitted HeroModDescriptor with authoritative KV MOD_INDEX state.
 * Clients can never downgrade server-side NSFW flags, spoof source="gamebanana",
 * inject untrusted downloadUrls, forge verifiedSfw, or forge reportCount.
 * Returns null if the primary mod is blocked (cheat threshold exceeded or GB mod blocked).
 * If a decoupled audioLayer fails validation or is blocked, only audioLayer is dropped.
 */
export async function enrichHeroModDescriptor(
  kv: KVNamespace,
  descriptor: HeroModDescriptor,
  r2?: R2Bucket,
): Promise<HeroModDescriptor | null> {
  const sha256 = descriptor.sliceSha256.toLowerCase();
  const [hashRecord, initialGbRecord] = await Promise.all([
    getModIndexRecord(kv, sha256),
    descriptor.gbModId !== undefined ? getGbModRecord(kv, descriptor.gbModId) : Promise.resolve(null),
  ]);
  const authoritativeGbRecord =
    hashRecord?.gbModId !== undefined
      ? hashRecord.gbModId === descriptor.gbModId
        ? initialGbRecord
        : await getGbModRecord(kv, hashRecord.gbModId)
      : null;
  const gbRecord =
    hashRecord?.gbModId !== undefined ? authoritativeGbRecord : initialGbRecord;

  if (hashRecord?.blocked || gbRecord?.blocked) {
    return null;
  }

  const gbNsfw = gbRecord?.nsfw ?? false;
  const indexNsfw = hashRecord?.nsfw ?? false;
  const nsfw = Boolean(descriptor.nsfw) || indexNsfw || gbNsfw;
  const reportCount = computeReportCount(hashRecord?.flagCounts);

  const effectiveGbFileId = hashRecord?.gbFileId ?? descriptor.gbFileId;
  const matchedCleanGbFile =
    gbRecord && !gbRecord.blocked && effectiveGbFileId !== undefined
      ? gbRecord.files.find(
          (f) =>
            f.gbFileId === effectiveGbFileId &&
            !f.avPending &&
            !f.unsafe &&
            (!f.sha256 || f.sha256 === sha256) &&
            isAllowedGameBananaUrl(f.downloadUrl),
        )
      : undefined;

  let source: ModSource;
  let gbModId: number | undefined;
  let gbFileId: number | undefined;
  let downloadUrl: string | undefined;
  let verifiedSfw = false;

  if (hashRecord) {
    if (hashRecord.source === "gamebanana" && !hashRecord.avPending) {
      if (hashRecord.downloadUrl && isAllowedGameBananaUrl(hashRecord.downloadUrl)) {
        source = "gamebanana";
        gbModId = hashRecord.gbModId ?? descriptor.gbModId;
        gbFileId = hashRecord.gbFileId ?? descriptor.gbFileId;
        downloadUrl = hashRecord.downloadUrl;
        verifiedSfw =
          !nsfw && !hashRecord.nsfw && !hashRecord.blocked && hashRecord.verifiedSfw;
      } else if (matchedCleanGbFile) {
        source = "gamebanana";
        gbModId = hashRecord.gbModId ?? gbRecord?.gbModId;
        gbFileId = matchedCleanGbFile.gbFileId;
        downloadUrl = matchedCleanGbFile.downloadUrl;
        verifiedSfw =
          !nsfw &&
          !hashRecord.nsfw &&
          !hashRecord.blocked &&
          !(gbRecord?.nsfw ?? false);
      } else {
        // Flag-only stub or unverified GB file claim: downgrade to R2 and never grant verifiedSfw.
        const hasVerifiedR2 =
          Boolean(hashRecord.r2Stored) &&
          (r2 ? (await r2.head(r2SliceKey(sha256))) !== null : true);
        source = "r2";
        downloadUrl = hasVerifiedR2 ? sliceDownloadRoute(sha256) : undefined;
        verifiedSfw = false;
      }
    } else if (hashRecord.source === "gamebanana") {
      // Pending AV scan on hash-indexed GameBanana file: never grant verifiedSfw.
      // Only serve from R2 when an R2 copy is recorded AND verified present in R2 (when R2 is
      // provided); otherwise keep the verified GB index downloadUrl (with verifiedSfw=false)
      // instead of downgrading to an unbacked source="r2" URL that 404s.
      verifiedSfw = false;
      const hasVerifiedR2 =
        Boolean(hashRecord.r2Stored) &&
        (r2 ? (await r2.head(r2SliceKey(sha256))) !== null : true);
      if (hasVerifiedR2) {
        source = "r2";
        downloadUrl = sliceDownloadRoute(sha256);
      } else if (hashRecord.downloadUrl && isAllowedGameBananaUrl(hashRecord.downloadUrl)) {
        source = "gamebanana";
        gbModId = hashRecord.gbModId ?? descriptor.gbModId;
        gbFileId = hashRecord.gbFileId ?? descriptor.gbFileId;
        downloadUrl = hashRecord.downloadUrl;
      } else {
        return null;
      }
    } else {
      // A stale index entry must not advertise a deleted primary slice.
      if (r2 && !(await r2.head(r2SliceKey(sha256)))) {
        return null;
      }
      source = "r2";
      downloadUrl = sliceDownloadRoute(sha256);
      verifiedSfw = false;
    }
  } else if (descriptor.source === "gamebanana") {
    // Preserve source="gamebanana" with canonical downloadUrl whenever gbRecord is not blocked
    // and gbFileId matches an explicit clean file in gbRecord.files (even for NSFW GB mods,
    // which remain nsfw=true & verifiedSfw=false so players with hideNsfw=false can still sync them).
    if (gbRecord && !gbRecord.blocked && matchedCleanGbFile) {
      source = "gamebanana";
      gbModId = gbRecord.gbModId;
      gbFileId = matchedCleanGbFile.gbFileId;
      downloadUrl = matchedCleanGbFile.downloadUrl;
      verifiedSfw = !nsfw && !gbRecord.nsfw;
    } else {
      // Downgrade unverified GameBanana claims to R2, deny verifiedSfw, and drop untrusted downloadUrl.
      source = "r2";
      verifiedSfw = false;
      downloadUrl = undefined;
    }
  } else {
    source = "r2";
    downloadUrl = sliceDownloadRoute(sha256);
    verifiedSfw = false;
  }

  const hadInputAudioLayer = descriptor.audioLayer !== undefined;
  const enrichedAudioLayer = descriptor.audioLayer
    ? await enrichAudioLayerDescriptor(kv, descriptor.audioLayer, r2).catch(() => null)
    : null;
  const hasAudio = enrichedAudioLayer
    ? descriptor.hasAudio
    : hadInputAudioLayer
      ? (hashRecord?.hasAudio ?? (!descriptor.hasVisuals && descriptor.hasAudio))
      : descriptor.hasAudio;

  return {
    heroSlug: descriptor.heroSlug.toLowerCase(),
    sliceSha256: sha256,
    source,
    ...(gbModId !== undefined ? { gbModId } : {}),
    ...(gbFileId !== undefined ? { gbFileId } : {}),
    ...(downloadUrl !== undefined ? { downloadUrl } : {}),
    displayName: descriptor.displayName,
    byteSize: hashRecord?.byteSize ?? descriptor.byteSize,
    hasVisuals: descriptor.hasVisuals,
    hasAudio,
    nsfw,
    verifiedSfw,
    ...(enrichedAudioLayer ? { audioLayer: enrichedAudioLayer } : {}),
    reportCount,
  };
}
