import {
  GB_SYNC_STATE_KEY,
  type FlagThresholds,
  type GbIndexedFile,
  type GbModMetaRecord,
  type StoredModIndexRecord,
  emptyFlagReporters,
  gbModKey,
  getGbModRecord,
  getModIndexRecord,
  putGbModRecord,
  putModIndexRecord,
  recomputeModSafety,
  resolveFlagThresholds,
} from "./index_store";
import {
  GAMEBANANA_DEADLOCK_GAME_ID,
  isAllowedGameBananaUrl,
  isHexOfLength,
  isValidSha256,
  sliceDownloadRoute,
} from "./protocol";
import type { Env } from "./index";

const GB_API_BASE = "https://gamebanana.com/apiv11";
const DEFAULT_TIMEOUT_MS = 10_000;
const DEFAULT_MAX_PAGES = 5;
const DEFAULT_PER_PAGE = 50;
const DEFAULT_MAX_PROFILE_FETCHES = 25;
/** Cap per-cron KV writes so initial catalog backfill never exhausts Cloudflare KV's 1,000/day free tier. */
const DEFAULT_MAX_KV_WRITES = 150;
export const MAX_GB_JSON_BYTES = 5 * 1024 * 1024;
const MAX_GB_REDIRECTS = 3;
const ALLOWED_GB_API_HOSTS = new Set(["gamebanana.com", "www.gamebanana.com"]);

/** GameBanana API v11 Mod/Index rejects `_nPerpage > 50` with HTTP 400 INVALID_PERPAGE. */
export const GB_MAX_PER_PAGE = 50;

/** Strict allowlist of safe Deadlock mod package/archive extensions. */
const ALLOWED_ARCHIVE_EXT_RE = /\.(vpk|zip|7z|rar)$/i;
const GB_DL_PATH_RE = /^\/dl\/\d+\/?$/;
const UNSAFE_ANALYSIS_RESULTS = new Set(["contains_exe", "infected", "malware", "virus"]);
const UNSAFE_AV_RESULTS = new Set(["infected", "malware", "virus", "flagged", "suspicious"]);

export interface GbIndexModSummary {
  gbModId: number;
  displayName: string;
  hasContentRatings: boolean;
  nsfw: boolean;
  hasFiles: boolean;
  isObsolete?: boolean;
  gameId?: number;
  categoryName?: string;
  subCategoryName?: string;
  dateModified?: number;
  dateUpdated?: number;
}

export interface GbUnavailableMod {
  gbModId: number;
  nsfw: boolean;
}

export interface GbIndexPage {
  records: GbIndexModSummary[];
  isComplete: boolean;
  rawRecordCount: number;
  recordCount?: number;
  perPage?: number;
  hasExplicitCompleteFlag?: boolean;
  unavailableModIds?: number[];
  unavailableMods?: GbUnavailableMod[];
}

export interface GbProfileParseResult {
  nsfw: boolean;
  hasContentRatings: boolean;
  contentRatings: string[];
  files: GbIndexedFile[];
  unsafeSha256s?: string[];
  hasPendingAvFiles: boolean;
  isObsolete: boolean;
  isWithheld: boolean;
  isTrashed: boolean;
  isPrivate: boolean;
  gameId?: number;
  categoryName?: string;
  subCategoryName?: string;
}

export interface GbSyncOptions {
  gameId?: number;
  maxPages?: number;
  perPage?: number;
  startPage?: number;
  fetchProfiles?: boolean;
  maxProfileFetches?: number;
  maxKvWrites?: number;
  forceRefresh?: boolean;
  timeoutMs?: number;
  fetchFn?: typeof fetch;
  nowIso?: string;
}

export interface GbSyncResult {
  gameId: number;
  pagesFetched: number;
  nextStartPage: number;
  modsIndexed: number;
  kvWrites: number;
  profilesFetched: number;
  nsfwCount: number;
  skippedCount: number;
  errors: string[];
  completedAt: string;
}

function asObject(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return null;
  }
  return value as Record<string, unknown>;
}

