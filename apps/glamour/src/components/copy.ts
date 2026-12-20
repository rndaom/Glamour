import type {
  HealthCheckItem,
  LivePeerEntry,
  LiveRuntimeStatus,
  ModSlot,
  ModSlotCard,
  RuntimeState,
} from '../lib/ipc';
import { audioRestartNote, modProblem, uploadFailure } from '../../../../panorama/src/sync_status.ts';
export { blockedPeerHash, isCrashBlocked } from '../../../../panorama/src/sync_status.ts';

/** Plain-English translations of runtime facts. Nothing here may leak paths, ids or enums. */

export const LIVE_STATES: ReadonlySet<RuntimeState> = new Set([
  'in_match',
  'in_hideout',
  'running',
]);

export function isLive(status: LiveRuntimeStatus | null): boolean {
  return Boolean(status && LIVE_STATES.has(status.state));
}

export function liveAudioRestartNote(status: LiveRuntimeStatus | null): string | null {
  return audioRestartNote(isLive(status) && status?.audioRestartPending);
}

export function heroNameFromSlug(slug: string): string {
  const trimmed = slug.trim();
  if (!trimmed) return 'Picking hero';
  const numeric = /^hero_(\d+)$/i.exec(trimmed);
  if (numeric) return `Hero ${numeric[1]}`;
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
}

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(bytes >= 10 * 1024 ** 3 ? 0 : 1)} GB`;
  if (bytes >= 1024 ** 2) return `${Math.round(bytes / 1024 ** 2)} MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${bytes} B`;
}

export function formatModSize(bytes: number): string {
  if (bytes >= 1024 ** 3) {
    const gb = bytes / 1024 ** 3;
    return `${gb >= 10 ? Math.round(gb) : gb.toFixed(1)} GB`;
  }
  if (bytes >= 1024 ** 2) {
    const mb = bytes / 1024 ** 2;
    return `${mb >= 10 ? Math.round(mb) : mb.toFixed(1)} MB`;
  }
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${Math.round(bytes)} B`;
}

export function formatMegabytes(mb: number): string {
  return mb >= 1024 ? `${mb / 1024} GB` : `${mb} MB`;
}

export function customModLabel(
  peer: Pick<LivePeerEntry, 'hasVisuals' | 'hasAudio'>,
): string {
  const hasVisuals = peer.hasVisuals ?? true;
  const hasAudio = peer.hasAudio ?? false;
  if (!hasVisuals && hasAudio) return 'Custom Audio';
  if (hasVisuals && !hasAudio) return 'Custom Skin';
  return 'Custom Mod';
}

export function customModMeta(
  peer: Pick<LivePeerEntry, 'hasVisuals' | 'hasAudio' | 'byteSize' | 'reportCount'>,
): string {
  const hasVisuals = peer.hasVisuals ?? true;
  const hasAudio = peer.hasAudio ?? false;
  const typeLabel =
    !hasVisuals && hasAudio
      ? 'Custom Sound Pack'
      : hasVisuals && !hasAudio
        ? 'Custom Skin'
        : 'Custom Mod';
  const parts = [typeLabel];
  if (typeof peer.byteSize === 'number' && Number.isFinite(peer.byteSize) && peer.byteSize > 0) {
    parts.push(formatModSize(peer.byteSize));
  }
  parts.push('Safety checked');
  const reports =
    typeof peer.reportCount === 'number' && Number.isFinite(peer.reportCount) && peer.reportCount > 0
      ? Math.floor(peer.reportCount)
      : 0;
  parts.push(reports === 1 ? '1 report' : `${reports} reports`);
  return parts.join(' \u00b7 ');
}

export function customModActionLabel(
  peer: Pick<LivePeerEntry, 'hasVisuals' | 'hasAudio'>,
): string {
  const hasVisuals = peer.hasVisuals ?? true;
  const hasAudio = peer.hasAudio ?? false;
  return !hasVisuals && hasAudio ? 'Load Audio' : 'Load & Trust';
}

