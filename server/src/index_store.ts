import {
  DEFAULT_CHEAT_FLAG_THRESHOLD,
  DEFAULT_NSFW_FLAG_THRESHOLD,
  type FlagReason,
  type FlagResponse,
  type HeroModDescriptor,
  type ModFlagCounts,
  type ModIndexEntry,
  SYNCLOCK_BUNDLE_MAGIC,
  VPK_MAGIC_U32_LE,
  isAllowedGameBananaUrl,
  isValidHeroSlug,
  isValidSha256,
  sliceDownloadRoute,
} from "./protocol";

export interface FlagThresholds {
  nsfw: number;
  cheat: number;
}

export interface StoredModIndexRecord extends ModIndexEntry {
  sourceNsfw: boolean;
  flagReporters: Record<FlagReason, string[]>;
}

export interface GbIndexedFile {
  gbFileId: number;
  fileName: string;
  downloadUrl: string;
  byteSize: number;
  md5Checksum?: string;
  sha256?: string;
}

export interface GbModMetaRecord {
  gbModId: number;
  displayName: string;
  nsfw: boolean;
  hasContentRatings: boolean;
  categoryName?: string;
  dateModified?: number;
  files: GbIndexedFile[];
  updatedAt: string;
}

export type SliceFormat = "vpk" | "synclock_bundle";

export const GB_SYNC_STATE_KEY = "gb:sync:state";

export function modIndexKey(sha256: string): string {
  return `sha256:${sha256.toLowerCase()}`;
}

export function gbModKey(gbModId: number): string {
  return `gb:mod:${gbModId}`;
}

export function r2SliceKey(sha256: string): string {
  return `slices/${sha256.toLowerCase()}`;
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
    bytes[0] === SYNCLOCK_BUNDLE_MAGIC.charCodeAt(0) &&
    bytes[1] === SYNCLOCK_BUNDLE_MAGIC.charCodeAt(1) &&
    bytes[2] === SYNCLOCK_BUNDLE_MAGIC.charCodeAt(2) &&
    bytes[3] === SYNCLOCK_BUNDLE_MAGIC.charCodeAt(3)
  ) {
    return "synclock_bundle";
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
  const verifiedSfw = record.source === "gamebanana" && !nsfw && !blocked;

  return {
    ...record,
    nsfw,
    verifiedSfw,
    blocked,
    flagCounts,
  };
}