function asNonEmptyString(value: unknown): string | undefined {
  if (typeof value !== "string") {
    return undefined;
  }
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

function asPositiveInt(value: unknown): number | undefined {
  if (typeof value === "number" && Number.isInteger(value) && value > 0) {
    return value;
  }
  return undefined;
}

function asNonNegativeInt(value: unknown): number | undefined {
  if (typeof value === "number" && Number.isInteger(value) && value >= 0) {
    return value;
  }
  return undefined;
}

function asFiniteTimestamp(value: unknown): number | undefined {
  if (typeof value === "number" && Number.isFinite(value) && value > 0) {
    return value;
  }
  return undefined;
}

function clampPerPage(perPage: number): number {
  if (!Number.isFinite(perPage) || perPage < 1) {
    return DEFAULT_PER_PAGE;
  }
  return Math.min(GB_MAX_PER_PAGE, Math.max(1, Math.trunc(perPage)));
}

function clampPage(page: number): number {
  if (!Number.isFinite(page) || page < 1) {
    return 1;
  }
  return Math.max(1, Math.trunc(page));
}

function isTruthyRatingValue(value: unknown): boolean {
  if (typeof value === "string") {
    return value.trim().length > 0;
  }
  return Boolean(value);
}

export function extractGbContentRatingCodes(value: unknown): string[] {
  if (Array.isArray(value)) {
    const codes: string[] = [];
    for (const entry of value) {
      if (typeof entry === "string" && entry.trim().length > 0) {
        codes.push(entry.trim().toLowerCase());
      }
    }
    return codes;
  }
  const obj = asObject(value);
  if (!obj) {
    return [];
  }
  const codes: string[] = [];
  for (const [key, entry] of Object.entries(obj)) {
    if (key.trim().length > 0 && isTruthyRatingValue(entry)) {
      codes.push(key.trim().toLowerCase());
    }
  }
  return codes;
}

function hasNonEmptyContentRatings(value: unknown): boolean {
  if (Array.isArray(value)) {
    return value.some(isTruthyRatingValue);
  }
  const obj = asObject(value);
  if (!obj) {
    return false;
  }
  return Object.values(obj).some(isTruthyRatingValue);
}

export function isGbRecordUnavailable(raw: Record<string, unknown>): boolean {
  return raw._bIsWithheld === true || raw._bIsTrashed === true || raw._bIsPrivate === true;
}

export function isGbRecordNsfw(raw: Record<string, unknown>): boolean {
  if (raw._bHasContentRatings === true) {
    return true;
  }
  if (raw._bIsNsfw === true) {
    return true;
  }
  if (hasNonEmptyContentRatings(raw._aContentRatings)) {
    return true;
  }
  const initialVisibility = asNonEmptyString(raw._sInitialVisibility)?.toLowerCase();
  if (initialVisibility === "hide" || initialVisibility === "warn") {
    return true;
  }
  return false;
}

export function isGbFileAvPending(fileObj: Record<string, unknown>): boolean {
  const avState = asNonEmptyString(fileObj._sAvState)?.toLowerCase();
  const analysisState = asNonEmptyString(fileObj._sAnalysisState)?.toLowerCase();
  return avState === "pending" || analysisState === "pending";
}

export function isUnsafeGbFile(fileObj: Record<string, unknown>, fileName: string): boolean {
  if (fileObj._bContainsExe === true) {
    return true;
  }

  // Strict allowlist: only VPK and standard mod archives (.vpk, .zip, .7z, .rar) are permitted.
  if (!ALLOWED_ARCHIVE_EXT_RE.test(fileName.trim())) {
    return true;
  }

  const warnings = asObject(fileObj._aAnalysisWarnings);
  if (warnings) {
    if (
      warnings.is_exe === true ||
      warnings.contains_exe === true ||
      warnings.contains_virus === true ||
      warnings.is_malware === true
    ) {
      return true;
    }
    if (Array.isArray(warnings.contains_exe) && warnings.contains_exe.length > 0) {
      return true;
    }
  }

  const analysisResult = asNonEmptyString(fileObj._sAnalysisResult)?.toLowerCase();
  if (analysisResult && UNSAFE_ANALYSIS_RESULTS.has(analysisResult)) {
    return true;
  }

  const avResult = asNonEmptyString(fileObj._sAvResult)?.toLowerCase();
  if (avResult) {
    if (UNSAFE_AV_RESULTS.has(avResult)) {
      return true;
    }
    const avState = asNonEmptyString(fileObj._sAvState)?.toLowerCase();
    if (avState === "done" && avResult !== "clean" && avResult !== "unknown") {
      return true;
    }
  }

  return false;
}

function normalizeGameBananaDownloadUrl(value: unknown): string | null {
  const trimmed = asNonEmptyString(value);
  if (!trimmed || !isAllowedGameBananaUrl(trimmed)) {
    return null;
  }
  try {
    const parsed = new URL(trimmed);
    const host = parsed.hostname.toLowerCase();
    if (host === "gamebanana.com") {
      return GB_DL_PATH_RE.test(parsed.pathname) ? trimmed : null;
    }
    if (host === "files.gamebanana.com") {
      return parsed.pathname.length > 1 ? trimmed : null;
    }
    return null;
  } catch {
    return null;
  }
}

function formatCategoryLabel(categoryName?: string, subCategoryName?: string): string | undefined {
  if (categoryName && subCategoryName && categoryName.toLowerCase() !== subCategoryName.toLowerCase()) {
    return `${categoryName} / ${subCategoryName}`;
  }
  return categoryName ?? subCategoryName;
}

function areGbFilesEqual(a: GbIndexedFile[], b: GbIndexedFile[]): boolean {
  if (a.length !== b.length) {
    return false;
  }
  for (let i = 0; i < a.length; i++) {
    const fa = a[i]!;
    const fb = b[i]!;
    if (
      fa.gbFileId !== fb.gbFileId ||
      fa.fileName !== fb.fileName ||
      fa.downloadUrl !== fb.downloadUrl ||
      fa.byteSize !== fb.byteSize ||
      fa.md5Checksum !== fb.md5Checksum ||
      fa.sha256 !== fb.sha256 ||
      Boolean(fa.avPending) !== Boolean(fb.avPending) ||
      Boolean(fa.unsafe) !== Boolean(fb.unsafe)
    ) {
      return false;
    }
  }
  return true;
}

function isGbModRecordSemanticallyEqual(a: GbModMetaRecord, b: GbModMetaRecord): boolean {
  return (
    a.gbModId === b.gbModId &&
    a.displayName === b.displayName &&
    a.nsfw === b.nsfw &&
    a.hasContentRatings === b.hasContentRatings &&
    Boolean(a.blocked) === Boolean(b.blocked) &&
    a.categoryName === b.categoryName &&
    a.dateModified === b.dateModified &&
    areGbFilesEqual(a.files, b.files)
  );
}

function isModIndexRecordSemanticallyEqual(
  a: StoredModIndexRecord,
  b: StoredModIndexRecord,
): boolean {
  return (
    a.sha256 === b.sha256 &&
    a.source === b.source &&
    a.gbModId === b.gbModId &&
    a.gbFileId === b.gbFileId &&
    a.downloadUrl === b.downloadUrl &&
    a.displayName === b.displayName &&
    a.heroSlug === b.heroSlug &&
    a.byteSize === b.byteSize &&
    a.hasVisuals === b.hasVisuals &&
    a.hasAudio === b.hasAudio &&
    a.sourceNsfw === b.sourceNsfw &&
    Boolean(a.r2Stored) === Boolean(b.r2Stored) &&
    Boolean(a.avPending) === Boolean(b.avPending) &&
    a.nsfw === b.nsfw &&
    a.verifiedSfw === b.verifiedSfw &&
    a.blocked === b.blocked &&
    a.flagCounts.nsfw === b.flagCounts.nsfw &&
    a.flagCounts.broken === b.flagCounts.broken &&
    a.flagCounts.cheat === b.flagCounts.cheat
  );
}

export function parseGbIndexResponse(json: unknown): GbIndexPage {
  const root = asObject(json);
  if (!root) {
    throw new Error("Invalid GameBanana Mod/Index payload");
  }

  const errorCode = asNonEmptyString(root._sErrorCode);
  if (errorCode) {
    const errorMessage = asNonEmptyString(root._sErrorMessage);
    throw new Error(
      `GameBanana Mod/Index error (${errorCode})${errorMessage ? `: ${errorMessage}` : ""}`,
    );
  }

  if (!Array.isArray(root._aRecords)) {
    throw new Error("Invalid GameBanana Mod/Index payload");
  }

  const metadata = asObject(root._aMetadata);
  const hasExplicitCompleteFlag = typeof metadata?._bIsComplete === "boolean";
  const isComplete = metadata?._bIsComplete === true;
  const recordCount = asNonNegativeInt(metadata?._nRecordCount);
  const perPage = asPositiveInt(metadata?._nPerpage);
  const rawRecordCount = root._aRecords.length;
  const records: GbIndexModSummary[] = [];
  const unavailableModIds: number[] = [];
  const unavailableMods: GbUnavailableMod[] = [];

  for (const item of root._aRecords) {
    const obj = asObject(item);
    if (!obj) {
      continue;
    }

    // Subfeed payloads can mix Mod, Sound, Request, Question, etc.; keep Mod records only.
    const modelName = asNonEmptyString(obj._sModelName);
    if (modelName !== undefined && modelName !== "Mod") {
      continue;
    }

    const id = asPositiveInt(obj._idRow);
    if (id === undefined) {
      continue;
    }

    if (isGbRecordUnavailable(obj)) {
      unavailableModIds.push(id);
      unavailableMods.push({ gbModId: id, nsfw: isGbRecordNsfw(obj) });
      continue;
    }

    const name = asNonEmptyString(obj._sName);
    if (!name) {
      continue;
    }

    const rootCategoryObj = asObject(obj._aRootCategory);
    const superCategoryObj = asObject(obj._aSuperCategory);
    const subCategoryObj = asObject(obj._aSubCategory);
    const categoryObj = asObject(obj._aCategory);

    const categoryName =
      asNonEmptyString(rootCategoryObj?._sName) ??
      asNonEmptyString(superCategoryObj?._sName) ??
      asNonEmptyString(categoryObj?._sName);
    const subCategoryName =
      asNonEmptyString(subCategoryObj?._sName) ??
      (superCategoryObj ? asNonEmptyString(categoryObj?._sName) : undefined);

    const gameObj = asObject(obj._aGame);
    const gameId = asPositiveInt(gameObj?._idRow);

    const tsModified = asFiniteTimestamp(obj._tsDateModified);
    const tsUpdated = asFiniteTimestamp(obj._tsDateUpdated);
    const tsAdded = asFiniteTimestamp(obj._tsDateAdded);
    const dateModified =
      tsModified !== undefined && tsUpdated !== undefined
        ? Math.max(tsModified, tsUpdated)
        : tsModified ?? tsUpdated ?? tsAdded;

    const hasContentRatings =
      obj._bHasContentRatings === true || hasNonEmptyContentRatings(obj._aContentRatings);
    const isObsolete = obj._bIsObsolete === true;

    records.push({
      gbModId: id,
      displayName: name.slice(0, 128),
      hasContentRatings,
      nsfw: isGbRecordNsfw(obj),
      hasFiles: obj._bHasFiles !== false,
      ...(isObsolete ? { isObsolete: true } : {}),
      ...(gameId !== undefined ? { gameId } : {}),
      ...(categoryName ? { categoryName } : {}),
      ...(subCategoryName ? { subCategoryName } : {}),
      ...(dateModified !== undefined ? { dateModified } : {}),
      ...(tsUpdated !== undefined ? { dateUpdated: tsUpdated } : {}),
    });
  }

  return {
    records,
    isComplete,
    rawRecordCount,
    ...(recordCount !== undefined ? { recordCount } : {}),
    ...(perPage !== undefined ? { perPage } : {}),
    hasExplicitCompleteFlag,
    ...(unavailableModIds.length > 0 ? { unavailableModIds, unavailableMods } : {}),
  };
}

export function parseGbProfileFiles(json: unknown): GbProfileParseResult {
  const root = asObject(json);
  if (!root) {
    throw new Error("Invalid GameBanana Mod/ProfilePage payload");
  }

  const errorCode = asNonEmptyString(root._sErrorCode);
  if (errorCode) {
    const errorMessage = asNonEmptyString(root._sErrorMessage);
    throw new Error(
      `GameBanana ProfilePage error (${errorCode})${errorMessage ? `: ${errorMessage}` : ""}`,
    );
  }

  const contentRatings = extractGbContentRatingCodes(root._aContentRatings);
  const hasContentRatings = root._bHasContentRatings === true || contentRatings.length > 0;
  const nsfw = isGbRecordNsfw(root);
  const isObsolete = root._bIsObsolete === true;
  const isWithheld = root._bIsWithheld === true;
  const isTrashed = root._bIsTrashed === true;
  const isPrivate = root._bIsPrivate === true;

  const gameObj = asObject(root._aGame);
  const gameId = asPositiveInt(gameObj?._idRow);

  const rootCategoryObj = asObject(root._aRootCategory);
  const superCategoryObj = asObject(root._aSuperCategory);
  const subCategoryObj = asObject(root._aSubCategory);
  const categoryObj = asObject(root._aCategory);

  const categoryName =
    asNonEmptyString(rootCategoryObj?._sName) ??
    asNonEmptyString(superCategoryObj?._sName) ??
    asNonEmptyString(categoryObj?._sName);
  const subCategoryName =
    asNonEmptyString(subCategoryObj?._sName) ??
    (superCategoryObj ? asNonEmptyString(categoryObj?._sName) : undefined);

  const files: GbIndexedFile[] = [];
  const unsafeSha256s: string[] = [];

  if (!isWithheld && !isTrashed && !isPrivate && Array.isArray(root._aFiles)) {
    const seenFileIds = new Set<number>();

    for (const rawFile of root._aFiles) {
      const fileObj = asObject(rawFile);
      if (!fileObj) {
        continue;
      }

      const gbFileId = asPositiveInt(fileObj._idRow);
      const fileName = asNonEmptyString(fileObj._sFile);
      const downloadUrl = normalizeGameBananaDownloadUrl(fileObj._sDownloadUrl);
      const byteSize = fileObj._nFilesize;
      const sha256 = isValidSha256(fileObj._sSha256Checksum)
        ? fileObj._sSha256Checksum.toLowerCase()
        : undefined;

      if (gbFileId === undefined || seenFileIds.has(gbFileId)) {
        continue;
      }
      if (!fileName) {
        continue;
      }
      if (isUnsafeGbFile(fileObj, fileName)) {
        if (sha256 && !unsafeSha256s.includes(sha256)) {
          unsafeSha256s.push(sha256);
        }
        continue;
      }
      if (!downloadUrl) {
        continue;
      }
      if (typeof byteSize !== "number" || !Number.isFinite(byteSize) || byteSize < 0) {
        continue;
      }

      const md5Checksum = isHexOfLength(fileObj._sMd5Checksum, 32)
        ? fileObj._sMd5Checksum.toLowerCase()
        : undefined;
      const avPending = isGbFileAvPending(fileObj);

      seenFileIds.add(gbFileId);
      files.push({
        gbFileId,
        fileName: fileName.slice(0, 256),
        downloadUrl,
        byteSize: Math.trunc(byteSize),
        ...(md5Checksum ? { md5Checksum } : {}),
        ...(sha256 ? { sha256 } : {}),
        ...(avPending ? { avPending: true } : {}),
      });
    }
  }

  return {
    nsfw,
    hasContentRatings,
    contentRatings,
    files,
    ...(unsafeSha256s.length > 0 ? { unsafeSha256s } : {}),
    hasPendingAvFiles: files.some((f) => f.avPending === true),
    isObsolete,
    isWithheld,
    isTrashed,
    isPrivate,
    ...(gameId !== undefined ? { gameId } : {}),
    ...(categoryName ? { categoryName } : {}),
    ...(subCategoryName ? { subCategoryName } : {}),
  };
}

function isAllowedGbApiUrl(rawUrl: string): boolean {
  try {
    const parsed = new URL(rawUrl);
    if (parsed.protocol !== "https:" || parsed.username || parsed.password) {
      return false;
    }
    if (parsed.port && parsed.port !== "443") {
      return false;
    }
    return ALLOWED_GB_API_HOSTS.has(parsed.hostname.toLowerCase());
  } catch {
    return false;
  }
}

async function readJsonResponseBounded(response: Response, maxBytes: number): Promise<unknown> {
  const contentLengthRaw = response.headers?.get?.("Content-Length");
  if (contentLengthRaw !== null && contentLengthRaw !== undefined && /^\d+$/.test(contentLengthRaw.trim())) {
    if (Number.parseInt(contentLengthRaw.trim(), 10) > maxBytes) {
      throw new Error(`GameBanana response exceeds ${maxBytes} byte limit`);
    }
  }

  if (response.body && typeof response.body.getReader === "function") {
    const reader = response.body.getReader();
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
          throw new Error(`GameBanana response exceeds ${maxBytes} byte limit`);
        }
        chunks.push(value);
      }
    } finally {
      reader.releaseLock();
    }

    const combined =
      chunks.length === 1
        ? chunks[0]!
        : (() => {
            const out = new Uint8Array(total);
            let offset = 0;
            for (const c of chunks) {
              out.set(c, offset);
              offset += c.byteLength;
            }
            return out;
          })();
    return JSON.parse(new TextDecoder().decode(combined));
  }

  const text = await response.text();
  if (new TextEncoder().encode(text).byteLength > maxBytes) {
    throw new Error(`GameBanana response exceeds ${maxBytes} byte limit`);
  }
  return JSON.parse(text);
}

