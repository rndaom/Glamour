import {
  GB_SYNC_STATE_KEY,
  type GbIndexedFile,
  type GbModMetaRecord,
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
} from "./protocol";
import type { Env } from "./index";

const GB_API_BASE = "https://gamebanana.com/apiv11";
const DEFAULT_TIMEOUT_MS = 10_000;
const DEFAULT_MAX_PAGES = 5;
const DEFAULT_PER_PAGE = 50;
const DEFAULT_MAX_PROFILE_FETCHES = 25;

/** GameBanana API v11 Mod/Index rejects `_nPerpage > 50` with HTTP 400 INVALID_PERPAGE. */
export const GB_MAX_PER_PAGE = 50;

const UNSAFE_FILE_EXT_RE =
  /\.(exe|msi|msp|bat|cmd|com|scr|pif|vbs|vbe|ps1|dll|sys|cpl|hta|appimage)$/i;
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

export interface GbIndexPage {
  records: GbIndexModSummary[];
  isComplete: boolean;
  rawRecordCount: number;
  recordCount?: number;
  perPage?: number;
  hasExplicitCompleteFlag?: boolean;
  unavailableModIds?: number[];
}

export interface GbProfileParseResult {
  nsfw: boolean;
  hasContentRatings: boolean;
  contentRatings: string[];
  files: GbIndexedFile[];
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
  fetchProfiles?: boolean;
  maxProfileFetches?: number;
  forceRefresh?: boolean;
  timeoutMs?: number;
  fetchFn?: typeof fetch;
  nowIso?: string;
}