export function toPublicModIndexEntry(record: StoredModIndexRecord): ModIndexEntry {
  return {
    sha256: record.sha256,
    source: record.source,
    ...(record.gbModId !== undefined ? { gbModId: record.gbModId } : {}),
    ...(record.gbFileId !== undefined ? { gbFileId: record.gbFileId } : {}),
    ...(record.downloadUrl !== undefined ? { downloadUrl: record.downloadUrl } : {}),
    ...(record.displayName !== undefined ? { displayName: record.displayName } : {}),
    ...(record.heroSlug !== undefined ? { heroSlug: record.heroSlug } : {}),
    ...(record.byteSize !== undefined ? { byteSize: record.byteSize } : {}),
    ...(record.hasVisuals !== undefined ? { hasVisuals: record.hasVisuals } : {}),
    ...(record.hasAudio !== undefined ? { hasAudio: record.hasAudio } : {}),
    nsfw: record.nsfw,
    verifiedSfw: record.verifiedSfw,
    blocked: record.blocked,
    flagCounts: {
      nsfw: record.flagCounts.nsfw,
      broken: record.flagCounts.broken,
      cheat: record.flagCounts.cheat,
    },
    updatedAt: record.updatedAt,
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
  const rawReporters = (obj.flagReporters ?? {}) as Partial<Record<FlagReason, unknown>>;
  const reporters: Record<FlagReason, string[]> = {
    nsfw: Array.isArray(rawReporters.nsfw)
      ? rawReporters.nsfw.filter((v): v is string => typeof v === "string")
      : [],
    broken: Array.isArray(rawReporters.broken)
      ? rawReporters.broken.filter((v): v is string => typeof v === "string")
      : [],
    cheat: Array.isArray(rawReporters.cheat)
      ? rawReporters.cheat.filter((v): v is string => typeof v === "string")
      : [],
  };

  const rawCounts = (obj.flagCounts ?? {}) as Partial<ModFlagCounts>;
  const flagCounts: ModFlagCounts = {
    nsfw: typeof rawCounts.nsfw === "number" ? rawCounts.nsfw : reporters.nsfw.length,
    broken: typeof rawCounts.broken === "number" ? rawCounts.broken : reporters.broken.length,
    cheat: typeof rawCounts.cheat === "number" ? rawCounts.cheat : reporters.cheat.length,
  };

  const nsfw = Boolean(obj.nsfw);
  const blocked = Boolean(obj.blocked);
  const sourceNsfw = typeof obj.sourceNsfw === "boolean" ? obj.sourceNsfw : nsfw;
  const verifiedSfw =
    source === "gamebanana" && !nsfw && !blocked && (obj.verifiedSfw === undefined ? true : Boolean(obj.verifiedSfw));

  return {
    sha256: obj.sha256.toLowerCase(),
    source,
    ...(typeof obj.gbModId === "number" ? { gbModId: obj.gbModId } : {}),
    ...(typeof obj.gbFileId === "number" ? { gbFileId: obj.gbFileId } : {}),
    ...(typeof obj.downloadUrl === "string" ? { downloadUrl: obj.downloadUrl } : {}),
    ...(typeof obj.displayName === "string" ? { displayName: obj.displayName } : {}),
    ...(typeof obj.heroSlug === "string" ? { heroSlug: obj.heroSlug } : {}),
    ...(typeof obj.byteSize === "number" ? { byteSize: obj.byteSize } : {}),
    ...(typeof obj.hasVisuals === "boolean" ? { hasVisuals: obj.hasVisuals } : {}),
    ...(typeof obj.hasAudio === "boolean" ? { hasAudio: obj.hasAudio } : {}),
    sourceNsfw,
    nsfw,
    verifiedSfw,
    blocked,
    flagCounts,
    flagReporters: reporters,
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
  const displayName =
    meta.displayName?.trim() || existing?.displayName || `slice-${normalizedHash.slice(0, 12)}`;

  const base: StoredModIndexRecord = existing
    ? {
        ...existing,
        downloadUrl: existing.downloadUrl ?? sliceDownloadRoute(normalizedHash),
        heroSlug: existing.heroSlug && existing.heroSlug !== "unknown" ? existing.heroSlug : heroSlug,
        displayName: existing.displayName ?? displayName,
        byteSize: meta.byteSize,
        hasVisuals: existing.hasVisuals ?? meta.hasVisuals,
        hasAudio: existing.hasAudio ?? meta.hasAudio,
        sourceNsfw: existing.sourceNsfw || meta.uploaderNsfw,
        updatedAt: nowIso,
      }
    : {
        sha256: normalizedHash,
        source: "r2",
        downloadUrl: sliceDownloadRoute(normalizedHash),
        heroSlug,
        displayName,
        byteSize: meta.byteSize,
        hasVisuals: meta.hasVisuals,
        hasAudio: meta.hasAudio,
        sourceNsfw: meta.uploaderNsfw,
        nsfw: meta.uploaderNsfw,
        verifiedSfw: false,
        blocked: false,
        flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
        flagReporters: emptyFlagReporters(),
        updatedAt: nowIso,
      };

  const finalized = recomputeModSafety(base, thresholds);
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

export async function recordModFlag(
  kv: KVNamespace,
  sha256: string,
  deviceId: string,
  reason: FlagReason,
  thresholds: FlagThresholds,
  nowIso = new Date().toISOString(),
): Promise<FlagResponse> {
  const normalizedHash = sha256.toLowerCase();
  const normalizedDevice = deviceId.toLowerCase();
  const existing = await getModIndexRecord(kv, normalizedHash);

  const record: StoredModIndexRecord = existing ?? {
    sha256: normalizedHash,
    source: "r2",
    sourceNsfw: false,
    nsfw: false,
    verifiedSfw: false,
    blocked: false,
    flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
    flagReporters: emptyFlagReporters(),
    updatedAt: nowIso,
  };

  const list = record.flagReporters[reason];
  const alreadyReported = list.includes(normalizedDevice);

  if (!alreadyReported) {
    list.push(normalizedDevice);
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

/**
 * Enriches a client-submitted HeroModDescriptor with authoritative KV MOD_INDEX state.
 * Clients can never downgrade server-side NSFW flags or forge verifiedSfw.
 * Returns null if the mod is blocked (cheat threshold exceeded).
 */
export async function enrichHeroModDescriptor(
  kv: KVNamespace,
  descriptor: HeroModDescriptor,
): Promise<HeroModDescriptor | null> {
  const sha256 = descriptor.sliceSha256.toLowerCase();
  const [hashRecord, gbRecord] = await Promise.all([
    getModIndexRecord(kv, sha256),
    descriptor.gbModId !== undefined ? getGbModRecord(kv, descriptor.gbModId) : Promise.resolve(null),
  ]);

  if (hashRecord?.blocked) {
    return null;
  }

  const gbNsfw = gbRecord?.nsfw ?? false;
  const indexNsfw = hashRecord?.nsfw ?? false;
  const nsfw = Boolean(descriptor.nsfw) || indexNsfw || gbNsfw;

  const source = hashRecord?.source ?? descriptor.source;
  const gbModId = hashRecord?.gbModId ?? descriptor.gbModId;
  const gbFileId = hashRecord?.gbFileId ?? descriptor.gbFileId;

  const isVerifiedGameBanana =
    source === "gamebanana" &&
    !nsfw &&
    ((hashRecord !== null && hashRecord.source === "gamebanana" && hashRecord.verifiedSfw) ||
      (gbRecord !== null && !gbRecord.nsfw));

  let downloadUrl: string | undefined;
  if (source === "r2") {
    downloadUrl = sliceDownloadRoute(sha256);
  } else if (hashRecord?.downloadUrl && isAllowedGameBananaUrl(hashRecord.downloadUrl)) {
    downloadUrl = hashRecord.downloadUrl;
  } else if (isAllowedGameBananaUrl(descriptor.downloadUrl)) {
    downloadUrl = descriptor.downloadUrl;
  } else if (gbRecord && gbFileId !== undefined) {
    const matchedFile = gbRecord.files.find((f) => f.gbFileId === gbFileId);
    if (matchedFile && isAllowedGameBananaUrl(matchedFile.downloadUrl)) {
      downloadUrl = matchedFile.downloadUrl;
    }
  }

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
    hasAudio: descriptor.hasAudio,
    nsfw,
    verifiedSfw: isVerifiedGameBanana,
  };
}