export async function fetchJsonWithTimeout(
  url: string,
  timeoutMs = DEFAULT_TIMEOUT_MS,
  fetchFn: typeof fetch = fetch,
  maxBytes = MAX_GB_JSON_BYTES,
): Promise<unknown> {
  if (!isAllowedGbApiUrl(url)) {
    throw new Error(`Blocked disallowed GameBanana API URL: ${url}`);
  }

  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    let currentUrl = url;
    for (let redirects = 0; redirects <= MAX_GB_REDIRECTS; redirects++) {
      const response = await fetchFn(currentUrl, {
        method: "GET",
        headers: {
          Accept: "application/json",
          "User-Agent": "glamour-server/0.1",
        },
        redirect: "manual",
        signal: controller.signal,
      });

      if (response.status >= 300 && response.status < 400) {
        const location = response.headers?.get?.("Location");
        if (!location) {
          throw new Error(`HTTP ${response.status} redirect without Location from ${currentUrl}`);
        }
        let nextUrl: string;
        try {
          nextUrl = new URL(location, currentUrl).toString();
        } catch {
          throw new Error(`Invalid redirect Location from ${currentUrl}`);
        }
        if (!isAllowedGbApiUrl(nextUrl)) {
          throw new Error(`Blocked off-host redirect to ${nextUrl}`);
        }
        if (redirects === MAX_GB_REDIRECTS) {
          throw new Error(`Too many redirects from ${url}`);
        }
        currentUrl = nextUrl;
        continue;
      }

      if (!response.ok) {
        throw new Error(`HTTP ${response.status} from ${currentUrl}`);
      }

      return await readJsonResponseBounded(response, maxBytes);
    }

    throw new Error(`Too many redirects from ${url}`);
  } finally {
    clearTimeout(timer);
  }
}

