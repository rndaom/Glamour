import { invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import type { MockGlamourStore, PreviewScenario } from './mockData';

export type { PreviewScenario };

let mockModulePromise: Promise<typeof import('./mockData')> | null = null;

async function loadMockStore(): Promise<MockGlamourStore> {
  if (!mockModulePromise) {
    mockModulePromise = import('./mockData');
  }
  const mod = await mockModulePromise;
  return mod.getMockStore();
}

// ---------------------------------------------------------------------------
// Core Runtime & App Info Types (schema-locked to src-tauri & glamour-desktop-core)
// ---------------------------------------------------------------------------

export interface AppInfo {
  name: string;
  version: string;
  platform: 'linux' | 'windows' | 'macos' | string;
  arch: string;
  repoUrl: string;
  signpathPolicyUrl: string;
  configDir: string;
  cacheDir: string;
  runtimePrefix: string;
  runtimeStateDir: string;
  agentLogPath: string;
  citadelDir: string | null;
  softwareRenderer?: boolean;
  deviceId?: string | null;
}

export type RuntimeState =
  | 'in_match'
  | 'in_hideout'
  | 'running'
  | 'ready'
  | 'setup_needed';

export type PeerSyncStatus =
  | 'Loaded'
  | 'Downloading'
  | 'Vanilla fallback'
  | 'Blocked: NSFW'
  | 'Blocked: Safety'
  | 'Blocked: Unverified Upload'
  | 'Hidden'
  | string;

export interface LivePeerEntry {
  peerId: string;
  heroSlug: string;
  playerName: string;
  modName: string;
  sliceSha256: string;
  status: PeerSyncStatus;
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

export interface SyncProgress {
  active: boolean;
  completed: number;
  total: number;
  label?: string | null;
}

export interface LiveRuntimeStatus {
  state: RuntimeState;
  agentRunning: boolean;
  agentPid: number | null;
  agentVersion: string | null;
  mountMode: string | null;
  audioRestartPending?: boolean;
  bridgePort: number | null;
  steamConfigured: boolean;
  deadlockFound: boolean;
  serverUrl: string;
  activeMatchId: string | null;
  currentMap: string | null;
  localHeroSlug: string | null;
  activePeers: LivePeerEntry[];
  syncProgress: SyncProgress | null;
  updatedAtEpochS: number;
}

// ---------------------------------------------------------------------------
// Steam Discovery, One-Click Setup & Uninstall Types
// ---------------------------------------------------------------------------

export interface SteamAccountInfo {
  accountId: string;
  steamId64: string | null;
  personaName: string;
  accountName: string | null;
  mostRecent: boolean;
  localconfigPath: string;
  currentLaunchOptions: string;
  glamourConfigured: boolean;
  launcherNeedsUpdate?: boolean;
}

export interface SteamDiscovery {
  steamRoot: string | null;
  steamRunning: boolean;
  deadlockCitadelDir: string | null;
  accounts: SteamAccountInfo[];
  expectedLauncherPath: string;
  recommendedLaunchOptions: string;
}

export interface SetupSteamRequest {
  accountIds: string[];
  autoRestartSteam: boolean;
  citadelDir?: string;
  configDir?: string;
}

export type SetupStatus =
  | 'installed'
  | 'steam_running'
  | 'steam_not_found'
  | 'error';

export interface SetupResult {
  status: SetupStatus;
  message: string;
  configuredAccounts: string[];
  backupPaths: string[];
  manualLaunchOptions: string;
  steamRestarted: boolean;
  filesCopied: number;
}

export interface UninstallRequest {
  accountIds: string[];
  autoRestartSteam: boolean;
  removeRuntimeFiles: boolean;
  purgeUserData: boolean;
}

export type UninstallStatus = 'uninstalled' | 'steam_running' | 'error';

export interface UninstallResult {
  status: UninstallStatus;
  message: string;
  restoredAccounts: string[];
  removedPaths: string[];
  gameinfoCleaned: boolean;
  prefixRemoved: boolean;
  userDataPurged: boolean;
  steamRestarted: boolean;
}

// ---------------------------------------------------------------------------
// Wardrobe, Mods & Settings Types (matching glamour_desktop_core::mod_overview)
// ---------------------------------------------------------------------------

export type ModSlot = 'skin' | 'audio' | 'both';
export type ModSourceKind = 'addons' | 'library' | string;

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
  serverUrl: string;
  perHeroShare: Record<string, boolean>;
  perHeroPreferLocal: Record<string, boolean>;
  localSelectedMod: Record<string, string | null>;
  localSelectedSkin: Record<string, string | null>;
  localSelectedAudio: Record<string, string | null>;
  hiddenPeers: string[];
  mutedPeers: string[];
  trustedPeers: string[];
  trustedPeerNames?: Record<string, string>;
  quarantinedHashes: string[];
}

export interface GlamourSettingsPatch {
  enabled?: boolean;
  hideNsfw?: boolean;
  streamerSfwOnly?: boolean;
  allowStrangerUploads?: boolean;
  allowStrangerCustomSkins?: boolean;
  allowStrangerCustomAudio?: boolean;
  vanillaWhenPeerUnmodded?: boolean;
  maxDownloadWaitMs?: number;
  cacheCapMb?: number;
  serverUrl?: string;
  perHeroShare?: Record<string, boolean>;
  perHeroPreferLocal?: Record<string, boolean>;
}

export interface PeerOverrideRequest {
  hidden?: boolean;
  muted?: boolean;
  trusted?: boolean;
}

export interface ModSlotCard {
  id: string;
  name: string;
  sliceSha256: string;
  sliceByteSize: number;
  hasVisuals: boolean;
  hasAudio: boolean;
  safetyOk: boolean;
  skinSafetyOk: boolean;
  audioSafetyOk: boolean;
  localOnly: boolean;
  corrupt: boolean;
  safetyReason?: string | null;
  nsfw: boolean;
  sourceKind: ModSourceKind;
  sourceFile: string;
  packId?: string | null;
  packHeroCount: number;
}

export interface HeroWardrobeEntry {
  slug: string;
  displayName: string;
  hasMods: boolean;
  activeSkinId: string | null;
  activeAudioId: string | null;
  shareMine: boolean;
  seeOthers: boolean;
  skins: ModSlotCard[];
  audios: ModSlotCard[];
  portraitPath: string | null;
}

export interface GlobalPackCard {
  packId: string;
  name: string;
  heroCount: number;
  visualHeroCount: number;
  audioHeroCount: number;
  activeHeroCount: number;
  activeSkinCount: number;
  activeAudioCount: number;
  globalAudioActive?: boolean;
  hasVisuals: boolean;
  hasAudio: boolean;
  safetyOk: boolean;
  unsafeHeroCount: number;
  nsfw: boolean;
  sourceKind: ModSourceKind;
}

export interface WardrobeStats {
  totalMods: number;
  moddedHeroes: number;
  addonsCount: number;
  libraryCount: number;
  cacheBytes: number;
  cacheCapBytes: number;
  quarantinedCount: number;
  trustedPeersCount: number;
}

export interface WardrobeOverview {
  heroes: HeroWardrobeEntry[];
  globalPacks: GlobalPackCard[];
  settings: GlamourSettings;
  stats: WardrobeStats;
}

// Convenient semantic aliases
export type WardrobeModEntry = ModSlotCard;
export type WardrobeHeroEntry = HeroWardrobeEntry;
export type GlobalPackEntry = GlobalPackCard;

export interface ImportVpkResult {
  importedPath: string;
  fileName: string;
  byteSize: number;
  renamed: boolean;
  overview: WardrobeOverview;
}

export interface ClearPeerCacheResult {
  removedFiles: number;
  freedBytes: number;
  stats: WardrobeStats;
}

// ---------------------------------------------------------------------------
// Diagnostics, Remediation, Updates & Utility Types
// ---------------------------------------------------------------------------

export type HealthCheckStatus = 'pass' | 'warn' | 'fail';

export type HealthFixActionId =
  | 'setup_steam'
  | 'sync_bundle'
  | 'repair_gameinfo'
  | 'clear_quarantine'
  | string;

export interface HealthCheckItem {
  id: string;
  name: string;
  status: HealthCheckStatus;
  summary: string;
  detail?: string | null;
  hint?: string | null;
  fixAction?: HealthFixActionId | null;
}

export interface HealthSummaryCounts {
  pass: number;
  warn: number;
  fail: number;
  total: number;
}

export interface HealthCheckReport {
  ok: boolean;
  appVersion: string;
  platform: string;
  generatedAtEpochS: number;
  summary: HealthSummaryCounts;
  checks: HealthCheckItem[];
  redactedText: string;
}

export interface HealthRemediationResult {
  actionId: string;
  ok: boolean;
  needsSteamRestart: boolean;
  message: string;
  report: HealthCheckReport;
}

export interface ReleaseAsset {
  name: string;
  downloadUrl: string;
  sizeBytes: number;
  contentType: string | null;
}

export interface UpdateCheckResult {
  currentVersion: string;
  latestVersion: string;
  updateAvailable: boolean;
  releaseName: string;
  releaseUrl: string;
  releaseNotes: string;
  publishedAt: string | null;
  recommendedAsset: ReleaseAsset | null;
  allAssets: ReleaseAsset[];
  checksumsUrl: string | null;
  checkedAtEpochS: number;
}

export type OpenFolderTarget =
  | 'library'
  | 'addons'
  | 'logs'
  | 'config'
  | 'install';

export interface LocalDeadlockFont {
  family: string;
  weight: string;
  style: string;
  mime: string;
  dataBase64: string;
}

// ---------------------------------------------------------------------------
// Runtime Detection Helper
// ---------------------------------------------------------------------------

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

// ---------------------------------------------------------------------------
// Typed IPC Bridge (Tauri v2 invoke with seamless Preview Mock fallback)
// ---------------------------------------------------------------------------

export async function getAppInfo(): Promise<AppInfo> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).getAppInfo();
  }
  return invoke<AppInfo>('get_app_info');
}