export interface GbSyncResult {
  gameId: number;
  pagesFetched: number;
  modsIndexed: number;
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

export function isUnsafeGbFile(fileObj: Record<string, unknown>, fileName: string): boolean {
  if (fileObj._bContainsExe === true) {
    return true;
  }

  if (UNSAFE_FILE_EXT_RE.test(fileName.trim())) {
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

export function parseGbIndexResponse(json: unknown): GbIndexPage {
  const root = asObject(json);
  if (!root || !Array.isArray(root._aRecords)) {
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
    ...(unavailableModIds.length > 0 ? { unavailableModIds } : {}),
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

      if (gbFileId === undefined || seenFileIds.has(gbFileId)) {
        continue;
      }
      if (!fileName) {
        continue;
      }
      if (isUnsafeGbFile(fileObj, fileName)) {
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
      const sha256 = isValidSha256(fileObj._sSha256Checksum)
        ? fileObj._sSha256Checksum.toLowerCase()
        : undefined;

      seenFileIds.add(gbFileId);
      files.push({
        gbFileId,
        fileName: fileName.slice(0, 256),
        downloadUrl,
        byteSize: Math.trunc(byteSize),
        ...(md5Checksum ? { md5Checksum } : {}),
        ...(sha256 ? { sha256 } : {}),
      });
    }
  }

  return {
    nsfw,
    hasContentRatings,
    contentRatings,
    files,
    isObsolete,
    isWithheld,
    isTrashed,
    isPrivate,
    ...(gameId !== undefined ? { gameId } : {}),
    ...(categoryName ? { categoryName } : {}),
    ...(subCategoryName ? { subCategoryName } : {}),
  };
}

export async function fetchJsonWithTimeout(
  url: string,
  timeoutMs = DEFAULT_TIMEOUT_MS,
  fetchFn: typeof fetch = fetch,
): Promise<unknown> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const response = await fetchFn(url, {
      method: "GET",
      headers: {
        Accept: "application/json",
        "User-Agent": "synclock-server/0.1",
      },
      signal: controller.signal,
    });
    if (!response.ok) {
      throw new Error(`HTTP ${response.status} from ${url}`);
    }
    return await response.json();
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
  nowIso: string,
): Promise<void> {
  if (cached && (knownNsfw || cached.nsfw)) {
    // Keep NSFW block marker active with no downloadable files for players who still own the file.
    await putGbModRecord(kv, {
      ...cached,
      nsfw: true,
      hasContentRatings: cached.hasContentRatings || knownNsfw,
      files: [],
      updatedAt: nowIso,
    });
  } else if (cached) {
    // Revoke stale SFW verification if the mod was withheld/trashed/made private.
    await kv.delete(gbModKey(gbModId));
  }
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
  const forceRefresh = options.forceRefresh ?? false;
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  const fetchFn = options.fetchFn ?? fetch;
  const nowIso = options.nowIso ?? new Date().toISOString();
  const thresholds = resolveFlagThresholds(env);

  let pagesFetched = 0;
  let modsIndexed = 0;
  let profilesFetched = 0;
  let nsfwCount = 0;
  let skippedCount = 0;
  const errors: string[] = [];

  for (let page = 1; page <= maxPages; page++) {
    let parsedPage: GbIndexPage;
    try {
      const json = await fetchJsonWithTimeout(
        buildGbIndexUrl(gameId, page, perPage),
        timeoutMs,
        fetchFn,
      );
      parsedPage = parseGbIndexResponse(json);
      pagesFetched++;
    } catch (error) {
      errors.push(
        `page ${page}: ${error instanceof Error ? error.message : String(error)}`,
      );
      break;
    }

    if (parsedPage.unavailableModIds) {
      for (const unavailableId of parsedPage.unavailableModIds) {
        skippedCount++;
        const cachedUnavailable = await getGbModRecord(env.MOD_INDEX, unavailableId);
        await handleUnavailableCachedMod(
          env.MOD_INDEX,
          unavailableId,
          cachedUnavailable,
          false,
          nowIso,
        );
      }
    }

    if (parsedPage.rawRecordCount === 0) {
      break;
    }

    for (const summary of parsedPage.records) {
      if (summary.gameId !== undefined && summary.gameId !== gameId) {
        skippedCount++;
        continue;
      }

      const cached = await getGbModRecord(env.MOD_INDEX, summary.gbModId);
      let nsfw = summary.nsfw;
      let hasContentRatings = summary.hasContentRatings;
      let files: GbIndexedFile[] = cached?.files ?? [];
      let categoryName = summary.categoryName;
      let subCategoryName = summary.subCategoryName;
      let profileFetchedThisRun = false;
      let skipRecord = false;

      const needsProfile =
        fetchProfiles &&
        summary.hasFiles &&
        !summary.isObsolete &&
        profilesFetched < maxProfileFetches &&
        (forceRefresh ||
          !cached ||
          (summary.dateModified !== undefined && cached.dateModified !== summary.dateModified));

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
            await handleUnavailableCachedMod(
              env.MOD_INDEX,
              summary.gbModId,
              cached,
              nsfw || profile.nsfw,
              nowIso,
            );
          } else {
            nsfw = nsfw || profile.nsfw;
            hasContentRatings = hasContentRatings || profile.hasContentRatings;
            files = profile.files;
            categoryName = categoryName ?? profile.categoryName;
            subCategoryName = subCategoryName ?? profile.subCategoryName;
          }
        } catch (error) {
          errors.push(
            `mod ${summary.gbModId}: ${error instanceof Error ? error.message : String(error)}`,
          );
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

      // Only advance stored dateModified once a needed profile fetch succeeds so quota-deferred
      // or transiently failing mods are automatically retried on the next sync run.
      const profileStillPending =
        fetchProfiles && summary.hasFiles && !summary.isObsolete && !profileFetchedThisRun;
      const storedDateModified = profileStillPending
        ? cached?.dateModified
        : summary.dateModified ?? cached?.dateModified;

      const formattedCategory = formatCategoryLabel(categoryName, subCategoryName);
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
      await putGbModRecord(env.MOD_INDEX, metaRecord);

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
                nsfw,
                verifiedSfw: !nsfw,
                blocked: false,
                flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
                flagReporters: emptyFlagReporters(),
                updatedAt: nowIso,
              },
          thresholds,
        );
        await putModIndexRecord(env.MOD_INDEX, updatedHash);
      }

      modsIndexed++;
      if (nsfw) {
        nsfwCount++;
      }
    }

    const effectivePerPage = parsedPage.perPage ?? perPage;
    const reachedRecordTotal =
      parsedPage.recordCount !== undefined && page * effectivePerPage >= parsedPage.recordCount;
    const shortImplicitPage =
      !parsedPage.hasExplicitCompleteFlag && parsedPage.rawRecordCount < effectivePerPage;

    if (parsedPage.isComplete || reachedRecordTotal || shortImplicitPage) {
      break;
    }
  }

  const result: GbSyncResult = {
    gameId,
    pagesFetched,
    modsIndexed,
    profilesFetched,
    nsfwCount,
    skippedCount,
    errors,
    completedAt: nowIso,
  };

  await env.MOD_INDEX.put(GB_SYNC_STATE_KEY, JSON.stringify(result));
  return result;
}
