// Glamour Agent <-> Panorama UI wire protocol types, defaults, and validators.
// Wire-compatible with crates/glamour-agent/src/config.rs & bridge_http.rs.

export const DEFAULT_BRIDGE_URL = 'https://glamour.rndaom.com/bridge.html';
export const DEFAULT_AGENT_PORT = 38471;
export const SOUND_GEN_CONVAR = 'citadel_fake_number_of_games_played';
export const SOUND_GEN_MIN = 0;
export const SOUND_GEN_MAX = 3;

export const MIN_MAP_LOAD_WAIT_MS = 1000;
export const MAX_MAP_LOAD_WAIT_MS = 10000;
export const DEFAULT_MAP_LOAD_WAIT_MS = 3500;

export const MIN_CACHE_CAP_MB = 256;
export const MAX_CACHE_CAP_MB = 32768;
export const DEFAULT_CACHE_CAP_MB = 2048;

export const MAP_LOAD_WAIT_OPTIONS_MS = [2000, 2500, 3500, 4000, 5000] as const;
export const CACHE_CAP_OPTIONS_MB = [512, 1024, 2048, 4096, 8192] as const;

export type UnmoddedPeerFallback = 'keep_local' | 'vanilla';
export type FlagReason = 'nsfw' | 'broken' | 'cheat';
export type RosterTeam = 'ally' | 'enemy';
export type ModSlot = 'skin' | 'audio' | 'both';

export type PeerModStatus =
  | 'Loaded'
  | 'Loaded (partial)'
  | 'Downloading'
  | 'Verifying'
  | 'No mod'
  | 'Waiting'
  | 'Prefer Local'
  | 'Vanilla fallback'
  | 'Static Mode (Needs WinFsp)'
  | 'Blocked: NSFW'
  | 'Blocked: Streamer SFW'
  | 'Blocked: Safety'
  | 'Blocked: Unverified Upload'
  | 'Blocked: Crash Quarantine'
  | 'Blocked: Unsafe URL'
  | 'Blocked: Oversized'
  | 'Blocked: Corrupt VPK'
  | 'Blocked: Hash Mismatch'
  | 'Blocked: Unsafe Archive'
  | 'Hidden';

const VALID_PEER_STATUSES: ReadonlySet<string> = new Set<PeerModStatus>([
  'Loaded',
  'Loaded (partial)',
  'Downloading',
  'Verifying',
  'No mod',
  'Waiting',
  'Prefer Local',
  'Vanilla fallback',
  'Static Mode (Needs WinFsp)',
  'Blocked: NSFW',
  'Blocked: Streamer SFW',
  'Blocked: Safety',
  'Blocked: Unverified Upload',
  'Blocked: Crash Quarantine',
  'Blocked: Unsafe URL',
  'Blocked: Oversized',
  'Blocked: Corrupt VPK',
  'Blocked: Hash Mismatch',
  'Blocked: Unsafe Archive',
  'Hidden',
]);

const VALID_FLAG_REASONS: ReadonlySet<string> = new Set<FlagReason>([
  'nsfw',
  'broken',
  'cheat',
]);

export interface GlamourSettings {
  enabled: boolean;
  hideNsfw: boolean;
  streamerSfwOnly: boolean;
  allowStrangerUploads: boolean;
  allowStrangerCustomSkins: boolean;
  allowStrangerCustomAudio: boolean;
  vanillaWhenPeerUnmodded: boolean;
  maxDownloadWaitMs: number;
  cacheCapMb: number;
  perHeroShare: Record<string, boolean>;
  perHeroPreferLocal: Record<string, boolean>;
  trustedPeerNames?: Record<string, string>;
  quarantinedHashes?: string[];
}

export interface InstalledModInfo {
  id: string;
  name: string;
  hasVisuals: boolean;
  hasAudio: boolean;
  safetyOk: boolean;
  skinSafetyOk?: boolean;
  audioSafetyOk?: boolean;
  localOnly?: boolean;
  corrupt?: boolean;
  safetyReason?: string | null;
  sliceByteSize?: number;
  nsfw: boolean;
  sliceSha256?: string;
  sourceKind?: string;
  packId?: string;
  packHeroCount?: number;
}

export interface GlobalPackState {
  packId: string;
  name: string;
  heroCount: number;
  visualHeroCount?: number;
  audioHeroCount?: number;
  activeHeroCount: number;
  activeSkinCount: number;
  activeAudioCount: number;
  globalAudioActive?: boolean;
  hasVisuals: boolean;
  hasAudio: boolean;
  safetyOk: boolean;
  unsafeHeroCount: number;
  nsfw: boolean;
  sourceKind: string;
}