export async function getLiveStatus(): Promise<LiveRuntimeStatus> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).getLiveStatus();
  }
  return invoke<LiveRuntimeStatus>('get_live_status');
}

export async function getSteamDiscovery(): Promise<SteamDiscovery> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).getSteamDiscovery();
  }
  return invoke<SteamDiscovery>('get_steam_discovery');
}

export async function setupSteamOneClick(
  req: SetupSteamRequest,
): Promise<SetupResult> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).setupSteamOneClick(req);
  }
  return invoke<SetupResult>('setup_steam_one_click', { req });
}

export async function uninstallOneClick(
  req: UninstallRequest,
): Promise<UninstallResult> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).uninstallOneClick(req);
  }
  return invoke<UninstallResult>('uninstall_one_click', { req });
}

export async function launchDeadlock(): Promise<void> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).launchDeadlock();
  }
  return invoke<void>('launch_deadlock');
}

export async function getWardrobeOverview(
  forceRescan = false,
): Promise<WardrobeOverview> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).getWardrobeOverview(forceRescan);
  }
  return invoke<WardrobeOverview>('get_wardrobe_overview', { forceRescan });
}

export async function getHeroPortraitDataUrl(
  heroSlug: string,
): Promise<string | null> {
  if (!isTauriRuntime()) {
    if (typeof window !== 'undefined') {
      const localUrl = (
        window as unknown as {
          __GLAMOUR_LOCAL_PORTRAITS__?: Record<string, string>;
        }
      ).__GLAMOUR_LOCAL_PORTRAITS__?.[heroSlug];
      if (localUrl) {
        return localUrl;
      }
    }
    return (await loadMockStore()).getHeroPortraitDataUrl(heroSlug);
  }
  return invoke<string | null>('get_hero_portrait_data_url', { heroSlug });
}

