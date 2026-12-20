// Shared constants, types, Panorama panel helpers, and formatting utilities
// for the 3-tab Glamour Escape-menu drawer.

import type { SoundGenDispatcher } from './convar';
import type { PanoramaDollar, PanoramaPanel, PanoramaScheduleHandle } from './panorama';
import type {
  InstalledModInfo,
  LocalHeroState,
  MatchPeerState,
  StateSnapshot,
  SyncProgressState,
  GlamourSettings,
} from './protocol';
import type { GlamourBridge } from './glamour_bridge';
import { audioRestartNote, modProblem } from './sync_status';

export const ONLINE_SYNC_CAP_BYTES = 160 * 1024 * 1024;

export type GlamourTabId = 'solo' | 'match' | 'settings';
export type SoloHeroFilter = 'global' | 'modded' | 'all';

export const TABS: ReadonlyArray<{ id: GlamourTabId; label: string }> = [
  { id: 'solo', label: 'My Mods' },
  { id: 'match', label: 'This Match' },
  { id: 'settings', label: 'Settings' },
];

export const SUB_BASE = 94;
export const SUB_GAP = 16;
export const QUIT_GAP = 10;
export const DIRECT_MOUNT_BANNER_TEXT =
  'Static mount mode (WinFsp driver inactive): live hot-swap & peer mods require WinFsp. Re-run the Glamour Windows installer (-setup.exe) or install WinFsp from Glamour Health.';

export interface UiHostContext {
  readonly api: PanoramaDollar;
  readonly bridge: GlamourBridge;
  readonly convar: SoundGenDispatcher;
  getDrawer(): PanoramaPanel | null;
  isOpen(): boolean;
  isOffline(): boolean;
  make(panelType: string, parent: PanoramaPanel, id: string, cls: string): PanoramaPanel;
  bindTooltip(panel: PanoramaPanel, text: string): void;
  sendOrWarn(cmd: Parameters<GlamourBridge['sendCommand']>[0], pendingText: string): boolean;
  patchSettings(patch: Partial<GlamourSettings>): void;
  flashNotice(text: string): void;
  close(): void;
  scrollBodiesToTop(): void;
  cancelTimer(h: PanoramaScheduleHandle | number | null): null;
  safeMsg(text: string): void;
}

export function isPanelValid(p: PanoramaPanel | null | undefined): p is PanoramaPanel {
  return !!(p && (!p.IsValid || p.IsValid()));
}

export function buildAudioRestartNote(
  ctx: UiHostContext,
  body: PanoramaPanel,
  id: string,
  state: StateSnapshot,
): void {
  const note = ctx.make('Label', body, id, 'GlamourGridHint');
  note.hittest = false;
  updateAudioRestartNote(note, state);
}

export function updateAudioRestartNote(panel: PanoramaPanel | null, state: StateSnapshot): void {
  if (!isPanelValid(panel)) return;
  const note = audioRestartNote(state.connected && state.audioRestartPending);
  panel.text = note ?? '';
  panel.style.visibility = note ? 'visible' : 'collapse';
}

export function setFlag(p: PanoramaPanel | null | undefined, cls: string, on: boolean): void {
  try {
    if (isPanelValid(p) && p.BHasClass(cls) !== on) {
      p.SetHasClass(cls, on);
    }
  } catch {
    // ignore transient panel errors
  }
}

export function createStyledPanel(
  api: PanoramaDollar,
  panelType: string,
  parent: PanoramaPanel,
  id: string,
  cls: string,
): PanoramaPanel {
  const p = api.CreatePanel(panelType, parent, id);
  if (cls) {
    for (const token of cls.split(' ')) {
      if (token) p.AddClass(token);
    }
  }
  return p;
}

export function hideTextTooltip(api: PanoramaDollar, panel?: PanoramaPanel | null): void {
  try {
    if (isPanelValid(panel)) {
      api.DispatchEvent('CitadelUIHideTextTooltip', panel);
    } else {
      api.DispatchEvent('CitadelUIHideTextTooltip');
    }
  } catch {
    // ignore
  }
}

export function bindTextTooltip(api: PanoramaDollar, panel: PanoramaPanel, text: string): void {
  panel.SetPanelEvent('onmouseover', () => {
    try {
      api.DispatchEvent('CitadelUIShowTextTooltip', panel, text);
    } catch {
      // ignore
    }
  });
  panel.SetPanelEvent('onmouseout', () => {
    hideTextTooltip(api, panel);
  });
}

function clearSubtreeIds(panel: PanoramaPanel, depth = 0): void {
  if (!isPanelValid(panel) || depth > 8) return;
  try {
    panel.id = '';
  } catch {
    // ignore
  }
  let count = 0;
  try {
    count = panel.GetChildCount();
  } catch {
    return;
  }
  for (let i = 0; i < count; i++) {
    try {
      const child = panel.GetChild(i);
      if (isPanelValid(child)) clearSubtreeIds(child, depth + 1);
    } catch {
      // ignore
    }
  }
}