export interface LocalHeroState {
  slug: string;
  heroId?: number;
  displayName: string;
  portraitImage?: string;
  installedMods: InstalledModInfo[];
  activeModId: string | null;
  activeSkinModId: string | null;
  activeAudioModId: string | null;
  shareEnabled: boolean;
  preferLocal: boolean;
}

export interface MatchPeerState {
  peerId: string;
  heroSlug: string;
  playerName: string;
  modName: string | null;
  sliceSha256?: string | null;
  gbModId?: number | null;
  status: PeerModStatus;
  hidden: boolean;
  muted: boolean;
  trusted: boolean;
  nsfw: boolean;
  missedWindow: boolean;
  source?: 'gamebanana' | 'r2' | string;
  hasVisuals?: boolean;
  hasAudio?: boolean;
  byteSize?: number;
  reportCount?: number;
  audioPendingApproval?: boolean;
  audioStatus?: string | null;
  audioLayerHash?: string | null;
  audioLayerName?: string | null;
  audioLayerBytes?: number | null;
}

export interface MatchState {
  inMatch: boolean;
  matchId: string | null;
  localHeroSlug: string | null;
  currentMap: string | null;
  canQuickReloadSkin: boolean;
  pendingSkinReload: boolean;
  peers: MatchPeerState[];
}

export interface SyncProgressState {
  active: boolean;
  completed: number;
  total: number;
  label: string | null;
}

export interface StateSnapshot {
  type: 'state_snapshot';
  connected: boolean;
  deviceId?: string;
  soundGen: number;
  mountMode?: string | null;
  audioRestartPending: boolean;
  syncProgress?: SyncProgressState | null;
  settings: GlamourSettings;
  localHeroes: LocalHeroState[];
  globalPacks: GlobalPackState[];
  matchState: MatchState;
  heroIdMap?: Record<string, string>;
}

export interface RosterPlayerReport {
  heroSlug: string;
  heroId?: number;
  playerName: string;
  isLocal: boolean;
  team: RosterTeam;
}

export type AgentCommand =
  | { cmd: 'select_local_mod'; heroSlug: string; modId: string | null; slot?: ModSlot }
  | {
      cmd: 'select_global_pack';
      packId: string;
      enabled: boolean;
      slot?: ModSlot;
      overrideCustom?: boolean;
    }
  | { cmd: 'set_peer_override'; peerId: string; hidden?: boolean; muted?: boolean; trusted?: boolean }
  | { cmd: 'unquarantine_hash'; hash: string }
  | { cmd: 'flag_mod'; sliceSha256: string; reason: FlagReason; gbModId?: number }
  | { cmd: 'update_settings'; patch: Partial<GlamourSettings> }
  | { cmd: 'report_roster'; localHeroSlug: string | null; players: RosterPlayerReport[] }
  | { cmd: 'rescan_library' }
  | { cmd: 'request_state' };

export type AgentToUiMessage =
  | StateSnapshot
  | { type: 'sound_gen'; soundGen: number }
  | { type: 'cmd_ack'; seq?: number; ok: boolean; error?: string; soundGen?: number }
  | { type: 'error'; message: string };

export const DEFAULT_SETTINGS: Readonly<GlamourSettings> = Object.freeze({
  enabled: true,
  hideNsfw: true,
  streamerSfwOnly: false,
  allowStrangerUploads: false,
  allowStrangerCustomSkins: false,
  allowStrangerCustomAudio: false,
  vanillaWhenPeerUnmodded: false,
  maxDownloadWaitMs: DEFAULT_MAP_LOAD_WAIT_MS,
  cacheCapMb: DEFAULT_CACHE_CAP_MB,
  perHeroShare: Object.freeze({}),
  perHeroPreferLocal: Object.freeze({}),
});