export function buildGbIndexUrl(gameId: number, page: number, perPage: number): string {
  const safePerPage = clampPerPage(perPage);
  const safePage = clampPage(page);
  const params = new URLSearchParams({
    _nPerpage: String(safePerPage),
    _nPage: String(safePage),
    "_aFilters[Generic_Game]": String(gameId),
  });
  return `${GB_API_BASE}/Mod/Index?${params.toString()}`;
}

export function buildGbProfileUrl(gbModId: number): string {
  return `${GB_API_BASE}/Mod/${gbModId}/ProfilePage`;
}

function resolveGameId(env: Env, override?: number): number {
  if (override !== undefined && Number.isInteger(override) && override > 0) {
    return override;
  }
  if (env.GAMEBANANA_GAME_ID && /^\d+$/.test(env.GAMEBANANA_GAME_ID.trim())) {
    const parsed = Number.parseInt(env.GAMEBANANA_GAME_ID.trim(), 10);
    if (parsed > 0) {
      return parsed;
    }
  }
  return GAMEBANANA_DEADLOCK_GAME_ID;
}

async function handleUnavailableCachedMod(
  kv: KVNamespace,
  gbModId: number,
  cached: GbModMetaRecord | null,
  knownNsfw: boolean,
  thresholds: FlagThresholds,
  nowIso: string,
  remainingWrites: number,
): Promise<{ writes: number; hitBudget: boolean }> {
  let writes = 0;

  // Revoke any hash-indexed sha256:<hash> records associated with this removed/withheld mod.
  if (cached) {
    for (const file of cached.files) {
      if (!file.sha256) {
        continue;
      }
      const existingHash = await getModIndexRecord(kv, file.sha256);
      if (!existingHash) {
        continue;
      }
      const markNsfw = existingHash.sourceNsfw || knownNsfw || cached.nsfw;
      const revoked = recomputeModSafety(
        {
          ...existingHash,
          sourceNsfw: markNsfw,
          nsfw: existingHash.nsfw || markNsfw,
          verifiedSfw: false,
          blocked: true,
          updatedAt: nowIso,
        },
        thresholds,
      );
      if (!isModIndexRecordSemanticallyEqual(existingHash, revoked)) {
        if (writes >= remainingWrites) {
          return { writes, hitBudget: true };
        }
        await putModIndexRecord(kv, revoked);
        writes++;
      }
    }
  }

  if (cached && (knownNsfw || cached.nsfw)) {
    // Keep NSFW + blocked marker active with no downloadable files for players who still own the file.
    const nextRecord: GbModMetaRecord = {
      ...cached,
      nsfw: true,
      blocked: true,
      hasContentRatings: cached.hasContentRatings || knownNsfw,
      files: [],
      updatedAt: nowIso,
    };
    if (!isGbModRecordSemanticallyEqual(cached, nextRecord)) {
      if (writes >= remainingWrites) {
        return { writes, hitBudget: true };
      }
      await putGbModRecord(kv, nextRecord);
      writes++;
    }
  } else if (cached) {
    // Revoke stale SFW verification if the mod was withheld/trashed/made private.
    if (writes >= remainingWrites) {
      return { writes, hitBudget: true };
    }
    await kv.delete(gbModKey(gbModId));
    writes++;
  }

  return { writes, hitBudget: false };
}