/**
 * Source 2 DeleteAsync(0) is deferred until the next frame.
 * Clear IDs and hide the panel first so same-tick hot-reloads never bind to a doomed node.
 */
export function retirePanelForDelete(panel: PanoramaPanel | null | undefined): void {
  if (!isPanelValid(panel)) return;
  clearSubtreeIds(panel, 0);
  try {
    panel.visible = false;
    panel.hittest = false;
    panel.style.visibility = 'collapse';
    setFlag(panel, 'GlamourOpen', false);
  } catch {
    // ignore
  }
  try {
    panel.DeleteAsync(0);
  } catch {
    // ignore
  }
}

export function isHeroModdedForSolo(hero: LocalHeroState): boolean {
  const isSingleHeroActive = (id: string | null): boolean => {
    if (!id) return false;
    const mod = hero.installedMods.find((m) => m.id === id);
    return !mod || (mod.packHeroCount ?? 1) <= 1;
  };
  if (isSingleHeroActive(hero.activeSkinModId) || isSingleHeroActive(hero.activeAudioModId)) {
    return true;
  }
  return hero.installedMods.some((m) => (m.packHeroCount ?? 1) <= 1);
}

export function customModBadgeLabel(
  peer?: Pick<MatchPeerState, 'hasVisuals' | 'hasAudio'>,
): string {
  if (!peer) return 'Custom Mod';
  const hasVisuals = peer.hasVisuals ?? true;
  const hasAudio = peer.hasAudio ?? false;
  if (!hasVisuals && hasAudio) return 'Custom Audio';
  if (hasVisuals && !hasAudio) return 'Custom Skin';
  return 'Custom Mod';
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
  if (bytes >= 1024) {
    return `${Math.round(bytes / 1024)} KB`;
  }
  return `${Math.round(bytes)} B`;
}

export function formatCustomModMeta(
  peer: Pick<MatchPeerState, 'hasVisuals' | 'hasAudio' | 'byteSize' | 'reportCount'>,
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
  return parts.join(' · ');
}

export function formatCustomModActionLabel(
  peer: Pick<MatchPeerState, 'hasVisuals' | 'hasAudio'>,
): string {
  const hasVisuals = peer.hasVisuals ?? true;
  const hasAudio = peer.hasAudio ?? false;
  return !hasVisuals && hasAudio ? 'Load Audio' : 'Load & Trust';
}

export function formatPendingAudioLabel(
  peer: Pick<MatchPeerState, 'audioLayerName' | 'audioLayerBytes'>,
): string {
  const name = peer.audioLayerName?.trim() ?? '';
  const bytes =
    typeof peer.audioLayerBytes === 'number' && Number.isFinite(peer.audioLayerBytes)
      ? peer.audioLayerBytes
      : 0;
  const sizePart = bytes > 0 ? ` (${formatModSize(bytes)})` : '';
  return name ? `+ Load ${name}${sizePart}` : `+ Load Custom Audio${sizePart}`;
}

export function friendlyPeerStatus(
  status: string,
  peer?: Pick<MatchPeerState, 'hasVisuals' | 'hasAudio' | 'muted' | 'missedWindow'>,
): string {
  switch (status) {
    case 'Loaded':
      return peer?.muted && peer.hasAudio && !peer.hasVisuals ? 'Muted' : 'Active';
    case 'Loaded (partial)':
      return 'Partly loaded';
    case 'Downloading':
      return 'Downloading...';
    case 'Verifying':
      return 'Verifying...';
    case 'No mod':
      return 'No Mod';
    case 'Waiting':
      return 'Picking hero';
    case 'Prefer Local':
      return 'Using Your Mod';
    case 'Vanilla fallback':
      return peer?.missedWindow ? 'Ready next match' : 'Using default';
    case 'Blocked: Unverified Upload':
      return customModBadgeLabel(peer);
    case 'Blocked: NSFW':
      return 'Hidden (NSFW)';
    case 'Blocked: Streamer SFW':
      return 'Blocked (Streamer SFW)';
    case 'Hidden':
      return 'Hidden by You';
    default:
      return modProblem(status) ?? 'Unavailable';
  }
}

export function formatWaitLabel(ms: number): string {
  const s = ms / 1000;
  return Number.isInteger(s) ? `${s}s` : `${s.toFixed(1)}s`;
}

export function formatCacheLabel(mb: number): string {
  if (mb >= 1024 && mb % 1024 === 0) return `${mb / 1024} GB`;
  return `${mb} MB`;
}

export function formatSliceByteSize(bytes: number): string {
  if (bytes >= 1024 * 1024) {
    const mib = bytes / (1024 * 1024);
    if (mib >= 10 || Math.abs(mib - Math.round(mib)) < 0.05) {
      return `${Math.round(mib)} MiB`;
    }
    return `${mib.toFixed(1)} MiB`;
  }
  if (bytes >= 1024) {
    return `${Math.round(bytes / 1024)} KiB`;
  }
  return `${Math.round(bytes)} B`;
}