function isRecord(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function clampInt(value: unknown, min: number, max: number, fallback: number): number {
  const num = typeof value === 'number' ? value : typeof value === 'string' ? Number(value) : NaN;
  if (!Number.isFinite(num)) return fallback;
  const rounded = Math.round(num);
  if (rounded < min) return min;
  if (rounded > max) return max;
  return rounded;
}

export function normalizeHeroSlug(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  return raw.trim().toLowerCase().replace(/^hero_(?!\d+$)/, '');
}

function normalizeBoolMap(raw: unknown): Record<string, boolean> {
  const out: Record<string, boolean> = {};
  if (!isRecord(raw)) return out;
  for (const [k, v] of Object.entries(raw)) {
    const slug = normalizeHeroSlug(k);
    if (slug && typeof v === 'boolean') out[slug] = v;
  }
  return out;
}

export function normalizeSettings(raw: unknown): GlamourSettings {
  const src = isRecord(raw) ? raw : {};

  const streamerRaw =
    typeof src.streamerSfwOnly === 'boolean'
      ? src.streamerSfwOnly
      : typeof src.streamerModeSfwOnly === 'boolean'
        ? src.streamerModeSfwOnly
        : DEFAULT_SETTINGS.streamerSfwOnly;

  const vanillaFallbackRaw =
    typeof src.vanillaWhenPeerUnmodded === 'boolean'
      ? src.vanillaWhenPeerUnmodded
      : src.unmoddedPeerFallback === 'vanilla'
        ? true
        : src.unmoddedPeerFallback === 'keep_local'
          ? false
          : DEFAULT_SETTINGS.vanillaWhenPeerUnmodded;

  const waitSource =
    src.maxDownloadWaitMs !== undefined ? src.maxDownloadWaitMs : src.maxMapLoadWaitMs;

  const perHeroShare = normalizeBoolMap(src.perHeroShare);
  const perHeroPreferLocal = normalizeBoolMap(src.perHeroPreferLocal);

  if (isRecord(src.heroPrefs)) {
    for (const [k, v] of Object.entries(src.heroPrefs)) {
      const slug = normalizeHeroSlug(k);
      if (!slug || !isRecord(v)) continue;
      if (typeof v.shareEnabled === 'boolean' && !(slug in perHeroShare)) {
        perHeroShare[slug] = v.shareEnabled;
      }
      if (typeof v.preferLocal === 'boolean' && !(slug in perHeroPreferLocal)) {
        perHeroPreferLocal[slug] = v.preferLocal;
      }
    }
  }

  const rawLegacyUploads =
    typeof src.allowStrangerUploads === 'boolean' ? src.allowStrangerUploads : undefined;
  const rawCustomSkins =
    typeof src.allowStrangerCustomSkins === 'boolean'
      ? src.allowStrangerCustomSkins
      : typeof src.allow_stranger_custom_skins === 'boolean'
        ? src.allow_stranger_custom_skins
        : undefined;
  const rawCustomAudio =
    typeof src.allowStrangerCustomAudio === 'boolean'
      ? src.allowStrangerCustomAudio
      : typeof src.allow_stranger_custom_audio === 'boolean'
        ? src.allow_stranger_custom_audio
        : undefined;

  const allowStrangerCustomSkins =
    rawCustomSkins ?? rawLegacyUploads ?? DEFAULT_SETTINGS.allowStrangerCustomSkins;
  const allowStrangerCustomAudio =
    rawCustomAudio ?? rawLegacyUploads ?? DEFAULT_SETTINGS.allowStrangerCustomAudio;
  const allowStrangerUploads =
    rawCustomSkins !== undefined || rawCustomAudio !== undefined
      ? allowStrangerCustomSkins && allowStrangerCustomAudio
      : (rawLegacyUploads ?? DEFAULT_SETTINGS.allowStrangerUploads);

  const out: GlamourSettings = {
    enabled: typeof src.enabled === 'boolean' ? src.enabled : DEFAULT_SETTINGS.enabled,
    hideNsfw: typeof src.hideNsfw === 'boolean' ? src.hideNsfw : DEFAULT_SETTINGS.hideNsfw,
    streamerSfwOnly: streamerRaw,
    allowStrangerUploads,
    allowStrangerCustomSkins,
    allowStrangerCustomAudio,
    vanillaWhenPeerUnmodded: vanillaFallbackRaw,
    maxDownloadWaitMs: clampInt(
      waitSource,
      MIN_MAP_LOAD_WAIT_MS,
      MAX_MAP_LOAD_WAIT_MS,
      DEFAULT_MAP_LOAD_WAIT_MS,
    ),
    cacheCapMb: clampInt(
      src.cacheCapMb,
      MIN_CACHE_CAP_MB,
      MAX_CACHE_CAP_MB,
      DEFAULT_CACHE_CAP_MB,
    ),
    perHeroShare,
    perHeroPreferLocal,
  };

  const blocked = src.quarantinedHashes ?? src.quarantined_hashes;
  if (Array.isArray(blocked)) {
    out.quarantinedHashes = blocked
      .filter((h): h is string => typeof h === 'string' && /^[a-f0-9]{64}$/i.test(h))
      .map((h) => h.toLowerCase());
  }
  const rawTrustedNames = src.trustedPeerNames ?? src.trusted_peer_names;
  if (isRecord(rawTrustedNames)) {
    const trustedPeerNames: Record<string, string> = {};
    for (const [k, v] of Object.entries(rawTrustedNames)) {
      const id = k.trim();
      if (id && typeof v === 'string' && v.trim()) {
        trustedPeerNames[id] = v.trim();
      }
    }
    out.trustedPeerNames = trustedPeerNames;
  }

  return out;
}

function normalizeInstalledMod(raw: unknown): InstalledModInfo | null {
  if (!isRecord(raw)) return null;
  const id = typeof raw.id === 'string' ? raw.id.trim() : '';
  const name = typeof raw.name === 'string' ? raw.name.trim() : '';
  if (!id || !name) return null;
  const safetyOk = typeof raw.safetyOk === 'boolean' ? raw.safetyOk : true;
  const skinRaw = raw.skinSafetyOk ?? raw.skin_safety_ok;
  const audioRaw = raw.audioSafetyOk ?? raw.audio_safety_ok;
  const localOnlyRaw = raw.localOnly ?? raw.local_only;
  const reasonRaw = raw.safetyReason ?? raw.safety_reason;
  const skinSafetyOk = typeof skinRaw === 'boolean' ? skinRaw : safetyOk;
  const audioSafetyOk = typeof audioRaw === 'boolean' ? audioRaw : safetyOk;
  const corrupt =
    typeof raw.corrupt === 'boolean'
      ? raw.corrupt
      : typeof localOnlyRaw === 'boolean'
        ? !localOnlyRaw && !safetyOk
        : !safetyOk;
  const localOnly =
    typeof localOnlyRaw === 'boolean'
      ? localOnlyRaw
      : !corrupt && (!skinSafetyOk || !audioSafetyOk || !safetyOk);
  const mod: InstalledModInfo = {
    id,
    name,
    hasVisuals: Boolean(raw.hasVisuals),
    hasAudio: Boolean(raw.hasAudio),
    safetyOk,
    skinSafetyOk,
    audioSafetyOk,
    localOnly,
    corrupt,
    nsfw: Boolean(raw.nsfw),
  };
  if (typeof reasonRaw === 'string' && reasonRaw.trim()) {
    mod.safetyReason = reasonRaw.trim();
  }
  const sizeRaw = raw.sliceByteSize ?? raw.slice_byte_size;
  if (typeof sizeRaw === 'number' && Number.isFinite(sizeRaw) && sizeRaw >= 0) {
    mod.sliceByteSize = Math.floor(sizeRaw);
  }
  if (typeof raw.sliceSha256 === 'string' && raw.sliceSha256.trim()) {
    mod.sliceSha256 = raw.sliceSha256.trim();
  }
  if (typeof raw.sourceKind === 'string' && raw.sourceKind.trim()) {
    mod.sourceKind = raw.sourceKind.trim();
  }
  if (typeof raw.packId === 'string' && raw.packId.trim()) {
    mod.packId = raw.packId.trim();
  }
  if (typeof raw.packHeroCount === 'number' && Number.isInteger(raw.packHeroCount) && raw.packHeroCount > 0) {
    mod.packHeroCount = raw.packHeroCount;
  }
  return mod;
}

function normalizeGlobalPack(raw: unknown): GlobalPackState | null {
  if (!isRecord(raw)) return null;
  const packId = typeof raw.packId === 'string' ? raw.packId.trim() : '';
  const name = typeof raw.name === 'string' ? raw.name.trim() : '';
  if (!packId || !name) return null;
  const heroCount = clampInt(raw.heroCount, 0, 512, 0);
  if (heroCount < 2) return null;
  const rawVisualCount = raw.visualHeroCount ?? raw.visual_hero_count;
  const rawAudioCount = raw.audioHeroCount ?? raw.audio_hero_count;
  const pack: GlobalPackState = {
    packId,
    name,
    heroCount,
    activeHeroCount: clampInt(raw.activeHeroCount, 0, heroCount, 0),
    activeSkinCount: clampInt(raw.activeSkinCount, 0, heroCount, 0),
    activeAudioCount: clampInt(raw.activeAudioCount, 0, heroCount, 0),
    hasVisuals: Boolean(raw.hasVisuals),
    hasAudio: Boolean(raw.hasAudio),
    safetyOk: typeof raw.safetyOk === 'boolean' ? raw.safetyOk : true,
    unsafeHeroCount: clampInt(raw.unsafeHeroCount, 0, heroCount, 0),
    nsfw: Boolean(raw.nsfw),
    sourceKind: typeof raw.sourceKind === 'string' && raw.sourceKind.trim() ? raw.sourceKind.trim() : 'addons',
  };
  if (typeof raw.globalAudioActive === 'boolean') pack.globalAudioActive = raw.globalAudioActive;
  if (rawVisualCount !== undefined && rawVisualCount !== null) {
    pack.visualHeroCount = clampInt(rawVisualCount, 0, heroCount, heroCount);
  }
  if (rawAudioCount !== undefined && rawAudioCount !== null) {
    pack.audioHeroCount = clampInt(rawAudioCount, 0, heroCount, heroCount);
  }
  return pack;
}

function normalizeLocalHero(raw: unknown, settings: GlamourSettings): LocalHeroState | null {
  if (!isRecord(raw)) return null;
  const slug = normalizeHeroSlug(raw.slug);
  if (!slug) return null;
  const displayName =
    typeof raw.displayName === 'string' && raw.displayName.trim()
      ? raw.displayName.trim()
      : slug.charAt(0).toUpperCase() + slug.slice(1);

  const installedMods: InstalledModInfo[] = [];
  if (Array.isArray(raw.installedMods)) {
    for (const item of raw.installedMods) {
      const m = normalizeInstalledMod(item);
      if (m) installedMods.push(m);
    }
  }

  const shareEnabled =
    typeof raw.shareEnabled === 'boolean'
      ? raw.shareEnabled
      : slug in settings.perHeroShare
        ? settings.perHeroShare[slug]
        : true;
  const preferLocal =
    typeof raw.preferLocal === 'boolean'
      ? raw.preferLocal
      : slug in settings.perHeroPreferLocal
        ? settings.perHeroPreferLocal[slug]
        : false;

  const legacyActive =
    typeof raw.activeModId === 'string' && raw.activeModId.trim() ? raw.activeModId.trim() : null;
  const legacyMod = legacyActive ? installedMods.find((m) => m.id === legacyActive) ?? null : null;

  const activeSkinModId =
    'activeSkinModId' in raw
      ? typeof raw.activeSkinModId === 'string' && raw.activeSkinModId.trim()
        ? raw.activeSkinModId.trim()
        : null
      : legacyMod && legacyMod.hasVisuals
        ? legacyMod.id
        : null;
  const activeAudioModId =
    'activeAudioModId' in raw
      ? typeof raw.activeAudioModId === 'string' && raw.activeAudioModId.trim()
        ? raw.activeAudioModId.trim()
        : null
      : legacyMod && legacyMod.hasAudio
        ? legacyMod.id
        : null;

  const hero: LocalHeroState = {
    slug,
    displayName,
    installedMods,
    activeModId: legacyActive ?? activeSkinModId ?? activeAudioModId,
    activeSkinModId,
    activeAudioModId,
    shareEnabled,
    preferLocal,
  };
  if (typeof raw.heroId === 'number' && Number.isInteger(raw.heroId) && raw.heroId > 0) {
    hero.heroId = raw.heroId;
  }
  if (typeof raw.portraitImage === 'string' && raw.portraitImage.trim()) {
    hero.portraitImage = raw.portraitImage.trim();
  }
  return hero;
}

function normalizeMatchPeer(raw: unknown): MatchPeerState | null {
  if (!isRecord(raw)) return null;
  const peerId = typeof raw.peerId === 'string' ? raw.peerId.trim() : '';
  const heroSlug = normalizeHeroSlug(raw.heroSlug);
  if (!peerId) return null;
  const status: PeerModStatus =
    typeof raw.status === 'string' && VALID_PEER_STATUSES.has(raw.status)
      ? (raw.status as PeerModStatus)
      : 'Vanilla fallback';
  const rawSource = raw.source;
  const rawHasVisuals = raw.hasVisuals ?? raw.has_visuals;
  const rawHasAudio = raw.hasAudio ?? raw.has_audio;
  const rawByteSize = raw.byteSize ?? raw.byte_size;
  const rawReportCount = raw.reportCount ?? raw.report_count;
  const rawAudioPending = raw.audioPendingApproval ?? raw.audio_pending_approval;
  const rawAudioStatus = raw.audioStatus ?? raw.audio_status;
  const rawAudioLayerHash = raw.audioLayerHash ?? raw.audio_layer_hash;
  const rawAudioLayerName = raw.audioLayerName ?? raw.audio_layer_name;
  const rawAudioLayerBytes = raw.audioLayerBytes ?? raw.audio_layer_bytes;

  const peer: MatchPeerState = {
    peerId,
    heroSlug,
    playerName:
      typeof raw.playerName === 'string' && raw.playerName.trim()
        ? raw.playerName.trim()
        : peerId,
    modName: typeof raw.modName === 'string' && raw.modName.trim() ? raw.modName.trim() : null,
    status,
    hidden: Boolean(raw.hidden),
    muted: Boolean(raw.muted),
    trusted: Boolean(raw.trusted),
    nsfw: Boolean(raw.nsfw),
    missedWindow: Boolean(raw.missedWindow),
    source: typeof rawSource === 'string' && rawSource.trim() ? rawSource.trim() : 'r2',
    hasVisuals: typeof rawHasVisuals === 'boolean' ? rawHasVisuals : true,
    hasAudio: typeof rawHasAudio === 'boolean' ? rawHasAudio : false,
    byteSize:
      typeof rawByteSize === 'number' && Number.isFinite(rawByteSize) && rawByteSize >= 0
        ? Math.floor(rawByteSize)
        : 0,
    reportCount:
      typeof rawReportCount === 'number' && Number.isFinite(rawReportCount) && rawReportCount >= 0
        ? Math.floor(rawReportCount)
        : 0,
    audioPendingApproval: typeof rawAudioPending === 'boolean' ? rawAudioPending : false,
    audioStatus: typeof rawAudioStatus === 'string' ? rawAudioStatus : null,
    audioLayerHash: typeof rawAudioLayerHash === 'string' ? rawAudioLayerHash : null,
    audioLayerName:
      typeof rawAudioLayerName === 'string' && rawAudioLayerName.trim()
        ? rawAudioLayerName.trim()
        : null,
    audioLayerBytes:
      typeof rawAudioLayerBytes === 'number' &&
      Number.isFinite(rawAudioLayerBytes) &&
      rawAudioLayerBytes >= 0
        ? Math.floor(rawAudioLayerBytes)
        : null,
  };
  if (typeof raw.sliceSha256 === 'string' && raw.sliceSha256.trim()) {
    peer.sliceSha256 = raw.sliceSha256.trim();
  } else if (raw.sliceSha256 === null) {
    peer.sliceSha256 = null;
  }
  const rawGbId = raw.gbModId ?? raw.gb_mod_id;
  if (typeof rawGbId === 'number' && Number.isInteger(rawGbId) && rawGbId > 0) {
    peer.gbModId = rawGbId;
  } else if (rawGbId === null) {
    peer.gbModId = null;
  }
  return peer;
}

function normalizeSyncProgress(raw: unknown): SyncProgressState | null {
  if (!isRecord(raw)) return null;
  const active = Boolean(raw.active);
  const total = clampInt(raw.total, 0, 1000000, 0);
  const completed = clampInt(raw.completed, 0, total > 0 ? total : 1000000, 0);
  const label = typeof raw.label === 'string' && raw.label.trim() ? raw.label.trim() : null;
  return { active, completed, total, label };
}

export function createOfflineSnapshot(settings?: Partial<GlamourSettings>): StateSnapshot {
  return {
    type: 'state_snapshot',
    connected: false,
    soundGen: 0,
    audioRestartPending: false,
    settings: normalizeSettings(settings),
    localHeroes: [],
    globalPacks: [],
    matchState: {
      inMatch: false,
      matchId: null,
      localHeroSlug: null,
      currentMap: null,
      canQuickReloadSkin: false,
      pendingSkinReload: false,
      peers: [],
    },
  };
}

export function normalizeStateSnapshot(raw: unknown): StateSnapshot {
  if (!isRecord(raw)) return createOfflineSnapshot();
  // Unwrap `{ type: "state_snapshot", data: { ... } }` emitted by glamour-agent WS.
  const src = isRecord(raw.data) ? raw.data : raw;
  const settings = normalizeSettings(src.settings);
  const localHeroes: LocalHeroState[] = [];
  if (Array.isArray(src.localHeroes)) {
    for (const item of src.localHeroes) {
      const h = normalizeLocalHero(item, settings);
      if (h) localHeroes.push(h);
    }
  }

  const globalPacks: GlobalPackState[] = [];
  if (Array.isArray(src.globalPacks)) {
    for (const item of src.globalPacks) {
      const p = normalizeGlobalPack(item);
      if (p) globalPacks.push(p);
    }
  }

  const msRaw = isRecord(src.matchState) ? src.matchState : {};
  const peers: MatchPeerState[] = [];
  if (Array.isArray(msRaw.peers)) {
    for (const p of msRaw.peers) {
      const normalized = normalizeMatchPeer(p);
      if (normalized) peers.push(normalized);
    }
  }

  const heroIdMap: Record<string, string> = {};
  if (isRecord(src.heroIdMap)) {
    for (const [k, v] of Object.entries(src.heroIdMap)) {
      const slug = normalizeHeroSlug(v);
      if (/^\d+$/.test(k) && slug) heroIdMap[k] = slug;
    }
  }
  for (const h of localHeroes) {
    if (h.heroId) heroIdMap[String(h.heroId)] = h.slug;
  }

  const rawMountMode = src.mountMode ?? src.mount_mode;
  const rawSyncProgress = src.syncProgress ?? src.sync_progress;
  const snap: StateSnapshot = {
    type: 'state_snapshot',
    connected: typeof src.connected === 'boolean' ? src.connected : true,
    soundGen: clampInt(src.soundGen, SOUND_GEN_MIN, 999999, 0),
    mountMode: typeof rawMountMode === 'string' && rawMountMode.trim() ? rawMountMode.trim() : null,
    audioRestartPending: (src.audioRestartPending ?? src.audio_restart_pending) === true,
    syncProgress: normalizeSyncProgress(rawSyncProgress),
    settings,
    localHeroes,
    globalPacks,
    matchState: {
      inMatch: Boolean(msRaw.inMatch),
      matchId: typeof msRaw.matchId === 'string' && msRaw.matchId.trim() ? msRaw.matchId.trim() : null,
      localHeroSlug: normalizeHeroSlug(msRaw.localHeroSlug) || null,
      currentMap:
        typeof msRaw.currentMap === 'string' && msRaw.currentMap.trim()
          ? msRaw.currentMap.trim()
          : null,
      canQuickReloadSkin: Boolean(msRaw.canQuickReloadSkin),
      pendingSkinReload: Boolean(msRaw.pendingSkinReload),
      peers,
    },
  };
  if (typeof src.deviceId === 'string' && src.deviceId.trim()) {
    snap.deviceId = src.deviceId.trim();
  }
  if (Object.keys(heroIdMap).length > 0) {
    snap.heroIdMap = heroIdMap;
  }
  return snap;
}

export function parseAgentMessage(raw: string | unknown): AgentToUiMessage | null {
  let obj: unknown = raw;
  if (typeof raw === 'string') {
    if (!raw.trim()) return null;
    try {
      obj = JSON.parse(raw);
    } catch {
      return null;
    }
  }
  if (!isRecord(obj)) return null;

  if (obj.type === 'state_snapshot') {
    return normalizeStateSnapshot(obj);
  }
  if (obj.type === 'sound_gen') {
    const gen = clampInt(obj.soundGen, SOUND_GEN_MIN, 999999, -1);
    if (gen < 0) return null;
    return { type: 'sound_gen', soundGen: gen };
  }
  if (obj.type === 'cmd_ack') {
    const ack: { type: 'cmd_ack'; seq?: number; ok: boolean; error?: string; soundGen?: number } = {
      type: 'cmd_ack',
      ok: Boolean(obj.ok),
    };
    if (typeof obj.seq === 'number' && Number.isFinite(obj.seq)) ack.seq = obj.seq;
    if (typeof obj.error === 'string' && obj.error) ack.error = obj.error;
    if (typeof obj.soundGen === 'number' && Number.isInteger(obj.soundGen) && obj.soundGen >= 0) {
      ack.soundGen = obj.soundGen;
    }
    return ack;
  }
  if (obj.type === 'error') {
    return {
      type: 'error',
      message: typeof obj.message === 'string' ? obj.message : 'Agent error',
    };
  }
  // Allow untagged state_snapshot payloads from HTTP GET /api/state or POST /api/cmd.
  if ('localHeroes' in obj || 'matchState' in obj || 'settings' in obj) {
    return normalizeStateSnapshot(obj);
  }
  return null;
}

export function sanitizeSettingsPatch(patch: Partial<GlamourSettings>): Partial<GlamourSettings> {
  const out: Partial<GlamourSettings> = {};
  if (typeof patch.enabled === 'boolean') out.enabled = patch.enabled;
  if (typeof patch.hideNsfw === 'boolean') out.hideNsfw = patch.hideNsfw;
  if (typeof patch.streamerSfwOnly === 'boolean') {
    out.streamerSfwOnly = patch.streamerSfwOnly;
  }
  if (typeof patch.allowStrangerUploads === 'boolean') {
    out.allowStrangerUploads = patch.allowStrangerUploads;
  }
  if (typeof patch.allowStrangerCustomSkins === 'boolean') {
    out.allowStrangerCustomSkins = patch.allowStrangerCustomSkins;
  }
  if (typeof patch.allowStrangerCustomAudio === 'boolean') {
    out.allowStrangerCustomAudio = patch.allowStrangerCustomAudio;
  }
  if (typeof patch.vanillaWhenPeerUnmodded === 'boolean') {
    out.vanillaWhenPeerUnmodded = patch.vanillaWhenPeerUnmodded;
  }
  if (typeof patch.maxDownloadWaitMs === 'number' && Number.isFinite(patch.maxDownloadWaitMs)) {
    out.maxDownloadWaitMs = clampInt(
      patch.maxDownloadWaitMs,
      MIN_MAP_LOAD_WAIT_MS,
      MAX_MAP_LOAD_WAIT_MS,
      DEFAULT_MAP_LOAD_WAIT_MS,
    );
  }
  if (typeof patch.cacheCapMb === 'number' && Number.isFinite(patch.cacheCapMb)) {
    out.cacheCapMb = clampInt(
      patch.cacheCapMb,
      MIN_CACHE_CAP_MB,
      MAX_CACHE_CAP_MB,
      DEFAULT_CACHE_CAP_MB,
    );
  }
  if (patch.perHeroShare && isRecord(patch.perHeroShare)) {
    const clean = normalizeBoolMap(patch.perHeroShare);
    if (Object.keys(clean).length > 0) out.perHeroShare = clean;
  }
  if (patch.perHeroPreferLocal && isRecord(patch.perHeroPreferLocal)) {
    const clean = normalizeBoolMap(patch.perHeroPreferLocal);
    if (Object.keys(clean).length > 0) out.perHeroPreferLocal = clean;
  }
  return out;
}

export function validateCommand(cmd: AgentCommand): AgentCommand {
  switch (cmd.cmd) {
    case 'select_local_mod': {
      const heroSlug = normalizeHeroSlug(cmd.heroSlug);
      if (!heroSlug) throw new Error('select_local_mod requires a non-empty heroSlug');
      const modId = cmd.modId === null ? null : String(cmd.modId).trim();
      const out: { cmd: 'select_local_mod'; heroSlug: string; modId: string | null; slot?: ModSlot } =
        { cmd: 'select_local_mod', heroSlug, modId: modId || null };
      if (cmd.slot === 'skin' || cmd.slot === 'audio' || cmd.slot === 'both') {
        out.slot = cmd.slot;
      }
      return out;
    }
    case 'select_global_pack': {
      const packId = String(cmd.packId || '').trim();
      if (!packId) throw new Error('select_global_pack requires a non-empty packId');
      const out: {
        cmd: 'select_global_pack';
        packId: string;
        enabled: boolean;
        slot?: ModSlot;
        overrideCustom?: boolean;
      } = {
        cmd: 'select_global_pack',
        packId,
        enabled: Boolean(cmd.enabled),
      };
      if (cmd.slot === 'skin' || cmd.slot === 'audio' || cmd.slot === 'both') {
        out.slot = cmd.slot;
      }
      if (cmd.overrideCustom === true) {
        out.overrideCustom = true;
      }
      return out;
    }
    case 'set_peer_override': {
      const peerId = String(cmd.peerId || '').trim();
      if (!peerId) throw new Error('set_peer_override requires a non-empty peerId');
      const out: {
        cmd: 'set_peer_override';
        peerId: string;
        hidden?: boolean;
        muted?: boolean;
        trusted?: boolean;
      } = {
        cmd: 'set_peer_override',
        peerId,
      };
      if (typeof cmd.hidden === 'boolean') out.hidden = cmd.hidden;
      if (typeof cmd.muted === 'boolean') out.muted = cmd.muted;
      if (typeof cmd.trusted === 'boolean') out.trusted = cmd.trusted;
      return out;
    }
    case 'unquarantine_hash': {
      const hash = cmd.hash.trim().toLowerCase();
      if (!/^[a-f0-9]{64}$/.test(hash)) throw new Error('Invalid mod hash');
      return { cmd: 'unquarantine_hash', hash };
    }
    case 'flag_mod': {
      const sliceSha256 = String(cmd.sliceSha256 || '').trim().toLowerCase();
      if (!sliceSha256) throw new Error('flag_mod requires a non-empty sliceSha256');
      if (!VALID_FLAG_REASONS.has(cmd.reason)) {
        throw new Error(`Invalid flag_mod reason: ${String(cmd.reason)}`);
      }
      const out: { cmd: 'flag_mod'; sliceSha256: string; reason: FlagReason; gbModId?: number } = {
        cmd: 'flag_mod',
        sliceSha256,
        reason: cmd.reason,
      };
      if (typeof cmd.gbModId === 'number' && Number.isInteger(cmd.gbModId) && cmd.gbModId > 0) {
        out.gbModId = cmd.gbModId;
      }
      return out;
    }
    case 'update_settings': {
      return { cmd: 'update_settings', patch: sanitizeSettingsPatch(cmd.patch || {}) };
    }
    case 'report_roster': {
      const players: RosterPlayerReport[] = [];
      for (const p of cmd.players || []) {
        const heroSlug = normalizeHeroSlug(p.heroSlug);
        if (!heroSlug) continue;
        const entry: RosterPlayerReport = {
          heroSlug,
          playerName: String(p.playerName || '').trim(),
          isLocal: Boolean(p.isLocal),
          team: p.team === 'enemy' ? 'enemy' : 'ally',
        };
        if (typeof p.heroId === 'number' && Number.isInteger(p.heroId) && p.heroId > 0) {
          entry.heroId = p.heroId;
        }
        players.push(entry);
      }
      return {
        cmd: 'report_roster',
        localHeroSlug: cmd.localHeroSlug ? normalizeHeroSlug(cmd.localHeroSlug) || null : null,
        players,
      };
    }
    case 'rescan_library':
      return { cmd: 'rescan_library' };
    case 'request_state':
      return { cmd: 'request_state' };
  }
}

export function serializeCommand(cmd: AgentCommand): string {
  return JSON.stringify(validateCommand(cmd));
}