export async function selectHeroSlot(
  heroSlug: string,
  slot: ModSlot,
  modId: string | null,
): Promise<WardrobeOverview> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).selectHeroSlot(heroSlug, slot, modId);
  }
  return invoke<WardrobeOverview>('select_hero_slot', {
    heroSlug,
    slot,
    modId,
  });
}

export async function selectGlobalPack(
  packId: string,
  enabled: boolean,
  slot?: ModSlot,
  overrideCustom = false,
): Promise<WardrobeOverview> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).selectGlobalPack(
      packId,
      enabled,
      slot,
      overrideCustom,
    );
  }
  return invoke<WardrobeOverview>('select_global_pack', {
    packId,
    enabled,
    slot,
    overrideCustom,
  });
}

export async function setHeroSharing(
  heroSlug: string,
  shareMine?: boolean,
  seeOthers?: boolean,
): Promise<WardrobeOverview> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).setHeroSharing(
      heroSlug,
      shareMine,
      seeOthers,
    );
  }
  return invoke<WardrobeOverview>('set_hero_sharing', {
    heroSlug,
    shareMine,
    seeOthers,
  });
}

export async function setPeerOverride(
  peerId: string,
  override: PeerOverrideRequest,
): Promise<GlamourSettings> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).setPeerOverride(peerId, override);
  }
  return invoke<GlamourSettings>('set_peer_override', {
    peerId,
    hidden: override.hidden,
    muted: override.muted,
    trusted: override.trusted,
  });
}

export async function updateSettings(
  patch: GlamourSettingsPatch,
): Promise<GlamourSettings> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).updateSettings(patch);
  }
  return invoke<GlamourSettings>('update_settings', { patch });
}

export async function importVpkFile(
  sourcePath: string,
): Promise<ImportVpkResult> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).importVpkFile(sourcePath);
  }
  return invoke<ImportVpkResult>('import_vpk_file', { sourcePath });
}