export function pendingAudioActionLabel(
  peer: Pick<LivePeerEntry, 'audioLayerName' | 'audioLayerBytes'>,
): string {
  const name = peer.audioLayerName?.trim() ?? '';
  const bytes =
    typeof peer.audioLayerBytes === 'number' && Number.isFinite(peer.audioLayerBytes)
      ? peer.audioLayerBytes
      : 0;
  const sizePart = bytes > 0 ? ` (${formatModSize(bytes)})` : '';
  return name ? `+ Load ${name}${sizePart}` : `+ Load Custom Audio${sizePart}`;
}

export function peerStatusText(peer: LivePeerEntry, hiddenByYou: boolean): string {
  if (hiddenByYou) return 'Hidden by you';
  switch (peer.status) {
    case 'Loaded':
      if (peer.audioPendingApproval || peer.audioStatus && peer.audioStatus !== 'Loaded') return 'Skin synced';
      return 'Synced';
    case 'Loaded (partial)':
      return 'Partly loaded';
    case 'Downloading':
      return 'Downloading';
    case 'Verifying':
      return 'Checking';
    case 'Waiting':
      return 'Picking hero';
    case 'No mod':
      return 'No mod';
    case 'Vanilla fallback':
      return peer.missedWindow ? 'Ready next match' : 'Using default';
    case 'Prefer Local':
      return 'Using yours';
    case 'Blocked: NSFW':
      return 'Hidden, marked adult';
    case 'Blocked: Streamer SFW':
      return 'Hidden, streamer mode';
    case 'Blocked: Unverified Upload':
      return customModLabel(peer);
    case 'Hidden':
      return 'Hidden by you';
    default:
      return modProblem(peer.status) ?? 'Unavailable';
  }
}

export function audioStatusText(peer: LivePeerEntry): string | null {
  if (!peer.audioStatus || peer.audioStatus === peer.status || peer.audioPendingApproval) return null;
  if (peer.muted && peer.audioStatus !== 'Blocked: Crash Quarantine') return null;
  return peerStatusText({
    ...peer, status: peer.audioStatus, audioStatus: null, missedWindow: false, hasVisuals: false, hasAudio: true,
  }, false);
}

export function uploadStatus(
  progress: LiveRuntimeStatus['syncProgress'],
  heroName: (slug: string) => string,
) {
  if (!progress) return null;
  if (!progress.active) return uploadFailure(progress.label, heroName);
  const label = progress.label?.trim();
  const text = label && /^(syncing|synced|uploading|retrying)\b/i.test(label)
    ? label
    : `Syncing ${progress.completed}/${progress.total}`;
  return { summary: text, details: text, retry: false };
}

/** Why a mod stays on this computer, said the way a player would understand it. */
export function localOnlyReason(mod: ModSlotCard, slot: ModSlot): string | null {
  const raw = (mod.safetyReason ?? '').toLowerCase();
  if (mod.corrupt) {
    if (raw.includes('no skin assets') || raw.includes('no audio cues')) {
      return 'This mod no longer matches the hero’s files. Check for an updated version.';
    }
    return 'Glamour could not load this file. Check for a compatible version.';
  }
  if (!mod.localOnly && (slot === 'skin' ? mod.skinSafetyOk : mod.audioSafetyOk)) return null;
  if (raw.includes('sync cap') || raw.includes('too many entries') || raw.includes('bundle size')) {
    return 'This mod exceeds the sharing limit. It still works locally.';
  }
  if (raw.includes('bound') || raw.includes('silhouette') || raw.includes('size')) {
    return 'Only you see this. It makes the hero bigger than the original, which could hide them in a fight.';
  }
  if (raw.includes('nsfw') || raw.includes('adult')) {
    return 'Only you see this. It is marked as adult.';
  }
  if (raw.includes('particle') || raw.includes('effect') || raw.includes('opacity')) {
    return 'Only you see this. It changes effects other players rely on to read the fight.';
  }
  return 'This mod works locally but did not pass the checks for sharing.';
}

