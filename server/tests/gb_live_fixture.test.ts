import { describe, expect, it } from "vitest";
import {
  GB_MAX_PER_PAGE,
  buildGbIndexUrl,
  buildGbProfileUrl,
  extractGbContentRatingCodes,
  fetchJsonWithTimeout,
  isGbFileAvPending,
  isGbRecordNsfw,
  isGbRecordUnavailable,
  isUnsafeGbFile,
  parseGbIndexResponse,
  parseGbProfileFiles,
  syncGameBananaDeadlockMods,
} from "../src/gb_sync";
import type { Env } from "../src/index";
import {
  GB_SYNC_STATE_KEY,
  enrichHeroModDescriptor,
  getGbModRecord,
  getModIndexRecord,
  putGbModRecord,
  putModIndexRecord,
  emptyFlagReporters,
} from "../src/index_store";
import { sha256Hex } from "../src/auth";

class MemoryKVNamespace {
  readonly store = new Map<string, string>();
  putCount = 0;

  async get(key: string, type?: "text" | "json" | "arrayBuffer" | "stream"): Promise<unknown> {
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

function createFixtureEnv(): { env: Env; kv: MemoryKVNamespace } {
  const kv = new MemoryKVNamespace();
  const env: Env = {
    MATCH_ROOMS: {} as DurableObjectNamespace,
    MOD_SLICES: {} as R2Bucket,
    MOD_INDEX: kv as unknown as KVNamespace,
    NSFW_FLAG_THRESHOLD: "3",
    CHEAT_FLAG_THRESHOLD: "5",
    GAMEBANANA_GAME_ID: "20948",
  };
  return { env, kv };
}

// ---------------------------------------------------------------------------
// Sanitized real-shape GameBanana API v11 Deadlock (game_id = 20948) fixtures
// ---------------------------------------------------------------------------

const DEADLOCK_GAME_STUB = {
  _idRow: 20948,
  _sName: "Deadlock",
  _sAbbreviation: "DL",
  _sProfileUrl: "https://gamebanana.com/games/20948",
};

const FIXTURE_INDEX_PAGE_1 = {
  _aMetadata: {
    _nRecordCount: 7,
    _bIsComplete: false,
    _nPerpage: 5,
  },
  _aRecords: [
    {
      _idRow: 562166,
      _sModelName: "Mod",
      _sSingularTitle: "Mod",
      _sName: "Echo [Paradox Skin] | Reactive Textures",
      _sProfileUrl: "https://gamebanana.com/mods/562166",
      _tsDateAdded: 1734194572,
      _tsDateModified: 1796730792,
      _tsDateUpdated: 1796730857,
      _bHasFiles: true,
      _aTags: ["Software Used: Blender"],
      _aGame: DEADLOCK_GAME_STUB,
      _aRootCategory: { _sName: "Skins", _sProfileUrl: "https://gamebanana.com/mods/cats/33295" },
      _aSubCategory: { _sName: "Paradox", _sProfileUrl: "https://gamebanana.com/mods/cats/33320" },
      _sVersion: "1.1.5",
      _bIsObsolete: false,
      _sInitialVisibility: "show",
      _bHasContentRatings: false,
      _bWasFeatured: false,
      _bIsOwnedByAccessor: false,
    },
    {
      _idRow: 753221,
      _sModelName: "Mod",
      _sSingularTitle: "Mod",
      _sName: "Stylized Suit Celeste",
      _sProfileUrl: "https://gamebanana.com/mods/753221",
      _tsDateAdded: 1796764572,
      _tsDateModified: 1796764572,
      _bHasFiles: true,
      _aTags: [],
      _aGame: DEADLOCK_GAME_STUB,
      _aRootCategory: { _sName: "Skins", _sProfileUrl: "https://gamebanana.com/mods/cats/33295" },
      _aSubCategory: { _sName: "Celeste", _sProfileUrl: "https://gamebanana.com/mods/cats/42672" },
      _sVersion: "1.0",
      _bIsObsolete: false,
      _sInitialVisibility: "warn",
      _bHasContentRatings: true,
      _bWasFeatured: false,
      _bIsOwnedByAccessor: false,
    },
    {
      _idRow: 752659,
      _sModelName: "Mod",
      _sSingularTitle: "Mod",
      _sName: "Haze Multi-Variant Pack",
      _sProfileUrl: "https://gamebanana.com/mods/752659",
      _tsDateAdded: 1796674668,
      _tsDateModified: 1796757957,
      _tsDateUpdated: 1796757702,
      _bHasFiles: true,
      _aTags: [],
      _aGame: DEADLOCK_GAME_STUB,
      _aRootCategory: { _sName: "Skins", _sProfileUrl: "https://gamebanana.com/mods/cats/33295" },
      _aSubCategory: { _sName: "Haze", _sProfileUrl: "https://gamebanana.com/mods/cats/33311" },
      _bIsObsolete: false,
      _sInitialVisibility: "hide",
      _bHasContentRatings: true,
    },
    {
      _idRow: 759001,
      _sModelName: "Mod",
      _sSingularTitle: "Mod",
      _sName: "Withheld Violation Mod",
      _tsDateAdded: 1796700000,
      _tsDateModified: 1796700000,
      _bHasFiles: true,
      _aGame: DEADLOCK_GAME_STUB,
      _aRootCategory: { _sName: "Skins" },
      _bIsObsolete: false,
      _bIsWithheld: true,
      _sInitialVisibility: "show",
      _bHasContentRatings: false,
    },
    {
      _idRow: 701832,
      _sModelName: "Mod",
      _sSingularTitle: "Mod",
      _sName: "(BROKEN) Legacy Krill Skin",
      _tsDateAdded: 1740000000,
      _tsDateModified: 1740000100,
      _bHasFiles: true,
      _aGame: DEADLOCK_GAME_STUB,
      _aRootCategory: { _sName: "Skins" },
      _aSubCategory: { _sName: "Mo & Krill" },
      _bIsObsolete: true,
      _sInitialVisibility: "show",
      _bHasContentRatings: false,
    },
  ],
};

const FIXTURE_INDEX_PAGE_2 = {
  _aMetadata: {
    _nRecordCount: 7,
    _bIsComplete: true,
    _nPerpage: 5,
  },
  _aRecords: [
    {
      _idRow: 754100,
      _sModelName: "Mod",
      _sSingularTitle: "Mod",
      _sName: "Abrams Mixed Archive Pack",
      _tsDateAdded: 1796760000,
      _tsDateModified: 1796760000,
      _bHasFiles: true,
      _aGame: DEADLOCK_GAME_STUB,
      _aRootCategory: { _sName: "Skins" },
      _aSubCategory: { _sName: "Abrams" },
      _bIsObsolete: false,
      _sInitialVisibility: "show",
      _bHasContentRatings: false,
    },
    {
      _idRow: 540000,
      _sModelName: "Mod",
      _sSingularTitle: "Mod",
      _sName: "Recently Trashed Mod",
      _tsDateAdded: 1759400000,
      _tsDateModified: 1759419699,
      _bHasFiles: true,
      _aGame: DEADLOCK_GAME_STUB,
      _aRootCategory: { _sName: "Skins" },
      _bIsObsolete: false,
      _sInitialVisibility: "show",
      _bHasContentRatings: false,
    },
  ],
};

// Live ProfilePage shape: note `_bHasContentRatings` is omitted on live ProfilePage;
// categories arrive under `_aSuperCategory` + `_aCategory`.
const FIXTURE_PROFILE_SFW_PARADOX = {
  _idRow: 562166,
  _nStatus: "0",
  _bIsPrivate: false,
  _bIsTrashed: false,
  _bIsWithheld: false,
  _bIsObsolete: false,
  _sName: "Echo [Paradox Skin] | Reactive Textures",
  _sInitialVisibility: "show",
  _tsDateAdded: 1734194572,
  _tsDateModified: 1796730792,
  _tsDateUpdated: 1796730857,
  _aGame: DEADLOCK_GAME_STUB,
  _aSuperCategory: { _idRow: 33295, _sName: "Skins", _sModelName: "ModCategory" },
  _aCategory: { _idRow: 33320, _sName: "Paradox", _sModelName: "ModCategory", _bIsObsolete: false },
  _aArchivedFiles: [
    {
      _idRow: 1800001,
      _sFile: "echo_old.zip",
      _nFilesize: 39000000,
      _sDownloadUrl: "https://gamebanana.com/dl/1800001",
      _sMd5Checksum: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      _bIsArchived: true,
    },
  ],
  _aFiles: [
    {
      _idRow: 1924969,
      _sFile: "echo_dec_2026.zip",
      _nFilesize: 44712021,
      _tsDateAdded: 1796730692,
      _sDownloadUrl: "https://gamebanana.com/dl/1924969",
      _sMd5Checksum: "1ce15b7312cedaaf79f9d84c0b8da44f",
      _sAnalysisState: "done",
      _sAnalysisResult: "ok",
      _sAvState: "done",
      _sAvResult: "clean",
      _bIsArchived: false,
      _bHasContents: true,
      _aModManagerIntegrations: [
        {
          _sModManagerAlias: "DeadlockModManager",
          _sDownloadUrl: "deadlock-mod-manager:https://gamebanana.com/mmdl/1924969,Mod,562166",
        },
      ],
    },
  ],
};

// Live "warn" content-rated ProfilePage with pending analysis (empty _sMd5Checksum, unknown AV).
const FIXTURE_PROFILE_WARN_PENDING = {
  _idRow: 753221,
  _nStatus: "0",
  _bIsPrivate: false,
  _bIsTrashed: false,
  _bIsWithheld: false,
  _bIsObsolete: false,
  _sName: "Stylized Suit Celeste",
  _aContentRatings: {
    st: "Sexual Themes",
    tu: "Tobacco Use",
    sa: "Skimpy Attire",
    lp: "Lewd Angles & Poses",
  },
  _sInitialVisibility: "warn",
  _tsDateAdded: 1796764572,
  _tsDateModified: 1796764572,
  _aGame: DEADLOCK_GAME_STUB,
  _aSuperCategory: { _idRow: 33295, _sName: "Skins", _sModelName: "ModCategory" },
  _aCategory: { _idRow: 42672, _sName: "Celeste", _sModelName: "ModCategory", _bIsObsolete: false },
  _aFiles: [
    {
      _idRow: 1925572,
      _sFile: "suit_celeste_v10.zip",
      _nFilesize: 82659378,
      _sDownloadUrl: "https://gamebanana.com/dl/1925572",
      _sMd5Checksum: "",
      _sAnalysisState: "pending",
      _sAnalysisResult: "unknown",
      _sAvState: "pending",
      _sAvResult: "unknown",
      _bIsArchived: false,
      _bHasContents: false,
    },
  ],
};

// Live "hide" multi-file ProfilePage (3 files + 2 archived files).
const FIXTURE_PROFILE_HIDE_MULTIFILE = {
  _idRow: 752659,
  _nStatus: "0",
  _bIsPrivate: false,
  _bIsTrashed: false,
  _bIsWithheld: false,
  _bIsObsolete: false,
  _sName: "Haze Multi-Variant Pack",
  _aContentRatings: {
    sa: "Skimpy Attire",
    nu: "Full Nudity",
  },
  _sInitialVisibility: "hide",
  _tsDateAdded: 1796674668,
  _tsDateModified: 1796757957,
  _tsDateUpdated: 1796757702,
  _aGame: DEADLOCK_GAME_STUB,
  _aSuperCategory: { _idRow: 33295, _sName: "Skins", _sModelName: "ModCategory" },
  _aCategory: { _idRow: 33311, _sName: "Haze", _sModelName: "ModCategory", _bIsObsolete: false },
  _aFiles: [
    {
      _idRow: 1924436,
      _sFile: "pak81_dir.rar",
      _nFilesize: 21858277,
      _sDownloadUrl: "https://gamebanana.com/dl/1924436",
      _sMd5Checksum: "d19df82a3e8abe9dd633cf00328418fd",
      _sAnalysisState: "done",
      _sAnalysisResult: "ok",
      _sAvState: "done",
      _sAvResult: "clean",
      _bIsArchived: false,
    },
    {
      _idRow: 1924437,
      _sFile: "pak82_dir.rar",
      _nFilesize: 21917879,
      _sDownloadUrl: "https://files.gamebanana.com/mods/pak82_dir.rar",
      _sMd5Checksum: "3927c2bb777c2f0a84411b6a8b27344c",
      _sAnalysisState: "done",
      _sAnalysisResult: "ok",
      _sAvState: "done",
      _sAvResult: "clean",
      _bIsArchived: false,
    },
    {
      _idRow: 1925461,
      _sFile: "pak49_dir.rar",
      _nFilesize: 26211659,
      _sDownloadUrl: "https://gamebanana.com/dl/1925461",
      _sMd5Checksum: "c1e2196c2c9b220a6225d5343dcb4e9d",
      _sAnalysisState: "done",
      _sAnalysisResult: "ok",
      _sAvState: "done",
      _sAvResult: "clean",
      _bIsArchived: false,
    },
  ],
};

// Mixed multi-file ProfilePage with valid files + executable/AV/URL threats that must be rejected.
const FIXTURE_PROFILE_MIXED_FILES_WITH_EXE = {
  _idRow: 754100,
  _nStatus: "0",
  _bIsPrivate: false,
  _bIsTrashed: false,
  _bIsWithheld: false,
  _bIsObsolete: false,
  _sName: "Abrams Mixed Archive Pack",
  _sInitialVisibility: "show",
  _aGame: DEADLOCK_GAME_STUB,
  _aSuperCategory: { _idRow: 33295, _sName: "Skins" },
  _aCategory: { _idRow: 33300, _sName: "Abrams" },
  _aFiles: [
    {
      _idRow: 1930001,
      _sFile: "abrams_clean_vpk.zip",
      _nFilesize: 8388608,
      _sDownloadUrl: "https://gamebanana.com/dl/1930001",
      _sMd5Checksum: "0123456789abcdef0123456789abcdef",
      _sAnalysisState: "done",
      _sAnalysisResult: "ok",
      _sAvState: "done",
      _sAvResult: "clean",
      _bContainsExe: false,
    },
    {
      _idRow: 1930002,
      _sFile: "abrams_alt_mirror.7z",
      _nFilesize: 4194304,
      _sDownloadUrl: "https://files.gamebanana.com/mods/abrams_alt_mirror.7z",
      _sMd5Checksum: "FEDCBA9876543210FEDCBA9876543210",
      _sAnalysisState: "done",
      _sAnalysisResult: "ok",
      _sAvState: "done",
      _sAvResult: "clean",
    },
    {
      // Legacy / explicit _bContainsExe flag must be rejected
      _idRow: 1930003,
      _sFile: "abrams_auto_installer.zip",
      _nFilesize: 2048000,
      _sDownloadUrl: "https://gamebanana.com/dl/1930003",
      _sMd5Checksum: "11111111111111111111111111111111",
      _bContainsExe: true,
    },
    {
      // Live API v11 _aAnalysisWarnings.is_exe must be rejected
      _idRow: 1930004,
      _sFile: "abrams_setup.exe",
      _nFilesize: 52255112,
      _sDownloadUrl: "https://gamebanana.com/dl/1930004",
      _sAnalysisState: "done",
      _sAnalysisResult: "ok",
      _sAvState: "done",
      _sAvResult: "clean",
      _aAnalysisWarnings: { is_exe: true },
    },
    {
      // Live API v11 _aAnalysisWarnings.contains_exe array must be rejected
      _idRow: 1930005,
      _sFile: "abrams_suite.7z",
      _nFilesize: 94513280,
      _sDownloadUrl: "https://gamebanana.com/dl/1930005",
      _sAnalysisState: "done",
      _sAnalysisResult: "ok",
      _sAvState: "done",
      _sAvResult: "clean",
      _aAnalysisWarnings: { contains_exe: ["bin/helper.exe"] },
    },
    {
      // Infected antivirus result must be rejected
      _idRow: 1930006,
      _sFile: "abrams_infected.zip",
      _nFilesize: 1024000,
      _sDownloadUrl: "https://gamebanana.com/dl/1930006",
      _sAnalysisState: "done",
      _sAnalysisResult: "ok",
      _sAvState: "done",
      _sAvResult: "infected",
    },
    {
      // Bare /dl/ URL with no file id must be rejected
      _idRow: 1930007,
      _sFile: "abrams_bad_dl_path.zip",
      _nFilesize: 1024000,
      _sDownloadUrl: "https://gamebanana.com/dl/",
    },
    {
      // Pending-scan raw .exe filename must be rejected even before GB analysis finishes
      _idRow: 1930008,
      _sFile: "unscanned_dropper.exe",
      _nFilesize: 512000,
      _sDownloadUrl: "https://gamebanana.com/dl/1930008",
      _sAnalysisState: "pending",
      _sAnalysisResult: "unknown",
      _sAvState: "pending",
      _sAvResult: "unknown",
    },
  ],
};

// Live trashed mod ProfilePage shape (HTTP 200 with _bIsTrashed: true, _nStatus: "3", no _aFiles).
const FIXTURE_PROFILE_TRASHED = {
  _idRow: 540000,
  _nStatus: "3",
  _bIsPrivate: false,
  _bAccessorIsSubmitter: false,
  _bIsTrashed: true,
  _aTrashInfo: {
    _tsDateTrashed: 1759419699,
    _bHideReason: false,
    _bIsTrashedByOwner: true,
    _sReason: "No reason",
    _bIsNewTrashSystem: true,
  },
  _bIsWithheld: false,
  _sName: "Recently Trashed Mod",
};

// Live Game/20948/Subfeed-shaped response mixing Mod, Sound, Request, and Question models.
const FIXTURE_SUBFEED_MIXED = {
  _aMetadata: {
    _nRecordCount: 14513,
    _nPerpage: 15,
    _bIsComplete: false,
  },
  _aRecords: [
    {
      _idRow: 562166,
      _sModelName: "Mod",
      _sName: "Echo [Paradox Skin] | Reactive Textures",
      _tsDateAdded: 1734194572,
      _tsDateModified: 1796730792,
      _tsDateUpdated: 1796730857,
      _bHasFiles: true,
      _aRootCategory: { _sName: "Skins" },
      _aSubCategory: { _sName: "Paradox" },
      _bIsObsolete: false,
      _sInitialVisibility: "show",
      _bHasContentRatings: false,
    },
    {
      _idRow: 96676,
      _sModelName: "Sound",
      _sName: "Menu Music Replacement",
      _tsDateModified: 1796762249,
      _bHasFiles: true,
      _aRootCategory: { _sName: "In-Game Music" },
      _sInitialVisibility: "show",
      _bHasContentRatings: false,
    },
    {
      _idRow: 88001,
      _sModelName: "Request",
      _sName: "Skin Request Thread",
      _tsDateModified: 1796760000,
      _bHasFiles: false,
      _sInitialVisibility: "show",
      _bHasContentRatings: false,
    },
  ],
};

// ---------------------------------------------------------------------------
// Unit & Integration Tests against Real-Shape GameBanana API v11 Fixtures
// ---------------------------------------------------------------------------

describe("GameBanana API v11 Live-Shape Fixtures", () => {
  it("clamps Mod/Index URL pagination bounds to GameBanana API v11 limits (1..50)", () => {
    expect(GB_MAX_PER_PAGE).toBe(50);
    expect(buildGbIndexUrl(20948, 1, 100)).toContain("_nPerpage=50");
    expect(buildGbIndexUrl(20948, 0, 0)).toContain("_nPerpage=50");
    expect(buildGbIndexUrl(20948, -3, 10)).toContain("_nPage=1");
    expect(buildGbIndexUrl(20948, 2, 25)).toBe(
      "https://gamebanana.com/apiv11/Mod/Index?_nPerpage=25&_nPage=2&_aFilters%5BGeneric_Game%5D=20948",
    );
    expect(buildGbProfileUrl(562166)).toBe("https://gamebanana.com/apiv11/Mod/562166/ProfilePage");
  });

  it("detects NSFW / mature ratings across all live GameBanana v11 signals and visibility states", () => {
    // Live "warn" and "hide" visibility states
    expect(isGbRecordNsfw({ _sInitialVisibility: "warn" })).toBe(true);
    expect(isGbRecordNsfw({ _sInitialVisibility: "hide" })).toBe(true);
    expect(isGbRecordNsfw({ _sInitialVisibility: "WARN" })).toBe(true);
    expect(isGbRecordNsfw({ _sInitialVisibility: "show" })).toBe(false);

    // Live _aContentRatings object/map codes (ProfilePage omits _bHasContentRatings)
    expect(isGbRecordNsfw({ _aContentRatings: { st: "Sexual Themes" } })).toBe(true);
    expect(isGbRecordNsfw({ _aContentRatings: { nu: "Full Nudity" } })).toBe(true);
    expect(isGbRecordNsfw({ _aContentRatings: { sa: "Skimpy Attire" } })).toBe(true);
    expect(isGbRecordNsfw({ _aContentRatings: { sc: "Sexual Content" } })).toBe(true);
    expect(isGbRecordNsfw({ _aContentRatings: { go: "Gore" } })).toBe(true);
    expect(isGbRecordNsfw({ _aContentRatings: { bg: "Blood and Gore" } })).toBe(true);
    expect(isGbRecordNsfw({ _aContentRatings: { ft: "Fetishistic" } })).toBe(true);

    // Empty or falsy rating values do not falsely mark SFW mods as NSFW
    expect(isGbRecordNsfw({ _aContentRatings: {} })).toBe(false);
    expect(isGbRecordNsfw({ _aContentRatings: [] })).toBe(false);
    expect(isGbRecordNsfw({ _aContentRatings: { st: "", nu: false, go: null } })).toBe(false);
    expect(isGbRecordNsfw({ _bIsObsolete: true, _sInitialVisibility: "show" })).toBe(false);

    // Rating code extractor
    expect(extractGbContentRatingCodes(FIXTURE_PROFILE_WARN_PENDING._aContentRatings)).toEqual([
      "st",
      "tu",
      "sa",
      "lp",
    ]);
    expect(extractGbContentRatingCodes(FIXTURE_PROFILE_HIDE_MULTIFILE._aContentRatings)).toEqual([
      "sa",
      "nu",
    ]);

    // Availability helper
    expect(isGbRecordUnavailable({ _bIsWithheld: true })).toBe(true);
    expect(isGbRecordUnavailable({ _bIsTrashed: true })).toBe(true);
    expect(isGbRecordUnavailable({ _bIsPrivate: true })).toBe(true);
    expect(isGbRecordUnavailable({ _bIsObsolete: true })).toBe(false);
  });

  it("parses live Mod/Index and Subfeed payloads, filtering withheld mods and non-Mod entries", () => {
    const page1 = parseGbIndexResponse(FIXTURE_INDEX_PAGE_1);
    expect(page1.isComplete).toBe(false);
    expect(page1.rawRecordCount).toBe(5);
    expect(page1.recordCount).toBe(7);
    expect(page1.perPage).toBe(5);
    expect(page1.unavailableModIds).toEqual([759001]);

    // 4 active/obsolete mods remain after excluding withheld mod 759001
    expect(page1.records.map((r) => r.gbModId)).toEqual([562166, 753221, 752659, 701832]);

    const paradox = page1.records[0]!;
    expect(paradox.categoryName).toBe("Skins");
    expect(paradox.subCategoryName).toBe("Paradox");
    expect(paradox.nsfw).toBe(false);
    // Uses max(_tsDateModified, _tsDateUpdated) so updates trigger profile re-fetch
    expect(paradox.dateModified).toBe(1796730857);
    expect(paradox.dateUpdated).toBe(1796730857);
    expect(paradox.gameId).toBe(20948);

    const celeste = page1.records[1]!;
    expect(celeste.nsfw).toBe(true);
    expect(celeste.hasContentRatings).toBe(true);

    const obsolete = page1.records[3]!;
    expect(obsolete.isObsolete).toBe(true);
    expect(obsolete.nsfw).toBe(false);

    // Subfeed mixes Mod + Sound + Request -> only Mod records are retained
    const subfeed = parseGbIndexResponse(FIXTURE_SUBFEED_MIXED);
    expect(subfeed.rawRecordCount).toBe(3);
    expect(subfeed.perPage).toBe(15);
    expect(subfeed.records).toHaveLength(1);
    expect(subfeed.records[0]?.gbModId).toBe(562166);
  });

  it("parses real ProfilePage shapes, rejects executables/AV threats, and handles pending MD5 + trashed mods", () => {
    // 1. SFW hero skin (only active _aFiles parsed, _aArchivedFiles ignored)
    const sfw = parseGbProfileFiles(FIXTURE_PROFILE_SFW_PARADOX);
    expect(sfw.nsfw).toBe(false);
    expect(sfw.hasContentRatings).toBe(false);
    expect(sfw.contentRatings).toEqual([]);
    expect(sfw.categoryName).toBe("Skins");
    expect(sfw.subCategoryName).toBe("Paradox");
    expect(sfw.gameId).toBe(20948);
    expect(sfw.files).toEqual([
      {
        gbFileId: 1924969,
        fileName: "echo_dec_2026.zip",
        downloadUrl: "https://gamebanana.com/dl/1924969",
        byteSize: 44712021,
        md5Checksum: "1ce15b7312cedaaf79f9d84c0b8da44f",
      },
    ]);

    // 2. Content-rated "warn" mod where _bHasContentRatings is omitted and MD5 is empty (pending scan)
    const warnPending = parseGbProfileFiles(FIXTURE_PROFILE_WARN_PENDING);
    expect(warnPending.nsfw).toBe(true);
    expect(warnPending.hasContentRatings).toBe(true);
    expect(warnPending.contentRatings).toEqual(["st", "tu", "sa", "lp"]);
    expect(warnPending.hasPendingAvFiles).toBe(true);
    expect(warnPending.files).toHaveLength(1);
    expect(warnPending.files[0]?.md5Checksum).toBeUndefined();
    expect(warnPending.files[0]?.avPending).toBe(true);
    expect(warnPending.files[0]?.downloadUrl).toBe("https://gamebanana.com/dl/1925572");

    // 3. Multi-file "hide" mod accepting both /dl/<id> and files.gamebanana.com URLs
    const multi = parseGbProfileFiles(FIXTURE_PROFILE_HIDE_MULTIFILE);
    expect(multi.nsfw).toBe(true);
    expect(multi.hasContentRatings).toBe(true);
    expect(multi.files).toHaveLength(3);
    expect(multi.files.map((f) => f.downloadUrl)).toEqual([
      "https://gamebanana.com/dl/1924436",
      "https://files.gamebanana.com/mods/pak82_dir.rar",
      "https://gamebanana.com/dl/1925461",
    ]);

    // 4. Executable, AV-infected, and malformed URLs rejected; safe sibling archives kept
    const mixed = parseGbProfileFiles(FIXTURE_PROFILE_MIXED_FILES_WITH_EXE);
    expect(mixed.nsfw).toBe(false);
    expect(mixed.files).toEqual([
      {
        gbFileId: 1930001,
        fileName: "abrams_clean_vpk.zip",
        downloadUrl: "https://gamebanana.com/dl/1930001",
        byteSize: 8388608,
        md5Checksum: "0123456789abcdef0123456789abcdef",
      },
      {
        gbFileId: 1930002,
        fileName: "abrams_alt_mirror.7z",
        downloadUrl: "https://files.gamebanana.com/mods/abrams_alt_mirror.7z",
        byteSize: 4194304,
        md5Checksum: "fedcba9876543210fedcba9876543210",
      },
    ]);
    expect(isUnsafeGbFile({ _bContainsExe: true }, "archive.zip")).toBe(true);
    expect(isUnsafeGbFile({ _aAnalysisWarnings: { is_exe: true } }, "installer.bin")).toBe(true);
    expect(
      isUnsafeGbFile({ _aAnalysisWarnings: { contains_exe: ["run.exe"] } }, "pack.7z"),
    ).toBe(true);
    expect(isUnsafeGbFile({ _sAvState: "done", _sAvResult: "clean" }, "skin.vpk")).toBe(false);

    // 5. Trashed mod ProfilePage returns isTrashed: true and empty files
    const trashed = parseGbProfileFiles(FIXTURE_PROFILE_TRASHED);
    expect(trashed.isTrashed).toBe(true);
    expect(trashed.files).toEqual([]);

    // 6. GameBanana JSON error payload throws cleanly
    expect(() =>
      parseGbProfileFiles({
        _sErrorCode: "NO_SUCH_RECORD",
        _sErrorMessage: "This Mod doesn't exist",
      }),
    ).toThrow(/NO_SUCH_RECORD/);
  });

  it("syncs multi-page live-shape feeds to completion, skips withheld/trashed mods, and preserves NSFW on re-sync", async () => {
    const { env, kv } = createFixtureEnv();

    // Pre-seed withheld mod 759001 as a stale SFW record to verify sync revokes it
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 759001,
      displayName: "Formerly SFW Mod",
      nsfw: false,
      hasContentRatings: false,
      files: [],
      updatedAt: "2026-12-07T00:00:00.000Z",
    });

    const requestedUrls: string[] = [];
    const profileById: Record<number, unknown> = {
      562166: FIXTURE_PROFILE_SFW_PARADOX,
      753221: FIXTURE_PROFILE_WARN_PENDING,
      752659: FIXTURE_PROFILE_HIDE_MULTIFILE,
      754100: FIXTURE_PROFILE_MIXED_FILES_WITH_EXE,
      540000: FIXTURE_PROFILE_TRASHED,
    };

    const mockFetch: typeof fetch = async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      requestedUrls.push(url);

      if (url.includes("/Mod/Index")) {
        const parsed = new URL(url);
        const page = Number(parsed.searchParams.get("_nPage"));
        if (page === 1) {
          return new Response(JSON.stringify(FIXTURE_INDEX_PAGE_1), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
        if (page === 2) {
          return new Response(JSON.stringify(FIXTURE_INDEX_PAGE_2), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
        return new Response(
          JSON.stringify({
            _aMetadata: { _nRecordCount: 7, _bIsComplete: true, _nPerpage: 5 },
            _aRecords: [],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }

      const profileMatch = /\/Mod\/(\d+)\/ProfilePage$/.exec(url);
      if (profileMatch?.[1]) {
        const modId = Number(profileMatch[1]);
        if (modId in profileById) {
          return new Response(JSON.stringify(profileById[modId]), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
      }

      return new Response(
        JSON.stringify({ _sErrorCode: "NO_SUCH_RECORD", _sErrorMessage: "Not found" }),
        { status: 404, headers: { "Content-Type": "application/json" } },
      );
    };

    // Run 1: traverses page 1 -> page 2 even though page 1 dropped withheld mod 759001!
    const run1 = await syncGameBananaDeadlockMods(env, {
      fetchFn: mockFetch,
      maxPages: 5,
      perPage: 5,
      maxProfileFetches: 20,
      nowIso: "2026-12-08T16:30:00.000Z",
    });

    expect(run1.gameId).toBe(20948);
    expect(run1.pagesFetched).toBe(2);
    // Indexed: 562166 (SFW), 753221 (warn NSFW), 752659 (hide NSFW), 701832 (obsolete SFW), 754100 (mixed SFW)
    expect(run1.modsIndexed).toBe(5);
    // Profiles fetched: 562166, 753221, 752659, 754100, 540000 (759001 skipped on index; 701832 obsolete skipped profile)
    expect(run1.profilesFetched).toBe(5);
    expect(run1.nsfwCount).toBe(2);
    // Skipped: 759001 (withheld in index) + 540000 (trashed on ProfilePage)
    expect(run1.skippedCount).toBe(2);
    expect(run1.errors).toEqual([]);
    expect(requestedUrls.some((u) => u.includes("/Mod/759001/ProfilePage"))).toBe(false);
    expect(requestedUrls.some((u) => u.includes("/Mod/701832/ProfilePage"))).toBe(false);

    // Verify stored KV records
    const paradox = await getGbModRecord(env.MOD_INDEX, 562166);
    expect(paradox?.nsfw).toBe(false);
    expect(paradox?.categoryName).toBe("Skins / Paradox");
    expect(paradox?.dateModified).toBe(1796730857);
    expect(paradox?.files).toHaveLength(1);
    expect(paradox?.files[0]?.md5Checksum).toBe("1ce15b7312cedaaf79f9d84c0b8da44f");

    const celeste = await getGbModRecord(env.MOD_INDEX, 753221);
    expect(celeste?.nsfw).toBe(true);
    expect(celeste?.hasContentRatings).toBe(true);
    expect(celeste?.categoryName).toBe("Skins / Celeste");

    const haze = await getGbModRecord(env.MOD_INDEX, 752659);
    expect(haze?.nsfw).toBe(true);
    expect(haze?.files).toHaveLength(3);

    const abrams = await getGbModRecord(env.MOD_INDEX, 754100);
    expect(abrams?.nsfw).toBe(false);
    expect(abrams?.files.map((f) => f.gbFileId)).toEqual([1930001, 1930002]);

    // Withheld mod 759001 had its stale SFW entry deleted; trashed mod 540000 was never stored
    expect(await getGbModRecord(env.MOD_INDEX, 759001)).toBeNull();
    expect(await getGbModRecord(env.MOD_INDEX, 540000)).toBeNull();

    // Verify MatchRoom enrichment denies verifiedSfw to withheld/trashed mods and enforces NSFW on warn mods
    const sliceHash = await sha256Hex("celeste-slice");
    const enrichedWarn = await enrichHeroModDescriptor(env.MOD_INDEX, {
      heroSlug: "celeste",
      sliceSha256: sliceHash,
      source: "gamebanana",
      gbModId: 753221,
      gbFileId: 1925572,
      displayName: "Stylized Suit Celeste",
      byteSize: 4096,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: true,
    });
    expect(enrichedWarn?.nsfw).toBe(true);
    expect(enrichedWarn?.verifiedSfw).toBe(false);

    const enrichedWithheld = await enrichHeroModDescriptor(env.MOD_INDEX, {
      heroSlug: "haze",
      sliceSha256: await sha256Hex("withheld-slice"),
      source: "gamebanana",
      gbModId: 759001,
      displayName: "Withheld Mod",
      byteSize: 2048,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: true,
    });
    expect(enrichedWithheld?.verifiedSfw).toBe(false);

    // Run 2: cache hit on AV-complete NSFW mod (752659) where an index summary omits NSFW flag
    // must NOT wipe cached nsfw: true and must skip redundant KV writes.
    const cachedOnlyIndex = {
      _aMetadata: { _nRecordCount: 1, _bIsComplete: true, _nPerpage: 50 },
      _aRecords: [
        {
          _idRow: 752659,
          _sModelName: "Mod",
          _sName: "Haze Multi-Variant Pack",
          _tsDateModified: 1796757957,
          _bHasFiles: true,
          _aGame: DEADLOCK_GAME_STUB,
          _bIsObsolete: false,
          _sInitialVisibility: "show",
          _bHasContentRatings: false,
        },
      ],
    };

    const putsBeforeRun2 = kv.putCount;
    const run2 = await syncGameBananaDeadlockMods(env, {
      fetchFn: async () =>
        new Response(JSON.stringify(cachedOnlyIndex), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
      maxPages: 1,
      nowIso: "2026-12-08T22:30:00.000Z",
    });

    expect(run2.profilesFetched).toBe(0);
    expect(run2.kvWrites).toBe(0);
    // Only the single GB_SYNC_STATE_KEY summary write occurs; unchanged gb:mod records are skipped.
    expect(kv.putCount - putsBeforeRun2).toBe(1);
    expect(run2.nsfwCount).toBe(1);
    const hazeAfterCacheHit = await getGbModRecord(env.MOD_INDEX, 752659);
    expect(hazeAfterCacheHit?.nsfw).toBe(true);
    expect(hazeAfterCacheHit?.hasContentRatings).toBe(true);
    expect(kv.store.has(GB_SYNC_STATE_KEY)).toBe(true);
  });

  it("stops cleanly on empty final page and preserves cached NSFW when a previously NSFW mod is trashed", async () => {
    const { env } = createFixtureEnv();

    // Pre-seed mod 540000 as previously known NSFW before it got trashed on GameBanana
    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 540000,
      displayName: "Previously NSFW Mod",
      nsfw: true,
      hasContentRatings: true,
      files: [
        {
          gbFileId: 999001,
          fileName: "old_nsfw.zip",
          downloadUrl: "https://gamebanana.com/dl/999001",
          byteSize: 1024,
        },
      ],
      updatedAt: "2026-12-07T00:00:00.000Z",
    });

    const mockFetch: typeof fetch = async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/Mod/Index") && url.includes("_nPage=1")) {
        return new Response(
          JSON.stringify({
            _aMetadata: { _nRecordCount: 1, _bIsComplete: false, _nPerpage: 1 },
            _aRecords: [
              {
                _idRow: 540000,
                _sModelName: "Mod",
                _sName: "Previously NSFW Mod",
                _tsDateModified: 1759419699,
                _bHasFiles: true,
                _aGame: DEADLOCK_GAME_STUB,
                _sInitialVisibility: "show",
                _bHasContentRatings: false,
              },
            ],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      if (url.includes("/Mod/540000/ProfilePage")) {
        return new Response(JSON.stringify(FIXTURE_PROFILE_TRASHED), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      return new Response(
        JSON.stringify({
          _aMetadata: { _nRecordCount: 1, _bIsComplete: true, _nPerpage: 1 },
          _aRecords: [],
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    };

    const result = await syncGameBananaDeadlockMods(env, {
      fetchFn: mockFetch,
      maxPages: 3,
      perPage: 1,
      forceRefresh: true,
      nowIso: "2026-12-08T23:00:00.000Z",
    });

    expect(result.pagesFetched).toBe(1);
    expect(result.profilesFetched).toBe(1);
    expect(result.modsIndexed).toBe(0);
    expect(result.skippedCount).toBe(1);
    expect(result.errors).toEqual([]);

    // NSFW flag preserved while all downloadable files are stripped
    const preserved = await getGbModRecord(env.MOD_INDEX, 540000);
    expect(preserved?.nsfw).toBe(true);
    expect(preserved?.files).toEqual([]);
  });

  it("retries quota-deferred mods on the next sync run without forceRefresh", async () => {
    const { env } = createFixtureEnv();

    const indexTwoMods = {
      _aMetadata: { _nRecordCount: 2, _bIsComplete: true, _nPerpage: 50 },
      _aRecords: [
        FIXTURE_INDEX_PAGE_1._aRecords[0],
        FIXTURE_INDEX_PAGE_1._aRecords[2],
      ],
    };

    const mockFetch: typeof fetch = async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/Mod/Index")) {
        return new Response(JSON.stringify(indexTwoMods), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url.includes("/Mod/562166/ProfilePage")) {
        return new Response(JSON.stringify(FIXTURE_PROFILE_SFW_PARADOX), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url.includes("/Mod/752659/ProfilePage")) {
        return new Response(JSON.stringify(FIXTURE_PROFILE_HIDE_MULTIFILE), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      return new Response("Not Found", { status: 404 });
    };

    // Run 1: budget allows only 1 profile fetch -> 562166 profiled, 752659 deferred
    const run1 = await syncGameBananaDeadlockMods(env, {
      fetchFn: mockFetch,
      maxPages: 1,
      maxProfileFetches: 1,
      nowIso: "2026-12-08T17:00:00.000Z",
    });
    expect(run1.modsIndexed).toBe(2);
    expect(run1.profilesFetched).toBe(1);
    expect((await getGbModRecord(env.MOD_INDEX, 562166))?.files).toHaveLength(1);
    expect((await getGbModRecord(env.MOD_INDEX, 752659))?.files).toHaveLength(0);

    // Run 2: 562166 is a cache hit, 752659 automatically fetches its 3 files
    const run2 = await syncGameBananaDeadlockMods(env, {
      fetchFn: mockFetch,
      maxPages: 1,
      maxProfileFetches: 1,
      nowIso: "2026-12-08T18:00:00.000Z",
    });
    expect(run2.modsIndexed).toBe(2);
    expect(run2.profilesFetched).toBe(1);
    expect((await getGbModRecord(env.MOD_INDEX, 752659))?.files).toHaveLength(3);

    // Run 3: both are now cached -> 0 profile fetches and 0 mod KV writes
    const run3 = await syncGameBananaDeadlockMods(env, {
      fetchFn: mockFetch,
      maxPages: 1,
      maxProfileFetches: 1,
      nowIso: "2026-12-08T19:00:00.000Z",
    });
    expect(run3.profilesFetched).toBe(0);
    expect(run3.kvWrites).toBe(0);
  });

  it("enforces strict archive extension allowlist, checks Mod/Index _sErrorCode, and re-fetches pending AV files until clean (SRV-H5 / SRV-L3)", async () => {
    // Strict allowlist accepts only .vpk, .zip, .7z, .rar and rejects scripts/executables/archives outside allowlist.
    for (const safe of ["skin.vpk", "pack.zip", "mod.7z", "variant.RAR"]) {
      expect(isUnsafeGbFile({ _sAvState: "done", _sAvResult: "clean" }, safe)).toBe(false);
    }
    for (const unsafe of [
      "dropper.exe",
      "script.sh",
      "payload.py",
      "exploit.js",
      "loader.jar",
      "binary.elf",
      "helper.dll",
      "archive.tar.gz",
      "README.txt",
    ]) {
      expect(isUnsafeGbFile({ _sAvState: "done", _sAvResult: "clean" }, unsafe)).toBe(true);
    }

    expect(isGbFileAvPending({ _sAvState: "pending", _sAnalysisState: "done" })).toBe(true);
    expect(isGbFileAvPending({ _sAvState: "done", _sAnalysisState: "pending" })).toBe(true);
    expect(isGbFileAvPending({ _sAvState: "done", _sAnalysisState: "done" })).toBe(false);

    // SRV-L3: Mod/Index JSON error payload throws cleanly.
    expect(() =>
      parseGbIndexResponse({
        _sErrorCode: "INVALID_PERPAGE",
        _sErrorMessage: "Perpage exceeds 50",
      }),
    ).toThrow(/INVALID_PERPAGE/);

    // Pending-AV SFW mod: excluded from verifiedSfw, does NOT advance dateModified, and re-fetches next sync.
    const { env } = createFixtureEnv();
    const pendingFileHash = await sha256Hex("pending-av-skin-vpk");
    let avDone = false;

    const mockFetch: typeof fetch = async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/Mod/Index")) {
        return new Response(
          JSON.stringify({
            _aMetadata: { _nRecordCount: 1, _bIsComplete: true, _nPerpage: 50 },
            _aRecords: [
              {
                _idRow: 810001,
                _sModelName: "Mod",
                _sName: "Fresh SFW Skin",
                _tsDateModified: 1796800000,
                _bHasFiles: true,
                _aGame: DEADLOCK_GAME_STUB,
                _bIsObsolete: false,
                _sInitialVisibility: "show",
                _bHasContentRatings: false,
              },
            ],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      if (url.includes("/Mod/810001/ProfilePage")) {
        return new Response(
          JSON.stringify({
            _idRow: 810001,
            _sName: "Fresh SFW Skin",
            _sInitialVisibility: "show",
            _aGame: DEADLOCK_GAME_STUB,
            _aFiles: [
              {
                _idRow: 1990001,
                _sFile: "fresh_skin.zip",
                _nFilesize: 4096,
                _sDownloadUrl: "https://gamebanana.com/dl/1990001",
                _sSha256Checksum: pendingFileHash,
                _sAnalysisState: avDone ? "done" : "pending",
                _sAnalysisResult: avDone ? "ok" : "unknown",
                _sAvState: avDone ? "done" : "pending",
                _sAvResult: avDone ? "clean" : "unknown",
              },
            ],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      return new Response("Not Found", { status: 404 });
    };

    const runPending = await syncGameBananaDeadlockMods(env, {
      fetchFn: mockFetch,
      maxPages: 1,
      nowIso: "2026-12-09T01:00:00.000Z",
    });
    expect(runPending.profilesFetched).toBe(1);

    const modPending = await getGbModRecord(env.MOD_INDEX, 810001);
    expect(modPending?.dateModified).toBeUndefined();
    expect(modPending?.files[0]?.avPending).toBe(true);

    const hashPending = await getModIndexRecord(env.MOD_INDEX, pendingFileHash);
    expect(hashPending?.verifiedSfw).toBe(false);
    expect(hashPending?.avPending).toBe(true);

    // Descriptor enrichment must NOT grant verifiedSfw while AV is pending.
    const enrichedPending = await enrichHeroModDescriptor(env.MOD_INDEX, {
      heroSlug: "atlas",
      sliceSha256: await sha256Hex("client-slice-pending"),
      source: "gamebanana",
      gbModId: 810001,
      gbFileId: 1990001,
      downloadUrl: "https://gamebanana.com/dl/1990001",
      displayName: "Fresh SFW Skin",
      byteSize: 4096,
      hasVisuals: true,
      hasAudio: false,
      nsfw: false,
      verifiedSfw: true,
    });
    expect(enrichedPending?.verifiedSfw).toBe(false);
    expect(enrichedPending?.source).toBe("r2");
    expect(enrichedPending?.downloadUrl).toBeUndefined();

    // Once AV scan completes cleanly, next sync automatically re-fetches, advances dateModified, and verifies SFW.
    avDone = true;
    const runClean = await syncGameBananaDeadlockMods(env, {
      fetchFn: mockFetch,
      maxPages: 1,
      nowIso: "2026-12-09T02:00:00.000Z",
    });
    expect(runClean.profilesFetched).toBe(1);

    const modClean = await getGbModRecord(env.MOD_INDEX, 810001);
    expect(modClean?.dateModified).toBe(1796800000);
    expect(modClean?.files[0]?.avPending).toBeUndefined();

    const hashClean = await getModIndexRecord(env.MOD_INDEX, pendingFileHash);
    expect(hashClean?.verifiedSfw).toBe(true);

    // Subsequent sync is now a pure cache hit: 0 profile fetches, 0 KV mod writes.
    const runCached = await syncGameBananaDeadlockMods(env, {
      fetchFn: mockFetch,
      maxPages: 1,
      nowIso: "2026-12-09T03:00:00.000Z",
    });
    expect(runCached.profilesFetched).toBe(0);
    expect(runCached.kvWrites).toBe(0);
  });

  it("revokes sha256:<hash> KV records when a previously cached GB mod becomes withheld/trashed", async () => {
    const { env } = createFixtureEnv();
    const revokedHash = await sha256Hex("formerly-sfw-gb-file");

    await putGbModRecord(env.MOD_INDEX, {
      gbModId: 759001,
      displayName: "Formerly SFW Mod",
      nsfw: false,
      hasContentRatings: false,
      files: [
        {
          gbFileId: 1995001,
          fileName: "formerly_sfw.zip",
          downloadUrl: "https://gamebanana.com/dl/1995001",
          byteSize: 2048,
          sha256: revokedHash,
        },
      ],
      updatedAt: "2026-12-08T00:00:00.000Z",
    });
    await putModIndexRecord(env.MOD_INDEX, {
      sha256: revokedHash,
      source: "gamebanana",
      gbModId: 759001,
      gbFileId: 1995001,
      downloadUrl: "https://gamebanana.com/dl/1995001",
      displayName: "Formerly SFW Mod",
      sourceNsfw: false,
      nsfw: false,
      verifiedSfw: true,
      blocked: false,
      flagCounts: { nsfw: 0, broken: 0, cheat: 0 },
      flagReporters: emptyFlagReporters(),
      updatedAt: "2026-12-08T00:00:00.000Z",
    });

    await syncGameBananaDeadlockMods(env, {
      fetchFn: async () =>
        new Response(
          JSON.stringify({
            _aMetadata: { _nRecordCount: 1, _bIsComplete: true, _nPerpage: 50 },
            _aRecords: [FIXTURE_INDEX_PAGE_1._aRecords[3]], // withheld mod 759001
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        ),
      maxPages: 1,
      nowIso: "2026-12-09T04:00:00.000Z",
    });

    expect(await getGbModRecord(env.MOD_INDEX, 759001)).toBeNull();
    const revokedRecord = await getModIndexRecord(env.MOD_INDEX, revokedHash);
    expect(revokedRecord?.verifiedSfw).toBe(false);
    expect(revokedRecord?.blocked).toBe(true);
  });

  it("advances rolling catalog cursor (nextStartPage) across cron runs while always checking page 1", async () => {
    const { env } = createFixtureEnv();
    const totalPages = 6;
    const visitedByRun: number[][] = [];

    const makeMockFetch = (bucket: number[]): typeof fetch => async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      const parsed = new URL(url);
      const page = Number(parsed.searchParams.get("_nPage"));
      bucket.push(page);
      return new Response(
        JSON.stringify({
          _aMetadata: {
            _nRecordCount: totalPages,
            _bIsComplete: page >= totalPages,
            _nPerpage: 1,
          },
          _aRecords: [
            {
              _idRow: 900000 + page,
              _sModelName: "Mod",
              _sName: `Catalog Mod Page ${page}`,
              _tsDateModified: 1796800000 + page,
              _bHasFiles: false,
              _aGame: DEADLOCK_GAME_STUB,
              _sInitialVisibility: "show",
              _bHasContentRatings: false,
            },
          ],
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    };

    // Run 1: visits [1, 2, 3], saves nextStartPage = 4
    const r1Pages: number[] = [];
    const r1 = await syncGameBananaDeadlockMods(env, {
      fetchFn: makeMockFetch(r1Pages),
      maxPages: 3,
      perPage: 1,
      fetchProfiles: false,
    });
    visitedByRun.push(r1Pages);
    expect(r1Pages).toEqual([1, 2, 3]);
    expect(r1.nextStartPage).toBe(4);

    // Run 2: visits [1, 4, 5], saves nextStartPage = 6
    const r2Pages: number[] = [];
    const r2 = await syncGameBananaDeadlockMods(env, {
      fetchFn: makeMockFetch(r2Pages),
      maxPages: 3,
      perPage: 1,
      fetchProfiles: false,
    });
    visitedByRun.push(r2Pages);
    expect(r2Pages).toEqual([1, 4, 5]);
    expect(r2.nextStartPage).toBe(6);

    // Run 3: visits [1, 6] (reaches end of catalog), wraps nextStartPage = 1
    const r3Pages: number[] = [];
    const r3 = await syncGameBananaDeadlockMods(env, {
      fetchFn: makeMockFetch(r3Pages),
      maxPages: 3,
      perPage: 1,
      fetchProfiles: false,
    });
    visitedByRun.push(r3Pages);
    expect(r3Pages).toEqual([1, 6]);
    expect(r3.nextStartPage).toBe(1);

    // Run 4: starts fresh traversal [1, 2, 3] with 0 mod KV writes since all mods are unchanged!
    const r4Pages: number[] = [];
    const r4 = await syncGameBananaDeadlockMods(env, {
      fetchFn: makeMockFetch(r4Pages),
      maxPages: 3,
      perPage: 1,
      fetchProfiles: false,
    });
    expect(r4Pages).toEqual([1, 2, 3]);
    expect(r4.kvWrites).toBe(0);
    expect(visitedByRun).toHaveLength(3);
  });

  it("blocks off-host redirects and caps oversized JSON responses in fetchJsonWithTimeout", async () => {
    // 1. Off-host redirect blocked
    await expect(
      fetchJsonWithTimeout("https://gamebanana.com/apiv11/Mod/Index", 5000, async () =>
        new Response(null, {
          status: 302,
          headers: { Location: "https://evil.example/fake.json" },
        }),
      ),
    ).rejects.toThrow(/Blocked off-host redirect/);

    // 2. Same-host https redirect allowed
    let redirectCalls = 0;
    const redirected = await fetchJsonWithTimeout(
      "https://gamebanana.com/apiv11/Mod/Index",
      5000,
      async (input) => {
        redirectCalls++;
        const url = typeof input === "string" ? input : input.toString();
        if (url.endsWith("/Mod/Index")) {
          return new Response(null, {
            status: 302,
            headers: { Location: "https://www.gamebanana.com/apiv11/Mod/Index?ok=1" },
          });
        }
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      },
    );
    expect(redirectCalls).toBe(2);
    expect(redirected).toEqual({ ok: true });

    // 3. Oversized JSON response rejected before full buffering
    await expect(
      fetchJsonWithTimeout(
        "https://gamebanana.com/apiv11/Mod/Index",
        5000,
        async () =>
          new Response(JSON.stringify({ pad: "x".repeat(2048) }), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
        512,
      ),
    ).rejects.toThrow(/byte limit/);
  });

  it("enforces maxKvWrites per run without advancing cursor past unfinished pages", async () => {
    const { env, kv } = createFixtureEnv();
    const fetchFn: typeof fetch = async () =>
      new Response(JSON.stringify(FIXTURE_INDEX_PAGE_1), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });

    const res = await syncGameBananaDeadlockMods(env, {
      fetchFn,
      maxPages: 2,
      perPage: 5,
      fetchProfiles: false,
      maxKvWrites: 2,
    });
    expect(res.kvWrites).toBe(2);
    expect(res.modsIndexed).toBe(2);
    // 2 mod records + 1 sync state record = 3 total KV puts
    expect(kv.putCount).toBe(3);
    expect(res.nextStartPage).toBe(1);
  });
});