export async function pickAndImportVpk(): Promise<ImportVpkResult | null> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).importVpkFile(
      '/home/player/Downloads/pak91_lash_gilded_patron.vpk',
    );
  }
  const selected = await openDialog({
    title: 'Import Deadlock Mod (.vpk)',
    multiple: false,
    directory: false,
    filters: [
      {
        name: 'Valve Pak Archive',
        extensions: ['vpk'],
      },
    ],
  });
  if (!selected || Array.isArray(selected)) {
    return null;
  }
  return importVpkFile(selected);
}

export async function clearPeerCache(): Promise<ClearPeerCacheResult> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).clearPeerCache();
  }
  return invoke<ClearPeerCacheResult>('clear_peer_cache');
}

export async function unquarantineHash(hash: string, blocked: readonly string[]): Promise<GlamourSettings> {
  if (!/^[a-f0-9]{64}$/.test(hash) || !blocked.includes(hash)) {
    throw new Error('This mod is not blocked.');
  }
  if (!isTauriRuntime()) {
    return (await loadMockStore()).unquarantineHash(hash);
  }
  return invoke<GlamourSettings>('unquarantine_hash', { hash });
}

export async function addTrustedPeer(
  peerId: string,
  nickname?: string,
): Promise<GlamourSettings> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).addTrustedPeer(peerId, nickname);
  }
  return invoke<GlamourSettings>('add_trusted_peer', {
    peerId,
    nickname: nickname?.trim() || null,
  });
}

export async function removeTrustedPeer(
  peerId: string,
): Promise<GlamourSettings> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).removeTrustedPeer(peerId);
  }
  return invoke<GlamourSettings>('remove_trusted_peer', { peerId });
}

export async function runHealthCheck(
  checkNetwork = false,
): Promise<HealthCheckReport> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).runHealthCheck(checkNetwork);
  }
  return invoke<HealthCheckReport>('run_health_check', { checkNetwork });
}

export async function runHealthRemediation(
  actionId: string,
  autoRestartSteam = false,
  checkNetwork = true,
): Promise<HealthRemediationResult> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).runHealthRemediation(
      actionId,
      autoRestartSteam,
      checkNetwork,
    );
  }
  return invoke<HealthRemediationResult>('run_health_remediation', {
    actionId,
    autoRestartSteam,
    checkNetwork,
  });
}

export async function checkForUpdates(): Promise<UpdateCheckResult> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).checkForUpdates();
  }
  return invoke<UpdateCheckResult>('check_for_updates');
}

export async function getRecentLogs(maxLines = 200): Promise<string[]> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).getRecentLogs(maxLines);
  }
  return invoke<string[]>('get_recent_logs', { maxLines });
}

export async function openFolder(target: OpenFolderTarget): Promise<void> {
  if (!isTauriRuntime()) {
    return (await loadMockStore()).openFolder(target);
  }
  return invoke<void>('open_folder', { target });
}

export async function openExternalUrl(url: string): Promise<void> {
  const trimmed = url.trim();
  if (!/^https:\/\/[^\s]+$/i.test(trimmed)) {
    throw new Error('Only valid https:// URLs can be opened.');
  }
  if (!isTauriRuntime()) {
    window.open(trimmed, '_blank', 'noopener,noreferrer');
    return;
  }
  await invoke<void>('open_external_url', { url: trimmed });
}

export async function getLocalDeadlockFonts(): Promise<LocalDeadlockFont[]> {
  if (!isTauriRuntime()) {
    return [];
  }
  return invoke<LocalDeadlockFont[]>('get_local_deadlock_fonts');
}

export async function stepAsideForGame(): Promise<void> {
  if (!isTauriRuntime()) {
    return;
  }
  await invoke<void>('step_aside_for_game');
}

export async function copyText(text: string): Promise<void> {
  if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return;
    } catch {
      // Fall through to Rust host clipboard helper or fallback textarea copy.
    }
  }
  if (isTauriRuntime()) {
    try {
      await invoke<void>('copy_text', { text });
      return;
    } catch {
      // Fall through to textarea fallback if system clipboard binary is unavailable.
    }
  }
  if (typeof document !== 'undefined') {
    const textarea = document.createElement('textarea');
    textarea.value = text;
    textarea.setAttribute('readonly', 'true');
    textarea.style.position = 'fixed';
    textarea.style.opacity = '0';
    document.body.appendChild(textarea);
    textarea.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(textarea);
    if (ok) return;
  }
  throw new Error('Could not copy to clipboard.');
}