export function formatLocalOnlyReasonSummary(mod: InstalledModInfo): string | null {
  const reason = mod.safetyReason?.trim() ?? '';
  const hasSize =
    typeof mod.sliceByteSize === 'number' &&
    Number.isFinite(mod.sliceByteSize) &&
    mod.sliceByteSize > 0;
  const isVramReason = /\bvram\b/i.test(reason);

  if (isVramReason) {
    const vramMatch = /\bvram\s+(\d+(?:\.\d+)?)\s*(MiB|MB)\b/i.exec(reason);
    if (vramMatch) {
      const val = Number(vramMatch[1]);
      const unit = vramMatch[2].toLowerCase() === 'mib' ? 'MiB' : vramMatch[2].toUpperCase();
      const numStr =
        Number.isFinite(val) && (val >= 10 || Number.isInteger(val))
          ? String(Math.round(val))
          : vramMatch[1];
      return `VRAM ${numStr} ${unit}`;
    }
    return reason.length > 34 ? `${reason.slice(0, 31).trimEnd()}...` : reason;
  }

  const bundleBytesMatch =
    /\bbundle\s+size\s+(\d+)\s+bytes?\s+exceeds\s+(\d+)\s+bytes?\s+limit\b/i.exec(reason);
  if (bundleBytesMatch) {
    const bytes = hasSize ? (mod.sliceByteSize as number) : Number(bundleBytesMatch[1]);
    if (Number.isFinite(bytes) && bytes > 0) {
      return formatSliceByteSize(bytes);
    }
  }

  const isSizeReason =
    /\b(?:exceeds\s+\d+(?:\.\d+)?\s*(?:mib|mb|bytes?)|oversized|size\s+(?:cap|limit)|online\s+sync\s+cap)\b/i.test(
      reason,
    );

  if (isSizeReason) {
    if (hasSize) {
      return formatSliceByteSize(mod.sliceByteSize as number);
    }
    const m = /(\d+(?:\.\d+)?)\s*(MiB|MB|KiB|KB)\b/i.exec(reason);
    if (m) {
      const val = Number(m[1]);
      const unit = m[2].toLowerCase() === 'mib' ? 'MiB' : m[2].toUpperCase();
      const numStr =
        Number.isFinite(val) && (val >= 10 || Number.isInteger(val))
          ? String(Math.round(val))
          : m[1];
      return `${numStr} ${unit}`;
    }
  }

  if (reason) {
    return reason.length > 34 ? `${reason.slice(0, 31).trimEnd()}...` : reason;
  }
  if (hasSize && (mod.sliceByteSize as number) > ONLINE_SYNC_CAP_BYTES) {
    return formatSliceByteSize(mod.sliceByteSize as number);
  }
  return null;
}

export function formatLocalOnlyBadgeText(mod: InstalledModInfo): string {
  const summary = formatLocalOnlyReasonSummary(mod);
  return summary ? `LOCAL ONLY · ${summary}` : 'LOCAL ONLY';
}

export function formatLocalOnlyExplanation(mod: InstalledModInfo): string {
  const reason = mod.safetyReason?.trim() ?? '';
  const hasSize =
    typeof mod.sliceByteSize === 'number' &&
    Number.isFinite(mod.sliceByteSize) &&
    mod.sliceByteSize > 0;
  if (reason) {
    const bundleBytesMatch =
      /^bundle\s+size\s+(\d+)\s+bytes?\s+exceeds\s+(\d+)\s+bytes?\s+limit$/i.exec(reason);
    if (bundleBytesMatch) {
      const actual = Number(bundleBytesMatch[1]);
      const limit = Number(bundleBytesMatch[2]);
      if (Number.isFinite(actual) && Number.isFinite(limit) && actual > 0 && limit > 0) {
        return `Bundle ${formatSliceByteSize(actual)} exceeds ${formatSliceByteSize(limit)} online sync limit · Still works locally for you (not synced online).`;
      }
    }
    return `${reason} · Still works locally for you (not synced online).`;
  }
  if (hasSize && (mod.sliceByteSize as number) > ONLINE_SYNC_CAP_BYTES) {
    return `${formatSliceByteSize(mod.sliceByteSize as number)} exceeds online sync cap · Still works locally for you.`;
  }
  return 'Not synced online · Still works locally for you.';
}

export function formatSyncProgressText(progress: SyncProgressState): string {
  const base = `Syncing ${progress.completed}/${progress.total}`;
  const label = progress.label?.trim() ?? '';
  if (!label) return base;
  if (/^(?:syncing|synced|uploading|retrying)\b/i.test(label)) {
    return label;
  }
  return `${base} · ${label}`;
}

export function parsePx(raw: string | undefined, fallback: number): number {
  if (!raw) return fallback;
  const n = parseInt(raw, 10);
  return Number.isFinite(n) ? n : fallback;
}

// Deadlock's embedded Panorama V8 omits ICU locale data, so String.prototype.localeCompare
// throws `RangeError: Internal error. Icu error.`. Use pure ASCII case-insensitive comparison.
export function compareAscii(a: string, b: string): number {
  const la = a.toLowerCase();
  const lb = b.toLowerCase();
  return la < lb ? -1 : la > lb ? 1 : 0;
}