interface CheckCopy {
  name: string;
  ok: string;
}

const CHECK_COPY: Readonly<Record<string, CheckCopy>> = {
  deadlock_install: { name: 'Deadlock', ok: 'Installed and found.' },
  gameinfo_gi: { name: 'Game mod list', ok: 'Clean, and other HUD mods are untouched.' },
  mount_backend: { name: 'Mod loading', ok: 'Live loading support is installed.' },
  vfs_mount: { name: 'Mod loading', ok: 'Ready to load mods while you play.' },
  panorama_ui: { name: 'In-game menu', ok: 'Installed.' },
  local_mods: { name: 'Your mods', ok: 'Library checked.' },
  cache_storage: { name: 'Mod cache', ok: 'Writable with plenty of room.' },
  steam_install: { name: 'Steam', ok: 'Found.' },
  steam_launch_options: { name: 'Steam launch option', ok: 'Glamour starts with Deadlock.' },
  runtime_bundle: { name: 'Glamour game files', ok: 'Up to date.' },
  live_runtime: { name: 'Live session', ok: 'Running the current version with live mod loading.' },
  network_bridge: { name: 'Web bridge', ok: 'Reachable.' },
  network_server: { name: 'Sync server', ok: 'Reachable.' },
  sync_relay: { name: 'Sync server', ok: 'Reachable.' },
};

const FIX_COPY: Readonly<Record<string, string>> = {
  setup_steam: 'Glamour is not added to Deadlock in Steam yet.',
  install_winfsp: 'Windows needs WinFsp (free, signed filesystem driver) to show other players\u2019 mods live in Deadlock.',
  repair_gameinfo: 'A crash left Glamour in Deadlock\u2019s mod list. Fix puts the original back.',
  sync_bundle: 'Glamour\u2019s game files are older than the app. Update brings them in line.',
};

export const FIX_LABEL: Readonly<Record<string, string>> = {
  setup_steam: 'Add to Steam',
  install_winfsp: 'Install WinFsp',
  repair_gameinfo: 'Fix',
  clear_quarantine: 'Unblock all',
  sync_bundle: 'Update',
};

function isSteamLauncherUpdate(check: HealthCheckItem): boolean {
  return (
    check.id === 'steam_launch_options' &&
    check.summary.toLowerCase().includes('needs update')
  );
}

export function fixLabel(check: HealthCheckItem): string {
  if (isSteamLauncherUpdate(check)) {
    return 'Update';
  }
  return (check.fixAction && FIX_LABEL[check.fixAction]) || 'Fix';
}

export function checkName(check: HealthCheckItem): string {
  return CHECK_COPY[check.id]?.name ?? check.name;
}

export function checkSentence(check: HealthCheckItem): string {
  if (check.fixAction === 'clear_quarantine') {
    return 'Mods used during two crashes are blocked for seven days. Review them in Settings.';
  }
  if (check.status === 'pass') {
    return CHECK_COPY[check.id]?.ok ?? check.summary;
  }
  const lowerSummary = check.summary.toLowerCase();
  if (isSteamLauncherUpdate(check)) {
    return 'Deadlock\u2019s Steam launch option points to an older path. Update puts the current one in place.';
  }
  if (
    check.id === 'live_runtime' ||
    check.id === 'network_server' ||
    (check.id === 'mount_backend' &&
      (lowerSummary.includes('directmaterialized') ||
        lowerSummary.includes('static local-only') ||
        lowerSummary.includes('kernel driver')))
  ) {
    return check.summary;
  }
  if (check.fixAction && FIX_COPY[check.fixAction]) {
    if (check.fixAction === 'setup_steam' && lowerSummary.includes('no steam')) {
      return check.hint ?? check.summary;
    }
    return FIX_COPY[check.fixAction];
  }
  return check.hint ?? check.summary;
}

export function attentionCount(checks: HealthCheckItem[] | undefined): number {
  return checks ? checks.filter((c) => c.status !== 'pass').length : 0;
}