async function readPrevNextStartPage(kv: KVNamespace): Promise<number> {
  try {
    const raw = await kv.get(GB_SYNC_STATE_KEY, "json");
    if (raw && typeof raw === "object" && !Array.isArray(raw)) {
      const candidate = (raw as Record<string, unknown>).nextStartPage;
      if (typeof candidate === "number" && Number.isInteger(candidate) && candidate >= 1) {
        return candidate;
      }
    }
  } catch {
    // Ignore malformed prior sync state.
  }
  return 1;
}

export async function syncGameBananaDeadlockMods(
  env: Env,
  options: GbSyncOptions = {},
): Promise<GbSyncResult> {
  const gameId = resolveGameId(env, options.gameId);
  const maxPages = Math.max(0, Math.trunc(options.maxPages ?? DEFAULT_MAX_PAGES));
  const perPage = clampPerPage(options.perPage ?? DEFAULT_PER_PAGE);
  const fetchProfiles = options.fetchProfiles ?? true;
  const maxProfileFetches = Math.max(
    0,
    Math.trunc(options.maxProfileFetches ?? DEFAULT_MAX_PROFILE_FETCHES),
  );
  const envWriteCap = env.GB_SYNC_MAX_KV_WRITES ? Number.parseInt(env.GB_SYNC_MAX_KV_WRITES, 10) : NaN;
  const maxKvWrites = Math.max(
    0,
    Math.trunc(
      options.maxKvWrites ??
        (Number.isFinite(envWriteCap) && envWriteCap >= 0 ? envWriteCap : DEFAULT_MAX_KV_WRITES),
    ),
  );
  const forceRefresh = options.forceRefresh ?? false;
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  const fetchFn = options.fetchFn ?? fetch;
  const nowIso = options.nowIso ?? new Date().toISOString();
  const thresholds = resolveFlagThresholds(env);

  const prevNextStartPage =
    options.startPage !== undefined
      ? clampPage(options.startPage)
      : await readPrevNextStartPage(env.MOD_INDEX);

  // Always check page 1 for fresh updates, then advance the rolling catalog cursor across
  // subsequent pages so scheduled runs traverse the entire Deadlock catalog over time.
  const pagePlan: number[] = [];
  if (maxPages >= 1) {
    pagePlan.push(1);
    const cursorStart = prevNextStartPage > 1 ? prevNextStartPage : 2;
    for (let offset = 0; offset < maxPages - 1; offset++) {
      pagePlan.push(cursorStart + offset);
    }
  }

  let pagesFetched = 0;
  let modsIndexed = 0;
  let kvWrites = 0;
  let profilesFetched = 0;
  let nsfwCount = 0;
  let skippedCount = 0;
  let nextStartPage = prevNextStartPage;
  const errors: string[] = [];
  let reachedCatalogEnd = false;
  let hitError = false;
  let hitWriteBudget = false;
  let lastDeepPageVisited: number | null = null;
  let firstDeferredDeepPage: number | null = null;

  for (const page of pagePlan) {
    let parsedPage: GbIndexPage;
    try {
      const json = await fetchJsonWithTimeout(
        buildGbIndexUrl(gameId, page, perPage),
        timeoutMs,
        fetchFn,
      );
      parsedPage = parseGbIndexResponse(json);
      pagesFetched++;
      if (page > 1) {
        lastDeepPageVisited = page;
      }
    } catch (error) {
      errors.push(
        `page ${page}: ${error instanceof Error ? error.message : String(error)}`,
      );
      hitError = true;
      nextStartPage = page > 1 ? page : prevNextStartPage;
      break;
    }

    const unavailableEntries =
      parsedPage.unavailableMods ??
      parsedPage.unavailableModIds?.map((gbModId) => ({ gbModId, nsfw: false }));
    if (unavailableEntries) {
      for (const unavail of unavailableEntries) {
        skippedCount++;
        const cachedUnavailable = await getGbModRecord(env.MOD_INDEX, unavail.gbModId);
        const unavailRes = await handleUnavailableCachedMod(
          env.MOD_INDEX,
          unavail.gbModId,
          cachedUnavailable,
          unavail.nsfw,
          thresholds,
          nowIso,
          Math.max(0, maxKvWrites - kvWrites),
        );
        kvWrites += unavailRes.writes;
        if (unavailRes.hitBudget) {
          hitWriteBudget = true;
          break;
        }
      }
    }
    if (hitWriteBudget) {
      break;
    }

    if (parsedPage.rawRecordCount === 0) {
      reachedCatalogEnd = true;
      break;
    }

    for (const summary of parsedPage.records) {
      if (summary.gameId !== undefined && summary.gameId !== gameId) {
        skippedCount++;
        continue;
      }

      const cached = await getGbModRecord(env.MOD_INDEX, summary.gbModId);
      const cachedHasPendingAv = Boolean(cached?.files.some((f) => f.avPending === true));
      let nsfw = summary.nsfw;
      let hasContentRatings = summary.hasContentRatings;
      let files: GbIndexedFile[] = cached?.files ?? [];
      let categoryName = summary.categoryName;
      let subCategoryName = summary.subCategoryName;
      let profileFetchedThisRun = false;
      let profileUnsafeSha256s: string[] = [];
      let skipRecord = false;

      const wantsProfile =
        fetchProfiles &&
        summary.hasFiles &&
        !summary.isObsolete &&
        (forceRefresh ||
          !cached ||
          cachedHasPendingAv ||
          (summary.dateModified !== undefined && cached.dateModified !== summary.dateModified));
      const needsProfile = wantsProfile && profilesFetched < maxProfileFetches;
      if (wantsProfile && !needsProfile && page > 1 && firstDeferredDeepPage === null) {
        firstDeferredDeepPage = page;
      }

      if (needsProfile) {
        try {
          const profileJson = await fetchJsonWithTimeout(
            buildGbProfileUrl(summary.gbModId),
            timeoutMs,
            fetchFn,
          );
          const profile = parseGbProfileFiles(profileJson);
          profilesFetched++;
          profileFetchedThisRun = true;

          if (profile.gameId !== undefined && profile.gameId !== gameId) {
            skippedCount++;
            skipRecord = true;
          } else if (profile.isWithheld || profile.isTrashed || profile.isPrivate) {
            skippedCount++;
            skipRecord = true;
            const unavailRes = await handleUnavailableCachedMod(
              env.MOD_INDEX,
              summary.gbModId,
              cached,
              nsfw || profile.nsfw,
              thresholds,
              nowIso,
              Math.max(0, maxKvWrites - kvWrites),
            );
            kvWrites += unavailRes.writes;
            if (unavailRes.hitBudget) {
              hitWriteBudget = true;
              break;
            }
          } else {
            nsfw = nsfw || profile.nsfw;
            hasContentRatings = hasContentRatings || profile.hasContentRatings;
            files = profile.files;
            profileUnsafeSha256s = profile.unsafeSha256s ?? [];
            categoryName = categoryName ?? profile.categoryName;
            subCategoryName = subCategoryName ?? profile.subCategoryName;
          }
        } catch (error) {
          errors.push(
            `mod ${summary.gbModId}: ${error instanceof Error ? error.message : String(error)}`,
          );
          if (page > 1 && firstDeferredDeepPage === null) {
            firstDeferredDeepPage = page;
          }
        }
      }

      if (skipRecord) {
        continue;
      }

      // Preserve prior NSFW/content-rating knowledge on cache hits or transient profile fetch errors.
      if (!profileFetchedThisRun && cached) {
        nsfw = nsfw || cached.nsfw;
        hasContentRatings = hasContentRatings || cached.hasContentRatings;
      }

      // Only advance stored dateModified once a needed profile fetch succeeds AND all files have
      // completed AV/analysis scanning so quota-deferred, transiently failing, or pending-AV mods
      // are automatically retried on the next sync run.
      const hasPendingAvFiles = files.some((f) => f.avPending === true);
      const profileStillPending =
        (fetchProfiles && summary.hasFiles && !summary.isObsolete && !profileFetchedThisRun) ||
        hasPendingAvFiles;
      const storedDateModified = profileStillPending
        ? cached?.dateModified
        : summary.dateModified ?? cached?.dateModified;

      const formattedCategory =
        formatCategoryLabel(categoryName, subCategoryName) ?? cached?.categoryName;
      const metaRecord: GbModMetaRecord = {
        gbModId: summary.gbModId,
        displayName: summary.displayName,
        nsfw,
        hasContentRatings,
        ...(formattedCategory ? { categoryName: formattedCategory } : {}),
        ...(storedDateModified !== undefined ? { dateModified: storedDateModified } : {}),
        files,
        updatedAt: nowIso,
      };

      // Revoke/block any sha256 records for files newly flagged unsafe (AV infected / contains_exe)
      // or removed from this mod's profile BEFORE overwriting gb:mod:<id>, so hitting maxKvWrites
      // leaves cached.files intact for retry on the next sync run.
      if (profileFetchedThisRun) {
        const activeCleanShas = new Set<string>();
        for (const f of files) {
          if (f.sha256) {
            activeCleanShas.add(f.sha256);
          }
        }
        const unsafeShas = new Set<string>(profileUnsafeSha256s);
        for (const unsafeSha of unsafeShas) {
          const existingHash = await getModIndexRecord(env.MOD_INDEX, unsafeSha);
          if (!existingHash) {
            continue;
          }
          const revoked = recomputeModSafety(
            {
              ...existingHash,
              downloadUrl: undefined,
              avPending: undefined,
              verifiedSfw: false,
              blocked: true,
              updatedAt: nowIso,
            },
            thresholds,
          );
          if (!isModIndexRecordSemanticallyEqual(existingHash, revoked)) {
            if (kvWrites >= maxKvWrites) {
              hitWriteBudget = true;
              break;
            }
            await putModIndexRecord(env.MOD_INDEX, revoked);
            kvWrites++;
          }
        }
        if (hitWriteBudget) {
          break;
        }
        if (cached) {
          for (const prevFile of cached.files) {
            if (!prevFile.sha256 || activeCleanShas.has(prevFile.sha256) || unsafeShas.has(prevFile.sha256)) {
              continue;
            }
            const existingHash = await getModIndexRecord(env.MOD_INDEX, prevFile.sha256);
            if (!existingHash || existingHash.gbModId !== summary.gbModId) {
              continue;
            }
            const nextSource = existingHash.r2Stored ? "r2" : existingHash.source;
            const revoked = recomputeModSafety(
              {
                ...existingHash,
                source: nextSource,
                downloadUrl: existingHash.r2Stored
                  ? sliceDownloadRoute(prevFile.sha256)
                  : undefined,
                avPending: undefined,
                verifiedSfw: false,
                updatedAt: nowIso,
              },
              thresholds,
            );
            if (!isModIndexRecordSemanticallyEqual(existingHash, revoked)) {
              if (kvWrites >= maxKvWrites) {
                hitWriteBudget = true;
                break;
              }
              await putModIndexRecord(env.MOD_INDEX, revoked);
              kvWrites++;
            }
          }
          if (hitWriteBudget) {
            break;
          }
        }
      }

      // Skip redundant KV writes when the stored record is semantically unchanged.
      if (!cached || !isGbModRecordSemanticallyEqual(cached, metaRecord)) {
        if (kvWrites >= maxKvWrites) {
          hitWriteBudget = true;
          break;
        }
        await putGbModRecord(env.MOD_INDEX, metaRecord);
        kvWrites++;
      }

      // Propagate GameBanana metadata + NSFW flags to any hash-indexed files.
      for (const file of files) {
        if (!file.sha256) {
          continue;
        }
        const existingHash = await getModIndexRecord(env.MOD_INDEX, file.sha256);
        const updatedHash = recomputeModSafety(
          existingHash
            ? {
                ...existingHash,
                source: "gamebanana",
                gbModId: summary.gbModId,
                gbFileId: file.gbFileId,
                downloadUrl: file.downloadUrl,
                displayName: existingHash.displayName ?? summary.displayName,
                byteSize: file.byteSize,
                sourceNsfw: existingHash.sourceNsfw || nsfw,
                ...(file.avPending ? { avPending: true } : { avPending: undefined }),
                updatedAt: nowIso,
              }
            : {
                sha256: file.sha256,
                source: "gamebanana",
                gbModId: summary.gbModId,
                gbFileId: file.gbFileId,
                downloadUrl: file.downloadUrl,
                displayName: summary.displayName,
                byteSize: file.byteSize,
                sourceNsfw: nsfw,
                ...(file.avPending ? { avPending: true } : {}),
                nsfw,
                verifiedSfw: !nsfw && !file.avPending,
                blocked: false,
                flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
                flagReporters: emptyFlagReporters(),
                flagReporterIps: emptyFlagReporters(),
                updatedAt: nowIso,
              },
          thresholds,
        );
        if (!existingHash || !isModIndexRecordSemanticallyEqual(existingHash, updatedHash)) {
          if (kvWrites >= maxKvWrites) {
            hitWriteBudget = true;
            break;
          }
          await putModIndexRecord(env.MOD_INDEX, updatedHash);
          kvWrites++;
        }
      }

      if (hitWriteBudget) {
        break;
      }

      modsIndexed++;
      if (nsfw) {
        nsfwCount++;
      }
    }

    if (hitWriteBudget) {
      break;
    }

    const effectivePerPage = parsedPage.perPage ?? perPage;
    const reachedRecordTotal =
      parsedPage.recordCount !== undefined && page * effectivePerPage >= parsedPage.recordCount;
    const shortImplicitPage =
      !parsedPage.hasExplicitCompleteFlag && parsedPage.rawRecordCount < effectivePerPage;

    if (parsedPage.isComplete || reachedRecordTotal || shortImplicitPage) {
      reachedCatalogEnd = true;
      break;
    }
  }

  if (!hitError && !hitWriteBudget) {
    if (firstDeferredDeepPage !== null) {
      // Do not advance the rolling cursor past a deep page whose profile fetches were deferred.
      nextStartPage = firstDeferredDeepPage;
    } else if (reachedCatalogEnd) {
      nextStartPage = 1;
    } else if (lastDeepPageVisited !== null) {
      nextStartPage = lastDeepPageVisited + 1;
    } else if (pagesFetched >= 1) {
      nextStartPage = prevNextStartPage > 1 ? prevNextStartPage : 2;
    }
  }

  const result: GbSyncResult = {
    gameId,
    pagesFetched,
    nextStartPage,
    modsIndexed,
    kvWrites,
    profilesFetched,
    nsfwCount,
    skippedCount,
    errors,
    completedAt: nowIso,
  };

  await env.MOD_INDEX.put(GB_SYNC_STATE_KEY, JSON.stringify(result));
  return result;
}
