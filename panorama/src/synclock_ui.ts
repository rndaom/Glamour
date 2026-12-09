// CompLock-safe Deadlock Escape-menu integration and 3-tab Synclock drawer.
// Injects a native "SYNCLOCK" button into #EscapeMenu -> #SubOptions and loads
// file://{resources}/layout/synclock_drawer.xml dynamically via BLoadLayout.
// Never replaces hud_escape_menu.vxml_c or any CompLock HUD++ layout.

import type { SoundGenDispatcher } from './convar';
import { displayHeroName, portraitImageForHero } from './heroes';
import type { PanoramaDollar, PanoramaPanel, PanoramaScheduleHandle } from './panorama';
import {
  CACHE_CAP_OPTIONS_MB,
  GlobalPackState,
  InstalledModInfo,
  LocalHeroState,
  MAP_LOAD_WAIT_OPTIONS_MS,
  MatchPeerState,
  ModSlot,
  StateSnapshot,
  SynclockSettings,
} from './protocol';
import type { BridgeStatus, SynclockBridge } from './synclock_bridge';

export type SynclockTabId = 'solo' | 'match' | 'settings';
export type SoloHeroFilter = 'global' | 'modded' | 'all';

export interface SynclockUiOptions {
  api?: PanoramaDollar;
  rootPanel?: PanoramaPanel | null;
  bridge: SynclockBridge;
  convar: SoundGenDispatcher;
}

const TABS: ReadonlyArray<{ id: SynclockTabId; label: string }> = [
  { id: 'solo', label: 'My Mods' },
  { id: 'match', label: 'This Match' },
  { id: 'settings', label: 'Settings' },
];

function friendlyPeerStatus(status: string): string {
  switch (status) {
    case 'Loaded':
      return 'Active';
    case 'Downloading':
      return 'Downloading...';
    case 'Vanilla fallback':
      return 'Default Look';
    case 'Blocked: Unverified Upload':
      return 'Needs Approval';
    case 'Blocked: NSFW':
      return 'Hidden (NSFW)';
    case 'Blocked: Safety':
      return 'Blocked (Unsafe)';
    case 'Blocked: Crash Quarantine':
      return 'Auto-Disabled';
    case 'Blocked: Unsafe URL':
      return 'Blocked (URL)';
    case 'Blocked: Oversized':
      return 'Too Large';
    case 'Hidden':
      return 'Hidden by You';
    default:
      return status;
  }
}

const SUB_BASE = 94;
const SUB_GAP = 16;
const QUIT_GAP = 10;

function isPanelValid(p: PanoramaPanel | null | undefined): p is PanoramaPanel {
  return !!(p && (!p.IsValid || p.IsValid()));
}

function setFlag(p: PanoramaPanel | null | undefined, cls: string, on: boolean): void {
  try {
    if (isPanelValid(p) && p.BHasClass(cls) !== on) {
      p.SetHasClass(cls, on);
    }
  } catch {
    // ignore transient panel errors
  }
}

function formatWaitLabel(ms: number): string {
  const s = ms / 1000;
  return Number.isInteger(s) ? `${s}s` : `${s.toFixed(1)}s`;
}

function formatCacheLabel(mb: number): string {
  if (mb >= 1024 && mb % 1024 === 0) return `${mb / 1024} GB`;
  return `${mb} MB`;
}

function parsePx(raw: string | undefined, fallback: number): number {
  if (!raw) return fallback;
  const n = parseInt(raw, 10);
  return Number.isFinite(n) ? n : fallback;
}

// Deadlock's embedded Panorama V8 omits ICU locale data, so String.prototype.localeCompare
// throws `RangeError: Internal error. Icu error.`. Use pure ASCII case-insensitive comparison.
function compareAscii(a: string, b: string): number {
  const la = a.toLowerCase();
  const lb = b.toLowerCase();
  return la < lb ? -1 : la > lb ? 1 : 0;
}

export class SynclockEscapeUi {
  private readonly api: PanoramaDollar;
  private readonly rootPanel: PanoramaPanel | null;
  private readonly bridge: SynclockBridge;
  private readonly convar: SoundGenDispatcher;

  private hudRoot: PanoramaPanel | null = null;
  private escMenu: PanoramaPanel | null = null;
  private host: PanoramaPanel | null = null;
  private drawer: PanoramaPanel | null = null;
  private menuButton: PanoramaPanel | null = null;
  private menuOfflineBadge: PanoramaPanel | null = null;
  private statusFoot: PanoramaPanel | null = null;
  private statusText: PanoramaPanel | null = null;
  private genLabel: PanoramaPanel | null = null;

  private shown = false;
  private activeTab: SynclockTabId = 'solo';
  private heroFilter: SoloHeroFilter = 'modded';
  private heroFilterUserChosen = false;
  private showAllHeroPrefs = false;
  private selectedHeroSlug: string | null = null;
  private soloRenderKey = '';
  private reconnectArmed = false;
  private flaggedHashes = new Set<string>();
  private transientNotice = '';

  private watchTimer: PanoramaScheduleHandle | number | null = null;
  private attachTimer: PanoramaScheduleHandle | number | null = null;
  private fitTimer: PanoramaScheduleHandle | number | null = null;
  private reconnectResetTimer: PanoramaScheduleHandle | number | null = null;
  private noticeTimer: PanoramaScheduleHandle | number | null = null;

  private subMargin = SUB_BASE;
  private quitGap = QUIT_GAP;
  private fitTries = 0;
  private unsubState: (() => void) | null = null;
  private unsubStatus: (() => void) | null = null;
  private unsubAck: (() => void) | null = null;
  private disposed = false;

  constructor(options: SynclockUiOptions) {
    this.api = options.api ?? $;
    this.rootPanel = options.rootPanel ?? this.safeContextPanel();
    this.bridge = options.bridge;
    this.convar = options.convar;
  }

  start(): void {
    this.disposed = false;
    this.unsubState = this.bridge.onState(() => {
      this.syncMenuBadge();
      if (this.shown) this.renderActiveState();
    });
    this.unsubStatus = this.bridge.onStatus(() => {
      this.syncMenuBadge();
      if (this.shown) this.renderFooterAndOffline();
    });
    this.unsubAck = this.bridge.onAck((ack) => {
      if (!ack.ok && ack.error) {
        this.flashNotice(ack.error);
      } else if (ack.ok && !this.transientNotice) {
        this.flashNotice('Saved');
      }
    });

    try {
      this.api.RegisterForUnhandledEvent('GlobalClassChanged', (name: unknown) => {
        if (this.disposed) return;
        if (name === 'ShowEscapeMenu') {
          this.injectButton();
        }
      });
    } catch {
      // ignore if event registration is unavailable
    }

    this.ensureAttached();
  }

  stop(): void {
    this.disposed = true;
    this.close();
    this.attachTimer = this.cancelTimer(this.attachTimer);
    this.fitTimer = this.cancelTimer(this.fitTimer);
    this.reconnectResetTimer = this.cancelTimer(this.reconnectResetTimer);
    this.noticeTimer = this.cancelTimer(this.noticeTimer);
    if (this.unsubState) {
      this.unsubState();
      this.unsubState = null;
    }
    if (this.unsubStatus) {
      this.unsubStatus();
      this.unsubStatus = null;
    }
    if (this.unsubAck) {
      this.unsubAck();
      this.unsubAck = null;
    }
    if (isPanelValid(this.menuButton)) {
      try {
        const row = this.menuButton.GetParent();
        if (isPanelValid(row) && row.id === 'SynclockMenuRow') {
          row.DeleteAsync(0);
        }
      } catch {
        // ignore
      }
    }
    this.menuButton = null;
    this.menuOfflineBadge = null;
    if (isPanelValid(this.host)) {
      try {
        this.host.DeleteAsync(0);
      } catch {
        // ignore
      }
    }
    this.host = null;
    this.drawer = null;
  }

  open(): void {
    try {
      const escOpenAtClick = this.isEscapeOpen();
      if (!this.ensureDrawer()) {
        this.safeMsg('[Synclock] open() aborted: ensureDrawer() returned false');
        return;
      }
      this.shown = true;
      this.reconnectArmed = false;
      this.bridge.sendCommand({ cmd: 'request_state' });
      this.renderActiveState();
      setFlag(this.host, 'SynclockOpen', true);
      setFlag(this.drawer, 'SynclockOpen', true);
      this.watchTimer = this.cancelTimer(this.watchTimer);
      if (escOpenAtClick) {
        this.watchTimer = this.api.Schedule(0.12, () => this.watchEsc());
      }
      this.safeMsg('[Synclock] drawer opened');
    } catch (err) {
      const stack = err && typeof err === 'object' && 'stack' in err ? String((err as { stack?: unknown }).stack ?? '') : '';
      this.safeMsg(`[Synclock] open() error: ${String(err)} ${stack}`);
    }
  }

  close(): void {
    this.shown = false;
    this.reconnectArmed = false;
    this.watchTimer = this.cancelTimer(this.watchTimer);
    this.reconnectResetTimer = this.cancelTimer(this.reconnectResetTimer);
    if (isPanelValid(this.host)) setFlag(this.host, 'SynclockOpen', false);
    if (isPanelValid(this.drawer)) setFlag(this.drawer, 'SynclockOpen', false);
  }

  toggle(): void {
    if (this.shown) this.close();
    else this.open();
  }

  selectTab(tab: SynclockTabId): void {
    this.activeTab = tab;
    if (this.shown) {
      this.syncTabButtons();
      this.renderActiveState();
      this.scrollBodiesToTop();
    }
  }

  selectHeroDetail(slug: string | null): void {
    this.selectedHeroSlug = slug;
    this.soloRenderKey = '';
    if (this.shown) {
      this.renderSoloTab(this.bridge.getState());
      this.scrollBodiesToTop();
    }
  }

  getSelectedHeroSlug(): string | null {
    return this.selectedHeroSlug;
  }

  setHeroFilter(filter: SoloHeroFilter): void {
    this.heroFilter = filter;
    this.heroFilterUserChosen = true;
    this.soloRenderKey = '';
    if (this.shown) {
      this.renderSoloTab(this.bridge.getState());
      this.scrollBodiesToTop();
    }
  }

  getHeroFilter(): SoloHeroFilter {
    return this.heroFilter;
  }

  getActiveTab(): SynclockTabId {
    return this.activeTab;
  }

  isOpen(): boolean {
    return this.shown;
  }

  injectButton(): boolean {
    const menu = this.findEscapeMenu();
    if (!isPanelValid(menu)) return false;
    const sub = menu.FindChildTraverse('SubOptions');
    if (!isPanelValid(sub)) return false;

    // Respect lower marginBottom if Street Brawl Companion already lowered #SubOptions.
    const curMargin = parsePx(sub.style.marginBottom, this.subMargin);
    this.subMargin = Math.min(this.subMargin, curMargin);
    sub.style.marginBottom = `${this.subMargin}px`;

    const fb = sub.FindChildrenWithClassTraverse
      ? sub.FindChildrenWithClassTraverse('FeedbackRow')[0]
      : null;
    if (isPanelValid(fb)) fb.style.marginTop = '0px';

    const quit = menu.FindChildTraverse('quit');
    if (isPanelValid(quit)) {
      const curQuit = parsePx(quit.style.marginTop, this.quitGap);
      this.quitGap = Math.min(this.quitGap, curQuit);
      quit.style.marginTop = `${this.quitGap}px`;
    }
    this.scheduleFit();

    const bindMenuButton = (btn: PanoramaPanel): void => {
      btn.SetPanelEvent('onactivate', () => {
        try {
          this.toggle();
        } catch (err) {
          const stack = err && typeof err === 'object' && 'stack' in err ? String((err as { stack?: unknown }).stack ?? '') : '';
          this.safeMsg(`[Synclock] toggle() error: ${String(err)} ${stack}`);
        }
      });
      btn.SetPanelEvent('onmouseover', () => {
        const offline = this.isOffline();
        const tip = offline ? 'Synclock — Agent offline' : 'Synclock';
        try {
          this.api.DispatchEvent('CitadelUIShowTextTooltip', btn, tip);
        } catch {
          // ignore
        }
      });
      btn.SetPanelEvent('onmouseout', () => {
        try {
          this.api.DispatchEvent('CitadelUIHideTextTooltip', btn);
        } catch {
          // ignore
        }
      });
    };

    const existingRow = sub.FindChildTraverse('SynclockMenuRow');
    if (isPanelValid(existingRow)) {
      this.menuButton = sub.FindChildTraverse('SynclockMenuButton');
      this.menuOfflineBadge = sub.FindChildTraverse('SynclockMenuOfflineBadge');
      if (isPanelValid(this.menuButton)) {
        bindMenuButton(this.menuButton);
      }
      this.syncMenuBadge();
      return true;
    }

    const row = this.make('Panel', sub, 'SynclockMenuRow', 'SynclockMenuRow');
    row.style.flowChildren = 'right';
    row.style.overflow = 'noclip';

    const btn = this.make('Button', row, 'SynclockMenuButton', 'nav_menu_item minor');
    this.menuButton = btn;
    bindMenuButton(btn);

    const lbl = this.make('Label', btn, 'SynclockMenuButtonLabel', 'menuButtonLabel');
    lbl.text = 'SYNCLOCK';
    lbl.hittest = false;

    const badge = this.make('Label', row, 'SynclockMenuOfflineBadge', '');
    badge.text = 'OFFLINE';
    badge.hittest = false;
    badge.style.visibility = 'collapse';
    badge.style.verticalAlign = 'center';
    badge.style.marginLeft = '8px';
    badge.style.padding = '2px 6px 1px 6px';
    badge.style.borderRadius = '2px';
    badge.style.border = '1px solid #FFB13D88';
    badge.style.backgroundColor = '#2A1E0EE6';
    badge.style.color = '#FFB13D';
    badge.style.fontSize = '10px';
    badge.style.letterSpacing = '1.4px';
    this.menuOfflineBadge = badge;
    this.syncMenuBadge();

    // Place cleanly right before SettingsRow so stock order stays familiar alongside CompLock & SBC.
    try {
      let settingsRow: PanoramaPanel | null = null;
      const count = sub.GetChildCount();
      for (let i = 0; i < count; i++) {
        const child = sub.GetChild(i);
        if (isPanelValid(child) && child.BHasClass('SettingsRow')) {
          settingsRow = child;
          break;
        }
      }
      if (isPanelValid(settingsRow) && sub.MoveChildBefore) {
        sub.MoveChildBefore(row, settingsRow);
      }
    } catch {
      // ignore ordering errors
    }

    return true;
  }

  private ensureDrawer(): boolean {
    if (isPanelValid(this.drawer) && isPanelValid(this.host)) return true;
    const menu = this.findEscapeMenu();
    if (!isPanelValid(menu)) return false;

    const stale = menu.FindChildTraverse('SynclockHost');
    if (isPanelValid(stale)) {
      try {
        stale.DeleteAsync(0);
      } catch {
        // ignore
      }
    }

    const host = this.make('Panel', menu, 'SynclockHost', '');
    try {
      host.hittest = false;
    } catch {
      // ignore
    }
    try {
      host.BLoadLayout('file://{resources}/layout/synclock_drawer.xml', false, false);
    } catch (err) {
      this.safeMsg(`[Synclock] drawer layout load failed: ${String(err)}`);
    }

    const drawer = host.FindChildTraverse('SynclockDrawer');
    if (!isPanelValid(drawer)) {
      this.safeMsg('[Synclock] ensureDrawer: SynclockDrawer panel not found after BLoadLayout');
      return false;
    }

    this.host = host;
    this.drawer = drawer;
    this.soloRenderKey = '';
    this.statusFoot = drawer.FindChildTraverse('SynclockFoot');
    this.statusText = drawer.FindChildTraverse('SynclockStatusText');
    this.genLabel = drawer.FindChildTraverse('SynclockGenLabel');

    // Stop clicks on drawer blank space from hitting backdrop.
    drawer.SetPanelEvent('onactivate', () => {});

    const backdrop = host.FindChildTraverse('SynclockBackdrop');
    if (isPanelValid(backdrop)) {
      backdrop.SetPanelEvent('onactivate', () => this.close());
    }

    const closeBtn = drawer.FindChildTraverse('SynclockClose');
    if (isPanelValid(closeBtn)) {
      closeBtn.SetPanelEvent('onactivate', () => this.close());
    }

    const retryBtn = drawer.FindChildTraverse('SynclockRetryBtn');
    if (isPanelValid(retryBtn)) {
      retryBtn.SetPanelEvent('onactivate', () => {
        this.flashNotice('Reconnecting...');
        this.bridge.reconnect();
      });
    }

    const tabBar = drawer.FindChildTraverse('SynclockTabs');
    const bodyHost = drawer.FindChildTraverse('SynclockBodies');
    if (isPanelValid(tabBar) && isPanelValid(bodyHost)) {
      try {
        tabBar.RemoveAndDeleteChildren?.();
        bodyHost.RemoveAndDeleteChildren?.();
      } catch {
        // ignore
      }
      for (const tab of TABS) {
        const tb = this.make('Button', tabBar, `SynclockTabBtn_${tab.id}`, 'SynclockTabBtn');
        const tl = this.make('Label', tb, '', 'SynclockTabLabel');
        tl.text = tab.label;
        tl.hittest = false;
        tb.SetPanelEvent('onactivate', () => this.selectTab(tab.id));

        this.make('Panel', bodyHost, `SynclockTabBody_${tab.id}`, 'SynclockTabBody');
      }
    }

    this.syncTabButtons();
    this.renderActiveState();
    return true;
  }

  private renderActiveState(): void {
    if (!isPanelValid(this.drawer)) return;
    const state = this.bridge.getState();
    this.syncTabButtons();
    this.renderFooterAndOffline();
    setFlag(this.drawer, 'SynclockMasterOff', !state.settings.enabled);

    this.renderSoloTab(state);
    this.renderMatchTab(state);
    this.renderSettingsTab(state);
  }

  private renderFooterAndOffline(): void {
    if (!isPanelValid(this.drawer)) return;
    const offline = this.isOffline();
    const state = this.bridge.getState();

    setFlag(this.drawer, 'SynclockOffline', offline);
    setFlag(this.statusFoot, 'SynclockFootOffline', offline);

    const offlineText = this.drawer.FindChildTraverse('SynclockOfflineText');
    if (isPanelValid(offlineText)) {
      offlineText.text =
        "Synclock isn't running — launch Deadlock through Steam with Synclock's launch option.";
    }

    if (isPanelValid(this.statusText)) {
      if (this.transientNotice) {
        this.statusText.text = this.transientNotice;
      } else if (offline) {
        this.statusText.text = 'Not Running';
      } else if (!state.settings.enabled) {
        this.statusText.text = 'Ready · Sync Paused';
      } else {
        this.statusText.text = 'Ready · Live Sync On';
      }
    }

    if (isPanelValid(this.genLabel)) {
      if (offline) {
        this.genLabel.text = '';
      } else if (state.matchState.inMatch && state.matchState.peers.length > 0) {
        const n = state.matchState.peers.length;
        this.genLabel.text = n === 1 ? '1 Player Synced' : `${n} Players Synced`;
      } else {
        const activeCount = state.localHeroes.filter(
          (h) => h.activeSkinModId !== null || h.activeAudioModId !== null,
        ).length;
        this.genLabel.text =
          activeCount === 0
            ? 'All Default'
            : activeCount === 1
              ? '1 Hero Modded'
              : `${activeCount} Heroes Modded`;
      }
    }
  }

  private renderSoloTab(state: StateSnapshot): void {
    const body = this.drawer?.FindChildTraverse('SynclockTabBody_solo');
    if (!isPanelValid(body)) return;

    const offline = this.isOffline();
    if (state.localHeroes.length === 0) {
      this.selectedHeroSlug = null;
      const emptyKey = `empty:${offline ? 'off' : 'on'}`;
      if (this.soloRenderKey === emptyKey) return;
      this.soloRenderKey = emptyKey;
      body.RemoveAndDeleteChildren?.();
      const box = this.make('Panel', body, 'SynclockSoloEmpty', 'SynclockEmptyCard');
      const title = this.make('Label', box, '', 'SynclockEmptyTitle');
      title.text = offline ? 'Waiting for Synclock' : 'No hero mods found yet';
      title.hittest = false;
      const desc = this.make('Label', box, '', 'SynclockEmptyDesc');
      desc.text = offline
        ? 'Launch Deadlock with Synclock enabled in Steam to swap hero skins and sounds without restarting.'
        : 'Install hero skins or sound packs with Deadlock Mod Manager (addons folder) or drop .vpk files in your Synclock library folder, then restart Deadlock.';
      desc.hittest = false;
      return;
    }

    if (this.selectedHeroSlug) {
      const hero = state.localHeroes.find((h) => h.slug === this.selectedHeroSlug);
      if (hero) {
        this.renderSoloDetail(body, state, hero);
        return;
      }
      this.selectedHeroSlug = null;
    }

    this.renderSoloGrid(body, state);
  }

  private isHeroModdedForGrid(hero: LocalHeroState): boolean {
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

  private effectiveHeroFilter(state: StateSnapshot): SoloHeroFilter {
    if (this.heroFilterUserChosen) return this.heroFilter;
    const hasModded = state.localHeroes.some((h) => this.isHeroModdedForGrid(h));
    if (hasModded) return 'modded';
    if (state.globalPacks.length > 0) return 'global';
    return 'all';
  }

  private renderSoloFilterBar(
    body: PanoramaPanel,
    state: StateSnapshot,
    filter: SoloHeroFilter,
    moddedCount: number,
  ): void {
    const bar = this.make('Panel', body, 'SynclockSoloFilterBar', 'SynclockFilterBar');
    const pills = this.make('Panel', bar, 'SynclockFilterPills', 'SynclockFilterPills');

    const globalCount = state.globalPacks.length;
    const globalBtn = this.make(
      'Button',
      pills,
      'SynclockFilterBtn_global',
      `SynclockFilterBtn${filter === 'global' ? ' SynclockSelected' : ''}`,
    );
    const globalLbl = this.make('Label', globalBtn, 'SynclockFilterLbl_global', 'SynclockFilterLabel');
    globalLbl.text = globalCount > 0 ? `Global (${globalCount})` : 'Global';
    globalLbl.hittest = false;
    globalBtn.SetPanelEvent('onactivate', () => this.setHeroFilter('global'));
    this.bindTooltip(
      globalBtn,
      'Toggle universal sound or graphics packs across all heroes at once.',
    );

    const moddedBtn = this.make(
      'Button',
      pills,
      'SynclockFilterBtn_modded',
      `SynclockFilterBtn${filter === 'modded' ? ' SynclockSelected' : ''}`,
    );
    const moddedLbl = this.make('Label', moddedBtn, 'SynclockFilterLbl_modded', 'SynclockFilterLabel');
    moddedLbl.text = `Modded (${moddedCount})`;
    moddedLbl.hittest = false;
    moddedBtn.SetPanelEvent('onactivate', () => this.setHeroFilter('modded'));

    const allBtn = this.make(
      'Button',
      pills,
      'SynclockFilterBtn_all',
      `SynclockFilterBtn${filter === 'all' ? ' SynclockSelected' : ''}`,
    );
    const allLbl = this.make('Label', allBtn, 'SynclockFilterLbl_all', 'SynclockFilterLabel');
    allLbl.text = `All (${state.localHeroes.length})`;
    allLbl.hittest = false;
    allBtn.SetPanelEvent('onactivate', () => this.setHeroFilter('all'));

    const rescanBtn = this.make('Button', bar, 'SynclockRescanBtn', 'SynclockRescanBtn');
    const rescanLbl = this.make('Label', rescanBtn, 'SynclockRescanLabel', 'SynclockRescanLabel');
    rescanLbl.text = 'Rescan';
    rescanLbl.hittest = false;
    rescanBtn.SetPanelEvent('onactivate', () => {
      this.sendOrWarn({ cmd: 'rescan_library' }, 'Rescanning mods...');
    });
    this.bindTooltip(
      rescanBtn,
      'Check your addons and library folders for newly added mods.',
    );
  }

  private renderSoloGrid(body: PanoramaPanel, state: StateSnapshot): void {
    const activeSlug = state.matchState.localHeroSlug;
    const filter = this.effectiveHeroFilter(state);
    const moddedCount = state.localHeroes.filter((h) => this.isHeroModdedForGrid(h)).length;

    if (filter === 'global') {
      this.renderGlobalPacksView(body, state, moddedCount);
      return;
    }

    const visible = (
      filter === 'modded'
        ? state.localHeroes.filter((h) => this.isHeroModdedForGrid(h))
        : state.localHeroes
    )
      .slice()
      .sort((a, b) => {
        if (a.slug === activeSlug && b.slug !== activeSlug) return -1;
        if (b.slug === activeSlug && a.slug !== activeSlug) return 1;
        return compareAscii(a.displayName, b.displayName);
      });

    const hasGlobalBanner = state.globalPacks.length > 0;
    const structureKey = `grid:${filter}:${hasGlobalBanner ? 1 : 0}:${visible.map((h) => h.slug).join(',')}`;
    if (this.soloRenderKey === structureKey) {
      this.patchSoloGridInPlace(body, state, visible, moddedCount, filter);
      return;
    }

    this.soloRenderKey = structureKey;
    body.RemoveAndDeleteChildren?.();

    this.renderSoloFilterBar(body, state, filter, moddedCount);
    this.buildSkinReloadBanner(body, state);

    if (hasGlobalBanner) {
      const banner = this.make('Button', body, 'SynclockGlobalJumpBanner', 'SynclockGlobalBanner');
      const bannerText = this.make('Label', banner, 'SynclockGlobalJumpText', 'SynclockGlobalBannerText');
      bannerText.text = this.formatGlobalBannerText(state.globalPacks);
      bannerText.hittest = false;
      const bannerAction = this.make('Label', banner, '', 'SynclockGlobalBannerAction');
      bannerAction.text = 'Manage >';
      bannerAction.hittest = false;
      banner.SetPanelEvent('onactivate', () => this.setHeroFilter('global'));
    }

    const hint = this.make('Label', body, 'SynclockGridHint', 'SynclockGridHint');
    hint.text = 'Click a hero portrait to pick their skin or sound pack.';
    hint.hittest = false;

    if (visible.length === 0) {
      const box = this.make('Panel', body, 'SynclockGridEmpty', 'SynclockEmptyCard');
      const title = this.make('Label', box, '', 'SynclockEmptyTitle');
      title.text =
        state.globalPacks.length > 0
          ? 'No hero-specific mods active'
          : 'No modded heroes installed yet';
      title.hittest = false;
      const desc = this.make('Label', box, '', 'SynclockEmptyDesc');
      desc.text =
        state.globalPacks.length > 0
          ? 'Use Global above to toggle universal sound or graphics packs across all heroes, or click All to customize a single hero.'
          : 'Add hero skins or sound packs via Deadlock Mod Manager (addons folder), click Rescan above, or click All to browse the full roster.';
      desc.hittest = false;
      return;
    }

    const grid = this.make('Panel', body, 'SynclockHeroGrid', 'SynclockHeroGrid');
    for (const hero of visible) {
      this.buildHeroPortraitTile(grid, state, hero, hero.slug === activeSlug);
    }
  }

  private formatGlobalBannerText(packs: readonly GlobalPackState[]): string {
    const activePacks = packs.filter((p) => p.activeHeroCount > 0).length;
    const noun = packs.length === 1 ? 'universal pack' : 'universal packs';
    return activePacks > 0
      ? `${packs.length} ${noun} (${activePacks} active) — toggle all heroes in 1 click`
      : `${packs.length} ${noun} installed — toggle all heroes in 1 click`;
  }

  private renderGlobalPacksView(
    body: PanoramaPanel,
    state: StateSnapshot,
    moddedCount: number,
  ): void {
    const packs = state.globalPacks.slice().sort((a, b) => {
      const aActive = a.activeHeroCount > 0 ? 1 : 0;
      const bActive = b.activeHeroCount > 0 ? 1 : 0;
      if (aActive !== bActive) return bActive - aActive;
      if (b.heroCount !== a.heroCount) return b.heroCount - a.heroCount;
      return compareAscii(a.name, b.name);
    });

    const structureKey = [
      'global',
      packs.map((p) => `${p.packId}:${p.hasVisuals ? 1 : 0}:${p.hasAudio ? 1 : 0}:${p.safetyOk ? 1 : 0}`).join(','),
    ].join('|');

    if (this.soloRenderKey === structureKey) {
      this.patchGlobalPacksInPlace(body, state, packs, moddedCount);
      return;
    }

    this.soloRenderKey = structureKey;
    body.RemoveAndDeleteChildren?.();

    this.renderSoloFilterBar(body, state, 'global', moddedCount);
    this.buildSkinReloadBanner(body, state);

    const hint = this.make('Label', body, 'SynclockGridHint', 'SynclockGridHint');
    hint.text = 'Toggle multi-hero sound and visual packs across all heroes at once. Per-hero overrides stay intact when disabling.';
    hint.hittest = false;

    if (packs.length === 0) {
      const box = this.make('Panel', body, 'SynclockGlobalEmpty', 'SynclockEmptyCard');
      const title = this.make('Label', box, '', 'SynclockEmptyTitle');
      title.text = 'No universal packs detected';
      title.hittest = false;
      const desc = this.make('Label', box, '', 'SynclockEmptyDesc');
      desc.text =
        'Mods that span 2 or more heroes (like full SFX packs or multi-hero graphics packs) appear here for one-click enable/disable. Single-hero skins appear under Modded.';
      desc.hittest = false;
      return;
    }

    const list = this.make('Panel', body, 'SynclockGlobalList', 'SynclockGlobalList');
    for (const pack of packs) {
      this.buildGlobalPackCard(list, pack);
    }
  }

  private buildGlobalPackCard(parent: PanoramaPanel, pack: GlobalPackState): void {
    const isAllOn = pack.activeHeroCount >= pack.heroCount && pack.heroCount > 0;
    const isPartial = pack.activeHeroCount > 0 && pack.activeHeroCount < pack.heroCount;
    const cardCls = [
      'SynclockGlobalCard',
      isAllOn ? 'SynclockGlobalAllOn' : isPartial ? 'SynclockGlobalPartial' : '',
    ]
      .filter(Boolean)
      .join(' ');
    const card = this.make('Panel', parent, `SynclockGlobalCard_${pack.packId}`, cardCls);

    const topRow = this.make('Panel', card, '', 'SynclockGlobalTopRow');
    const info = this.make('Panel', topRow, '', 'SynclockGlobalInfo');

    const title = this.make('Label', info, `SynclockGlobalTitle_${pack.packId}`, 'SynclockGlobalTitle');
    title.text = pack.name;
    title.hittest = false;

    const metaRow = this.make('Panel', info, '', 'SynclockGlobalMetaRow');
    const typeTag = this.make('Label', metaRow, '', 'SynclockTag');
    typeTag.text =
      pack.hasVisuals && pack.hasAudio
        ? 'SKIN + SFX'
        : pack.hasAudio
          ? 'AUDIO'
          : 'VISUAL';
    typeTag.hittest = false;

    const countTag = this.make('Label', metaRow, '', 'SynclockTag');
    countTag.text = `${pack.heroCount} HEROES`;
    countTag.hittest = false;

    const statusTag = this.make(
      'Label',
      metaRow,
      `SynclockGlobalStatus_${pack.packId}`,
      this.globalPackStatusClass(pack),
    );
    statusTag.text = this.globalPackStatusText(pack);
    statusTag.hittest = false;

    if (!pack.safetyOk) {
      const warnTag = this.make('Label', metaRow, '', 'SynclockTag SynclockTagWarn');
      warnTag.text = 'LOCAL ONLY';
      warnTag.hittest = false;
      this.bindTooltip(
        warnTag,
        `${pack.unsafeHeroCount} hero slice(s) exceeded online sync safety limits and will only play locally.`,
      );
    }

    const actions = this.make('Panel', topRow, '', 'SynclockGlobalActions');

    const enableBtn = this.make(
      'Button',
      actions,
      `SynclockGlobalOn_${pack.packId}`,
      'SynclockGlobalBtn SynclockGlobalBtnOn',
    );
    const enableLbl = this.make('Label', enableBtn, `SynclockGlobalOnLbl_${pack.packId}`, 'SynclockGlobalBtnLabel');
    enableLbl.text = isPartial ? 'All On' : 'Enable All';
    enableLbl.hittest = false;
    enableBtn.style.visibility = isAllOn ? 'collapse' : 'visible';
    enableBtn.SetPanelEvent('onactivate', () => {
      this.sendOrWarn(
        { cmd: 'select_global_pack', packId: pack.packId, enabled: true },
        pack.hasAudio && !pack.hasVisuals
          ? `${pack.name} enabled live across ${pack.heroCount} heroes!`
          : `${pack.name} enabled across ${pack.heroCount} heroes`,
      );
    });

    const disableBtn = this.make(
      'Button',
      actions,
      `SynclockGlobalOff_${pack.packId}`,
      'SynclockGlobalBtn SynclockGlobalBtnOff',
    );
    const disableLbl = this.make('Label', disableBtn, `SynclockGlobalOffLbl_${pack.packId}`, 'SynclockGlobalBtnLabel');
    disableLbl.text = isPartial ? 'All Off' : 'Disable All';
    disableLbl.hittest = false;
    disableBtn.style.visibility = isAllOn || isPartial ? 'visible' : 'collapse';
    disableBtn.SetPanelEvent('onactivate', () => {
      this.sendOrWarn(
        { cmd: 'select_global_pack', packId: pack.packId, enabled: false },
        pack.hasAudio && !pack.hasVisuals
          ? `${pack.name} disabled live across all heroes`
          : `${pack.name} disabled across all heroes`,
      );
    });

    if (pack.hasVisuals && pack.hasAudio) {
      const slotRow = this.make('Panel', card, '', 'SynclockGlobalSlotRow');

      const skinOn = pack.activeSkinCount > 0;
      const skinBtn = this.make(
        'Button',
        slotRow,
        `SynclockGlobalSkin_${pack.packId}`,
        `SynclockMiniToggle${skinOn ? ' SynclockOn' : ''}`,
      );
      const skinLbl = this.make('Label', skinBtn, `SynclockGlobalSkinLbl_${pack.packId}`, 'SynclockMiniToggleLabel');
      skinLbl.text = skinOn ? `Visuals: ${pack.activeSkinCount}/${pack.heroCount}` : 'Visuals: Off';
      skinLbl.hittest = false;
      skinBtn.SetPanelEvent('onactivate', () => {
        const cur = this.bridge.getState().globalPacks.find((p) => p.packId === pack.packId) ?? pack;
        const turnOn = cur.activeSkinCount < cur.heroCount;
        this.sendOrWarn(
          { cmd: 'select_global_pack', packId: pack.packId, enabled: turnOn, slot: 'skin' },
          turnOn ? `${pack.name} visuals enabled` : `${pack.name} visuals disabled`,
        );
      });

      const audioOn = pack.activeAudioCount > 0;
      const audioBtn = this.make(
        'Button',
        slotRow,
        `SynclockGlobalAudio_${pack.packId}`,
        `SynclockMiniToggle${audioOn ? ' SynclockOn' : ''}`,
      );
      const audioLbl = this.make('Label', audioBtn, `SynclockGlobalAudioLbl_${pack.packId}`, 'SynclockMiniToggleLabel');
      audioLbl.text = audioOn ? `Audio: ${pack.activeAudioCount}/${pack.heroCount}` : 'Audio: Off';
      audioLbl.hittest = false;
      audioBtn.SetPanelEvent('onactivate', () => {
        const cur = this.bridge.getState().globalPacks.find((p) => p.packId === pack.packId) ?? pack;
        const turnOn = cur.activeAudioCount < cur.heroCount;
        this.sendOrWarn(
          { cmd: 'select_global_pack', packId: pack.packId, enabled: turnOn, slot: 'audio' },
          turnOn ? `${pack.name} audio enabled live!` : `${pack.name} audio disabled live`,
        );
      });
    }
  }

  private globalPackStatusText(pack: GlobalPackState): string {
    if (pack.activeHeroCount <= 0) return 'OFF';
    if (pack.activeHeroCount >= pack.heroCount) return 'ALL ON';
    return `${pack.activeHeroCount}/${pack.heroCount} ON`;
  }

  private globalPackStatusClass(pack: GlobalPackState): string {
    if (pack.activeHeroCount <= 0) return 'SynclockTag';
    if (pack.activeHeroCount >= pack.heroCount) return 'SynclockTag SynclockTagGood';
    return 'SynclockTag SynclockTagWarn';
  }

  private patchGlobalPacksInPlace(
    body: PanoramaPanel,
    state: StateSnapshot,
    packs: readonly GlobalPackState[],
    moddedCount: number,
  ): void {
    const globalLbl = body.FindChildTraverse('SynclockFilterLbl_global');
    if (isPanelValid(globalLbl)) {
      globalLbl.text = packs.length > 0 ? `Global (${packs.length})` : 'Global';
    }
    const moddedLbl = body.FindChildTraverse('SynclockFilterLbl_modded');
    if (isPanelValid(moddedLbl)) moddedLbl.text = `Modded (${moddedCount})`;
    const allLbl = body.FindChildTraverse('SynclockFilterLbl_all');
    if (isPanelValid(allLbl)) allLbl.text = `All (${state.localHeroes.length})`;
    setFlag(body.FindChildTraverse('SynclockFilterBtn_global'), 'SynclockSelected', true);
    setFlag(body.FindChildTraverse('SynclockFilterBtn_modded'), 'SynclockSelected', false);
    setFlag(body.FindChildTraverse('SynclockFilterBtn_all'), 'SynclockSelected', false);
    this.patchSkinReloadBanner(body, state);

    for (const pack of packs) {
      const isAllOn = pack.activeHeroCount >= pack.heroCount && pack.heroCount > 0;
      const isPartial = pack.activeHeroCount > 0 && pack.activeHeroCount < pack.heroCount;
      const card = body.FindChildTraverse(`SynclockGlobalCard_${pack.packId}`);
      setFlag(card, 'SynclockGlobalAllOn', isAllOn);
      setFlag(card, 'SynclockGlobalPartial', isPartial);

      const statusTag = body.FindChildTraverse(`SynclockGlobalStatus_${pack.packId}`);
      if (isPanelValid(statusTag)) {
        statusTag.text = this.globalPackStatusText(pack);
        setFlag(statusTag, 'SynclockTagGood', isAllOn);
        setFlag(statusTag, 'SynclockTagWarn', isPartial);
      }

      const onBtn = body.FindChildTraverse(`SynclockGlobalOn_${pack.packId}`);
      if (isPanelValid(onBtn)) onBtn.style.visibility = isAllOn ? 'collapse' : 'visible';
      const onLbl = body.FindChildTraverse(`SynclockGlobalOnLbl_${pack.packId}`);
      if (isPanelValid(onLbl)) onLbl.text = isPartial ? 'All On' : 'Enable All';

      const offBtn = body.FindChildTraverse(`SynclockGlobalOff_${pack.packId}`);
      if (isPanelValid(offBtn)) offBtn.style.visibility = isAllOn || isPartial ? 'visible' : 'collapse';
      const offLbl = body.FindChildTraverse(`SynclockGlobalOffLbl_${pack.packId}`);
      if (isPanelValid(offLbl)) offLbl.text = isPartial ? 'All Off' : 'Disable All';

      if (pack.hasVisuals && pack.hasAudio) {
        const skinOn = pack.activeSkinCount > 0;
        setFlag(body.FindChildTraverse(`SynclockGlobalSkin_${pack.packId}`), 'SynclockOn', skinOn);
        const skinLbl = body.FindChildTraverse(`SynclockGlobalSkinLbl_${pack.packId}`);
        if (isPanelValid(skinLbl)) {
          skinLbl.text = skinOn ? `Visuals: ${pack.activeSkinCount}/${pack.heroCount}` : 'Visuals: Off';
        }
        const audioOn = pack.activeAudioCount > 0;
        setFlag(body.FindChildTraverse(`SynclockGlobalAudio_${pack.packId}`), 'SynclockOn', audioOn);
        const audioLbl = body.FindChildTraverse(`SynclockGlobalAudioLbl_${pack.packId}`);
        if (isPanelValid(audioLbl)) {
          audioLbl.text = audioOn ? `Audio: ${pack.activeAudioCount}/${pack.heroCount}` : 'Audio: Off';
        }
      }
    }
  }

  private buildHeroPortraitTile(
    parent: PanoramaPanel,
    state: StateSnapshot,
    hero: LocalHeroState,
    isCurrentHero: boolean,
  ): void {
    const hasSkin = hero.activeSkinModId !== null;
    const hasAudio = hero.activeAudioModId !== null;
    const isActive = hasSkin || hasAudio;
    const hasAnyInstalled = hero.installedMods.length > 0;

    const cls = [
      'SynclockHeroTile',
      isCurrentHero ? 'SynclockCurrentHero' : '',
      isActive ? 'SynclockTileActive' : '',
      !hasAnyInstalled ? 'SynclockTileEmpty' : '',
    ]
      .filter(Boolean)
      .join(' ');

    const tile = this.make('Button', parent, `SynclockHeroTile_${hero.slug}`, cls);

    const img = this.make('Image', tile, `SynclockHeroImg_${hero.slug}`, 'SynclockHeroPortraitImg');
    img.hittest = false;
    try {
      const src = portraitImageForHero(hero.slug, state.localHeroes);
      if (img.SetImage) img.SetImage(src);
      if (img.SetScaling) img.SetScaling('stretch-to-cover-preserve-aspect');
    } catch {
      // ignore mock or image errors
    }

    const scrim = this.make('Panel', tile, '', 'SynclockHeroTileScrim');
    scrim.hittest = false;

    const namePlate = this.make('Label', tile, `SynclockTileName_${hero.slug}`, 'SynclockTileName');
    namePlate.text = hero.displayName;
    namePlate.hittest = false;

    const badge = this.make(
      'Label',
      tile,
      `SynclockTileBadge_${hero.slug}`,
      this.tileBadgeClass(hasSkin, hasAudio, hero.installedMods.length),
    );
    badge.text = this.tileBadgeText(hasSkin, hasAudio, hero.installedMods.length);
    badge.hittest = false;
    badge.style.visibility = badge.text ? 'visible' : 'collapse';

    const nowBadge = this.make('Label', tile, `SynclockTileNow_${hero.slug}`, 'SynclockTileNow');
    nowBadge.text = 'NOW';
    nowBadge.hittest = false;
    nowBadge.style.visibility = isCurrentHero ? 'visible' : 'collapse';

    tile.SetPanelEvent('onactivate', () => {
      try {
        this.api.DispatchEvent('CitadelUIHideTextTooltip', tile);
      } catch {
        // ignore
      }
      this.selectHeroDetail(hero.slug);
    });
    tile.SetPanelEvent('onmouseover', () => {
      const latest = this.bridge.getState().localHeroes.find((h) => h.slug === hero.slug) ?? hero;
      const tip = this.formatHeroTooltip(latest);
      try {
        this.api.DispatchEvent('CitadelUIShowTextTooltip', tile, tip);
      } catch {
        // ignore
      }
    });
    tile.SetPanelEvent('onmouseout', () => {
      try {
        this.api.DispatchEvent('CitadelUIHideTextTooltip', tile);
      } catch {
        // ignore
      }
    });
  }

  private patchSoloGridInPlace(
    body: PanoramaPanel,
    state: StateSnapshot,
    visible: readonly LocalHeroState[],
    moddedCount: number,
    filter: SoloHeroFilter,
  ): void {
    const globalLbl = body.FindChildTraverse('SynclockFilterLbl_global');
    if (isPanelValid(globalLbl)) {
      globalLbl.text =
        state.globalPacks.length > 0 ? `Global (${state.globalPacks.length})` : 'Global';
    }
    const moddedLbl = body.FindChildTraverse('SynclockFilterLbl_modded');
    if (isPanelValid(moddedLbl)) moddedLbl.text = `Modded (${moddedCount})`;
    const allLbl = body.FindChildTraverse('SynclockFilterLbl_all');
    if (isPanelValid(allLbl)) allLbl.text = `All (${state.localHeroes.length})`;
    const jumpText = body.FindChildTraverse('SynclockGlobalJumpText');
    if (isPanelValid(jumpText) && state.globalPacks.length > 0) {
      jumpText.text = this.formatGlobalBannerText(state.globalPacks);
    }
    setFlag(body.FindChildTraverse('SynclockFilterBtn_global'), 'SynclockSelected', filter === 'global');
    setFlag(body.FindChildTraverse('SynclockFilterBtn_modded'), 'SynclockSelected', filter === 'modded');
    setFlag(body.FindChildTraverse('SynclockFilterBtn_all'), 'SynclockSelected', filter === 'all');
    this.patchSkinReloadBanner(body, state);

    const activeSlug = state.matchState.localHeroSlug;
    for (const hero of visible) {
      const hasSkin = hero.activeSkinModId !== null;
      const hasAudio = hero.activeAudioModId !== null;
      const isCurrentHero = hero.slug === activeSlug;
      const tile = body.FindChildTraverse(`SynclockHeroTile_${hero.slug}`);
      setFlag(tile, 'SynclockCurrentHero', isCurrentHero);
      setFlag(tile, 'SynclockTileActive', hasSkin || hasAudio);
      setFlag(tile, 'SynclockTileEmpty', hero.installedMods.length === 0);

      const badge = body.FindChildTraverse(`SynclockTileBadge_${hero.slug}`);
      if (isPanelValid(badge)) {
        const text = this.tileBadgeText(hasSkin, hasAudio, hero.installedMods.length);
        badge.text = text;
        badge.style.visibility = text ? 'visible' : 'collapse';
        setFlag(badge, 'SynclockTileBadgeActive', hasSkin || hasAudio);
        setFlag(badge, 'SynclockTileBadgeAudio', !hasSkin && hasAudio);
      }
      const nowBadge = body.FindChildTraverse(`SynclockTileNow_${hero.slug}`);
      if (isPanelValid(nowBadge)) {
        nowBadge.style.visibility = isCurrentHero ? 'visible' : 'collapse';
      }
    }
  }

  private formatSkinHintText(state: StateSnapshot): string {
    if (state.mountMode === 'direct') {
      return 'Direct-file mode: skin changes apply after restarting Deadlock.';
    }
    return state.matchState.canQuickReloadSkin
      ? 'Applies on next map load — click Apply Skin Now above to reload (~1s).'
      : 'Applies on next match or map load.';
  }

  private renderSoloDetail(body: PanoramaPanel, state: StateSnapshot, hero: LocalHeroState): void {
    const visualMods = hero.installedMods.filter((m) => m.hasVisuals);
    const audioMods = hero.installedMods.filter((m) => m.hasAudio);
    const structureKey = [
      'detail',
      hero.slug,
      state.mountMode ?? '',
      visualMods
        .map((m) => `${m.id}:${m.skinSafetyOk ?? m.safetyOk ? 1 : 0}:${m.corrupt ? 1 : 0}`)
        .join(','),
      audioMods
        .map((m) => `${m.id}:${m.audioSafetyOk ?? m.safetyOk ? 1 : 0}:${m.corrupt ? 1 : 0}`)
        .join(','),
    ].join('|');

    if (this.soloRenderKey === structureKey) {
      this.patchSoloDetailInPlace(body, state, hero, visualMods, audioMods);
      return;
    }

    this.soloRenderKey = structureKey;
    body.RemoveAndDeleteChildren?.();

    const isCurrentHero = state.matchState.localHeroSlug === hero.slug;

    // Header: Back button + 1-click Reset to Default button
    const topBar = this.make('Panel', body, 'SynclockDetailTop', 'SynclockDetailTop');
    const backBtn = this.make('Button', topBar, 'SynclockBackBtn', 'SynclockBackBtn');
    const backLbl = this.make('Label', backBtn, '', 'SynclockBackLabel');
    backLbl.text = '< All Heroes';
    backLbl.hittest = false;
    backBtn.SetPanelEvent('onactivate', () => this.selectHeroDetail(null));

    const spacer = this.make('Panel', topBar, '', 'SynclockFlexSpacer');
    spacer.hittest = false;

    const hasAnyActive = hero.activeSkinModId !== null || hero.activeAudioModId !== null;
    const resetBtn = this.make('Button', topBar, `SynclockResetHero_${hero.slug}`, 'SynclockResetBtn');
    resetBtn.style.visibility = hasAnyActive ? 'visible' : 'collapse';
    const resetLbl = this.make('Label', resetBtn, '', 'SynclockResetLabel');
    resetLbl.text = 'Reset to Default';
    resetLbl.hittest = false;
    resetBtn.SetPanelEvent('onactivate', () => {
      this.sendOrWarn(
        { cmd: 'select_local_mod', heroSlug: hero.slug, modId: null, slot: 'both' },
        'Reset to default hero & sounds',
      );
    });

    const header = this.make(
      'Panel',
      body,
      `SynclockDetailHeader_${hero.slug}`,
      `SynclockDetailHeader${isCurrentHero ? ' SynclockCurrentHero' : ''}`,
    );

    const portraitWrap = this.make('Panel', header, '', 'SynclockDetailPortraitWrap');
    portraitWrap.hittest = false;
    const portrait = this.make('Image', portraitWrap, `SynclockDetailImg_${hero.slug}`, 'SynclockDetailPortrait');
    portrait.hittest = false;
    try {
      const src = portraitImageForHero(hero.slug, state.localHeroes);
      if (portrait.SetImage) portrait.SetImage(src);
      if (portrait.SetScaling) portrait.SetScaling('stretch-to-cover-preserve-aspect');
    } catch {
      // ignore
    }

    const meta = this.make('Panel', header, '', 'SynclockDetailMeta');
    const nameRow = this.make('Panel', meta, '', 'SynclockDetailNameRow');
    const nameLbl = this.make('Label', nameRow, 'SynclockDetailHeroName', 'SynclockDetailHeroName');
    nameLbl.text = hero.displayName;
    nameLbl.hittest = false;

    const playingTag = this.make('Label', nameRow, 'SynclockDetailPlayingTag', 'SynclockTag');
    playingTag.text = 'PLAYING';
    playingTag.hittest = false;
    playingTag.style.visibility = isCurrentHero ? 'visible' : 'collapse';

    const summaryLbl = this.make('Label', meta, 'SynclockDetailSummary', 'SynclockDetailSummary');
    summaryLbl.text = this.formatHeroActiveSummary(hero);
    summaryLbl.hittest = false;

    this.buildSkinReloadBanner(body, state);

    // Slot 1: Skin (3D Model / Materials)
    this.buildSlotSection(
      body,
      hero,
      'skin',
      'Skin (3D Model)',
      this.formatSkinHintText(state),
      visualMods,
      hero.activeSkinModId,
    );

    // Slot 2: Audio / SFX (Ability / Weapon / VO)
    this.buildSlotSection(
      body,
      hero,
      'audio',
      'Audio & Voice (SFX)',
      'Switches live immediately — no restart needed.',
      audioMods,
      hero.activeAudioModId,
    );

    // Per-hero sync shortcuts right inside the hero detail view
    const syncRow = this.make('Panel', body, `SynclockDetailSync_${hero.slug}`, 'SynclockDetailSyncRow');
    const syncTitle = this.make('Label', syncRow, '', 'SynclockDetailSyncLabel');
    syncTitle.text = 'Match Sharing';
    syncTitle.hittest = false;

    const shareEnabled =
      hero.slug in state.settings.perHeroShare
        ? state.settings.perHeroShare[hero.slug]
        : hero.shareEnabled;
    const preferLocal =
      hero.slug in state.settings.perHeroPreferLocal
        ? state.settings.perHeroPreferLocal[hero.slug]
        : hero.preferLocal;

    const shareBtn = this.make(
      'Button',
      syncRow,
      `SynclockDetailShare_${hero.slug}`,
      `SynclockMiniToggle${shareEnabled ? ' SynclockOn' : ''}`,
    );
    const shareLbl = this.make('Label', shareBtn, `SynclockDetailShareLbl_${hero.slug}`, 'SynclockMiniToggleLabel');
    shareLbl.text = shareEnabled ? 'Share Mine: On' : 'Share Mine: Off';
    shareLbl.hittest = false;
    shareBtn.SetPanelEvent('onactivate', () => {
      const cur = this.bridge.getState();
      const curVal =
        hero.slug in cur.settings.perHeroShare
          ? cur.settings.perHeroShare[hero.slug]
          : hero.shareEnabled;
      this.patchSettings({ perHeroShare: { [hero.slug]: !curVal } });
    });
    this.bindTooltip(
      shareBtn,
      'Let other Synclock players in your match see and hear your mod for this hero.',
    );

    const localBtn = this.make(
      'Button',
      syncRow,
      `SynclockDetailPreferLocal_${hero.slug}`,
      `SynclockMiniToggle${preferLocal ? ' SynclockOn' : ''}`,
    );
    const localLbl = this.make('Label', localBtn, `SynclockDetailPreferLocalLbl_${hero.slug}`, 'SynclockMiniToggleLabel');
    localLbl.text = preferLocal ? 'Keep Mine: On' : 'Keep Mine: Off';
    localLbl.hittest = false;
    localBtn.SetPanelEvent('onactivate', () => {
      const cur = this.bridge.getState();
      const curVal =
        hero.slug in cur.settings.perHeroPreferLocal
          ? cur.settings.perHeroPreferLocal[hero.slug]
          : hero.preferLocal;
      this.patchSettings({ perHeroPreferLocal: { [hero.slug]: !curVal } });
    });
    this.bindTooltip(
      localBtn,
      "Always show your own mod on this hero instead of another player's mod.",
    );
  }

  private buildSlotSection(
    parent: PanoramaPanel,
    hero: LocalHeroState,
    slot: ModSlot,
    heading: string,
    subtitle: string,
    mods: readonly InstalledModInfo[],
    activeModId: string | null,
  ): void {
    const title = this.make('Label', parent, `SynclockSlotTitle_${slot}`, 'SynclockSectionTitle');
    title.text = heading;
    title.hittest = false;

    const hint = this.make('Label', parent, `SynclockSlotHint_${slot}`, 'SynclockSectionHint');
    hint.text = subtitle;
    hint.hittest = false;

    const list = this.make('Panel', parent, `SynclockSlotList_${slot}`, 'SynclockModList');
    const prefix = slot === 'skin' ? 'SynclockSkinBtn' : 'SynclockAudioBtn';
    const vanillaLabel = slot === 'skin' ? 'Default Skin' : 'Default Sounds';

    const vanillaBtn = this.make(
      'Button',
      list,
      `${prefix}_${hero.slug}_vanilla`,
      `SynclockModBtn${activeModId === null ? ' SynclockSelected' : ''}`,
    );
    const vanillaName = this.make('Label', vanillaBtn, '', 'SynclockModName');
    vanillaName.text = vanillaLabel;
    vanillaName.hittest = false;
    const vanillaActive = this.make(
      'Label',
      vanillaBtn,
      `${prefix}_act_${hero.slug}_vanilla`,
      'SynclockActivePill',
    );
    vanillaActive.text = 'ACTIVE';
    vanillaActive.hittest = false;
    vanillaActive.style.visibility = activeModId === null ? 'visible' : 'collapse';
    vanillaBtn.SetPanelEvent('onactivate', () => {
      this.sendOrWarn(
        { cmd: 'select_local_mod', heroSlug: hero.slug, modId: null, slot },
        slot === 'skin'
          ? 'Default skin — applies on next map load'
          : 'Default sounds restored live!',
      );
    });

    if (mods.length === 0) {
      const noneLbl = this.make('Label', list, `SynclockSlotNone_${slot}`, 'SynclockSlotEmpty');
      noneLbl.text =
        slot === 'skin'
          ? 'No skin mods installed for this hero yet.'
          : 'No sound or voice packs installed for this hero yet.';
      noneLbl.hittest = false;
      return;
    }

    for (const mod of mods) {
      const selected = activeModId === mod.id;
      const isCorrupt = mod.corrupt === true;
      const slotSafe =
        slot === 'skin' ? (mod.skinSafetyOk ?? mod.safetyOk) : (mod.audioSafetyOk ?? mod.safetyOk);
      const isLocalOnly = !isCorrupt && !slotSafe;
      const cls = `SynclockModBtn${selected ? ' SynclockSelected' : ''}${isCorrupt ? ' SynclockUnsafe' : ''}`;
      const btn = this.make('Button', list, `${prefix}_${hero.slug}_${mod.id}`, cls);

      const modLbl = this.make('Label', btn, '', 'SynclockModName');
      modLbl.text = mod.name;
      modLbl.hittest = false;

      if ((mod.packHeroCount ?? 1) >= 2) {
        const t = this.make('Label', btn, '', 'SynclockTag');
        t.text = `GLOBAL · ${mod.packHeroCount}H`;
        t.hittest = false;
      }
      if (mod.hasVisuals && mod.hasAudio) {
        const t = this.make('Label', btn, '', 'SynclockTag');
        t.text = 'SKIN + SFX';
        t.hittest = false;
      }
      if (mod.nsfw) {
        const t = this.make('Label', btn, '', 'SynclockTag SynclockTagWarn');
        t.text = 'NSFW';
        t.hittest = false;
      }
      if (isCorrupt) {
        const t = this.make('Label', btn, `${prefix}_blk_${hero.slug}_${mod.id}`, 'SynclockTag SynclockTagDanger');
        t.text = 'BLOCKED';
        t.hittest = false;
      } else if (isLocalOnly) {
        const t = this.make('Label', btn, `${prefix}_loc_${hero.slug}_${mod.id}`, 'SynclockTag SynclockTagWarn');
        t.text = 'LOCAL ONLY';
        t.hittest = false;
      }

      const activePill = this.make(
        'Label',
        btn,
        `${prefix}_act_${hero.slug}_${mod.id}`,
        'SynclockActivePill',
      );
      activePill.text = 'ACTIVE';
      activePill.hittest = false;
      activePill.style.visibility = selected ? 'visible' : 'collapse';

      btn.SetPanelEvent('onactivate', () => {
        if (isCorrupt) {
          this.flashNotice(
            mod.safetyReason
              ? `Blocked: ${mod.safetyReason}`
              : 'Blocked by safety check (corrupt or unsupported asset)',
          );
          return;
        }
        const okNotice = isLocalOnly
          ? `${mod.name} active locally (not synced${mod.safetyReason ? `: ${mod.safetyReason}` : ''})`
          : slot === 'skin'
            ? `${mod.name} queued — applies on next map load`
            : `${mod.name} active live!`;
        this.sendOrWarn({ cmd: 'select_local_mod', heroSlug: hero.slug, modId: mod.id, slot }, okNotice);
      });
    }
  }

  private patchSoloDetailInPlace(
    body: PanoramaPanel,
    state: StateSnapshot,
    hero: LocalHeroState,
    visualMods: readonly InstalledModInfo[],
    audioMods: readonly InstalledModInfo[],
  ): void {
    const isCurrentHero = state.matchState.localHeroSlug === hero.slug;
    const hasAnyActive = hero.activeSkinModId !== null || hero.activeAudioModId !== null;
    const resetBtn = body.FindChildTraverse(`SynclockResetHero_${hero.slug}`);
    if (isPanelValid(resetBtn)) resetBtn.style.visibility = hasAnyActive ? 'visible' : 'collapse';

    setFlag(body.FindChildTraverse(`SynclockDetailHeader_${hero.slug}`), 'SynclockCurrentHero', isCurrentHero);
    const playingTag = body.FindChildTraverse('SynclockDetailPlayingTag');
    if (isPanelValid(playingTag)) playingTag.style.visibility = isCurrentHero ? 'visible' : 'collapse';
    const summaryLbl = body.FindChildTraverse('SynclockDetailSummary');
    if (isPanelValid(summaryLbl)) summaryLbl.text = this.formatHeroActiveSummary(hero);
    this.patchSkinReloadBanner(body, state);
    const skinHint = body.FindChildTraverse('SynclockSlotHint_skin');
    if (isPanelValid(skinHint)) {
      skinHint.text = this.formatSkinHintText(state);
    }

    const setRowActive = (prefix: string, idSuffix: string, active: boolean): void => {
      setFlag(body.FindChildTraverse(`${prefix}_${hero.slug}_${idSuffix}`), 'SynclockSelected', active);
      const pill = body.FindChildTraverse(`${prefix}_act_${hero.slug}_${idSuffix}`);
      if (isPanelValid(pill)) pill.style.visibility = active ? 'visible' : 'collapse';
    };

    setRowActive('SynclockSkinBtn', 'vanilla', hero.activeSkinModId === null);
    for (const mod of visualMods) {
      setRowActive('SynclockSkinBtn', mod.id, hero.activeSkinModId === mod.id);
    }

    setRowActive('SynclockAudioBtn', 'vanilla', hero.activeAudioModId === null);
    for (const mod of audioMods) {
      setRowActive('SynclockAudioBtn', mod.id, hero.activeAudioModId === mod.id);
    }

    const shareEnabled =
      hero.slug in state.settings.perHeroShare
        ? state.settings.perHeroShare[hero.slug]
        : hero.shareEnabled;
    const preferLocal =
      hero.slug in state.settings.perHeroPreferLocal
        ? state.settings.perHeroPreferLocal[hero.slug]
        : hero.preferLocal;
    setFlag(body.FindChildTraverse(`SynclockDetailShare_${hero.slug}`), 'SynclockOn', shareEnabled);
    const shareLbl = body.FindChildTraverse(`SynclockDetailShareLbl_${hero.slug}`);
    if (isPanelValid(shareLbl)) shareLbl.text = shareEnabled ? 'Share Mine: On' : 'Share Mine: Off';
    setFlag(body.FindChildTraverse(`SynclockDetailPreferLocal_${hero.slug}`), 'SynclockOn', preferLocal);
    const localLbl = body.FindChildTraverse(`SynclockDetailPreferLocalLbl_${hero.slug}`);
    if (isPanelValid(localLbl)) localLbl.text = preferLocal ? 'Keep Mine: On' : 'Keep Mine: Off';
  }

  private skinReloadBannerVisible(state: StateSnapshot): boolean {
    return (
      !this.isOffline() &&
      !state.matchState.inMatch &&
      state.matchState.canQuickReloadSkin &&
      state.matchState.pendingSkinReload
    );
  }

  private formatSkinReloadText(state: StateSnapshot): string {
    const place = state.matchState.currentMap === 'dl_hideout' ? 'Hideout' : 'Sandbox';
    return `New skin ready — reload ${place} (~1s) to see it now.`;
  }

  private buildSkinReloadBanner(body: PanoramaPanel, state: StateSnapshot): void {
    const banner = this.make('Panel', body, 'SynclockSkinReloadBanner', 'SynclockSkinReloadBanner');
    banner.style.visibility = this.skinReloadBannerVisible(state) ? 'visible' : 'collapse';

    const txt = this.make('Label', banner, 'SynclockSkinReloadText', 'SynclockSkinReloadText');
    txt.text = this.formatSkinReloadText(state);
    txt.hittest = false;

    const btn = this.make('Button', banner, 'SynclockApplySkinNowBtn', 'SynclockSkinReloadBtn');
    const lbl = this.make('Label', btn, 'SynclockApplySkinNowLbl', 'SynclockSkinReloadBtnLabel');
    lbl.text = 'Apply Skin Now';
    lbl.hittest = false;
    btn.SetPanelEvent('onactivate', () => this.triggerQuickSkinReload(this.bridge.getState()));
    this.bindTooltip(
      btn,
      'Reloads your local solo Hideout or Sandbox (~1-2s) so the new 3D skin appears immediately. Never active in online matches or parties.',
    );
  }

  private patchSkinReloadBanner(body: PanoramaPanel, state: StateSnapshot): void {
    const banner = body.FindChildTraverse('SynclockSkinReloadBanner');
    if (isPanelValid(banner)) {
      banner.style.visibility = this.skinReloadBannerVisible(state) ? 'visible' : 'collapse';
    }
    const txt = body.FindChildTraverse('SynclockSkinReloadText');
    if (isPanelValid(txt)) {
      txt.text = this.formatSkinReloadText(state);
    }
  }

  private triggerQuickSkinReload(state: StateSnapshot): void {
    if (state.matchState.inMatch || !state.matchState.canQuickReloadSkin) return;
    const map = state.matchState.currentMap;
    if (map !== 'dl_hideout' && map !== 'new_player_basics' && map !== 'hero_testing') return;
    this.close();
    try {
      if (map === 'new_player_basics') {
        this.api.DispatchEvent('CitadelStartHeroTesting', false);
      } else {
        this.api.DispatchEvent('CitadelConCommand', 'gameui_hide');
        this.api.DispatchEvent('CitadelConCommand', `map ${map}`);
      }
    } catch (err) {
      this.safeMsg(`[Synclock] quick skin reload error: ${String(err)}`);
    }
  }

  private tileBadgeText(hasSkin: boolean, hasAudio: boolean, installedCount: number): string {
    if (hasSkin && hasAudio) return 'BOTH';
    if (hasSkin) return 'SKIN';
    if (hasAudio) return 'SFX';
    if (installedCount > 0) return `+${installedCount}`;
    return '';
  }

  private tileBadgeClass(hasSkin: boolean, hasAudio: boolean, installedCount: number): string {
    if (hasSkin) return 'SynclockTileBadge SynclockTileBadgeActive';
    if (hasAudio) return 'SynclockTileBadge SynclockTileBadgeActive SynclockTileBadgeAudio';
    if (installedCount > 0) return 'SynclockTileBadge';
    return 'SynclockTileBadge';
  }

  private formatHeroActiveSummary(hero: LocalHeroState): string {
    const skinMod = hero.installedMods.find((m) => m.id === hero.activeSkinModId) ?? null;
    const audioMod = hero.installedMods.find((m) => m.id === hero.activeAudioModId) ?? null;
    return `Skin: ${skinMod ? skinMod.name : 'Default'}  ·  SFX: ${audioMod ? audioMod.name : 'Default'}`;
  }

  private formatHeroTooltip(hero: LocalHeroState): string {
    return `${hero.displayName} — ${this.formatHeroActiveSummary(hero)}`;
  }

  private bindTooltip(panel: PanoramaPanel, text: string): void {
    panel.SetPanelEvent('onmouseover', () => {
      try {
        this.api.DispatchEvent('CitadelUIShowTextTooltip', panel, text);
      } catch {
        // ignore
      }
    });
    panel.SetPanelEvent('onmouseout', () => {
      try {
        this.api.DispatchEvent('CitadelUIHideTextTooltip', panel);
      } catch {
        // ignore
      }
    });
  }

  private scrollBodiesToTop(): void {
    const bodies = this.drawer?.FindChildTraverse('SynclockBodies');
    if (isPanelValid(bodies)) {
      try {
        bodies.ScrollToTop?.();
      } catch {
        // ignore
      }
    }
  }

  private renderMatchTab(state: StateSnapshot): void {
    const body = this.drawer?.FindChildTraverse('SynclockTabBody_match');
    if (!isPanelValid(body)) return;
    body.RemoveAndDeleteChildren?.();

    const ms = state.matchState;
    const meta = this.make('Panel', body, 'SynclockMatchMeta', 'SynclockMatchMeta');
    const lbl = this.make('Label', meta, '', 'SynclockMatchLabel');
    lbl.text = ms.inMatch
      ? ms.matchId
        ? `Match #${ms.matchId}`
        : 'In Match'
      : 'In Hideout';
    lbl.hittest = false;

    const count = this.make('Label', meta, '', 'SynclockMatchCount');
    count.text = `${ms.peers.length} ${ms.peers.length === 1 ? 'Player' : 'Players'}`;
    count.hittest = false;

    const missedCount = ms.peers.filter((p) => p.missedWindow).length;
    if (ms.inMatch && missedCount > 0) {
      const box = this.make('Panel', body, 'SynclockReconnectBox', 'SynclockReconnectBox');
      const desc = this.make('Label', box, '', 'SynclockReconnectText');
      desc.text =
        missedCount === 1
          ? "1 player's mod finished downloading after the map loaded. Disconnect and click Rejoin to see their skin."
          : `${missedCount} players' mods finished downloading after the map loaded. Disconnect and click Rejoin to see their skins.`;
      desc.hittest = false;

      const btn = this.make(
        'Button',
        box,
        'SynclockReconnectBtn',
        `SynclockReconnectBtn${this.reconnectArmed ? ' SynclockArmed' : ''}`,
      );
      const btnLbl = this.make('Label', btn, 'SynclockReconnectBtnLabel', 'SynclockReconnectBtnLabel');
      btnLbl.text = this.reconnectArmed ? 'Click Again to Disconnect' : 'Disconnect & Reload Skins';
      btnLbl.hittest = false;
      btn.SetPanelEvent('onactivate', () => this.onReconnectClick());
    }

    if (!ms.inMatch) {
      const box = this.make('Panel', body, 'SynclockMatchEmpty', 'SynclockEmptyCard');
      const title = this.make('Label', box, '', 'SynclockEmptyTitle');
      title.text = 'Not in a match';
      title.hittest = false;
      const desc = this.make('Label', box, '', 'SynclockEmptyDesc');
      desc.text =
        'Join a match to see other Synclock players here. You can allow friends, hide skins, or mute sounds live.';
      desc.hittest = false;
      return;
    }

    if (ms.peers.length === 0) {
      const box = this.make('Panel', body, 'SynclockMatchEmpty', 'SynclockEmptyCard');
      const title = this.make('Label', box, '', 'SynclockEmptyTitle');
      title.text = 'No other Synclock players yet';
      title.hittest = false;
      const desc = this.make('Label', box, '', 'SynclockEmptyDesc');
      desc.text =
        'Players running Synclock in this match appear automatically as soon as they connect.';
      desc.hittest = false;
      return;
    }

    for (const peer of ms.peers) {
      this.buildPeerCard(body, peer, state.localHeroes);
    }
  }

  private buildPeerCard(
    parent: PanoramaPanel,
    peer: MatchPeerState,
    localHeroes: readonly LocalHeroState[],
  ): void {
    const card = this.make('Panel', parent, `SynclockPeer_${peer.peerId}`, 'SynclockPeerCard');

    const head = this.make('Panel', card, '', 'SynclockPeerHead');

    const portraitWrap = this.make('Panel', head, '', 'SynclockPeerPortraitWrap');
    portraitWrap.hittest = false;
    const portrait = this.make('Image', portraitWrap, `SynclockPeerImg_${peer.peerId}`, 'SynclockPeerPortrait');
    portrait.hittest = false;
    try {
      const src = portraitImageForHero(peer.heroSlug, localHeroes);
      if (portrait.SetImage) portrait.SetImage(src);
      if (portrait.SetScaling) portrait.SetScaling('stretch-to-cover-preserve-aspect');
    } catch {
      // ignore
    }

    const headText = this.make('Panel', head, '', 'SynclockPeerHeadText');
    const nameRow = this.make('Panel', headText, '', 'SynclockPeerNameRow');
    const name = this.make('Label', nameRow, '', 'SynclockPeerName');
    name.text = peer.playerName;
    name.hittest = false;

    const hero = this.make('Label', nameRow, '', 'SynclockPeerHero');
    hero.text = displayHeroName(peer.heroSlug, localHeroes);
    hero.hittest = false;

    const info = this.make('Panel', headText, '', 'SynclockPeerInfo');
    const modLbl = this.make('Label', info, '', 'SynclockPeerMod');
    modLbl.text = peer.modName ?? 'Default';
    modLbl.hittest = false;

    if (peer.missedWindow) {
      const missedTag = this.make('Label', info, '', 'SynclockTag SynclockTagWarn');
      missedTag.text = 'LATE';
      missedTag.hittest = false;
    }

    const statusCls =
      peer.status === 'Loaded'
        ? 'SynclockStatusBadge SynclockStatusLoaded'
        : peer.status === 'Blocked: Safety' ||
            peer.status === 'Blocked: Crash Quarantine' ||
            peer.status === 'Blocked: Unsafe URL' ||
            peer.status === 'Blocked: Oversized'
          ? 'SynclockStatusBadge SynclockStatusBlocked'
          : peer.status === 'Blocked: NSFW' ||
              peer.status === 'Blocked: Unverified Upload' ||
              peer.status === 'Downloading'
            ? 'SynclockStatusBadge SynclockStatusWarn'
            : 'SynclockStatusBadge';
    const badge = this.make('Label', info, '', statusCls);
    badge.text = friendlyPeerStatus(peer.status);
    badge.hittest = false;

    const needsTrust = !peer.trusted && peer.status === 'Blocked: Unverified Upload';
    if (needsTrust) {
      const hint = this.make('Label', card, '', 'SynclockPeerHint');
      hint.text = 'Custom mod not listed on GameBanana — click Allow to load it.';
      hint.hittest = false;
    }

    const actions = this.make('Panel', card, '', 'SynclockPeerActions');

    // Allow / Allowed friend button (unlocks custom uploads under default safe mode)
    const trustBtn = this.make(
      'Button',
      actions,
      `SynclockTrust_${peer.peerId}`,
      `SynclockActionBtn${
        peer.trusted
          ? ' SynclockActionTrusted'
          : needsTrust
            ? ' SynclockActionTrustPrompt'
            : ''
      }`,
    );
    const trustLbl = this.make('Label', trustBtn, '', 'SynclockActionLabel');
    trustLbl.text = peer.trusted ? 'Allowed' : 'Allow';
    trustLbl.hittest = false;
    trustBtn.SetPanelEvent('onactivate', () => {
      this.sendOrWarn(
        { cmd: 'set_peer_override', peerId: peer.peerId, trusted: !peer.trusted },
        peer.trusted ? 'Removed friend approval' : 'Approved — downloading mod...',
      );
    });
    this.bindTooltip(
      trustBtn,
      peer.trusted
        ? 'Click to stop auto-loading custom uploads from this player.'
        : 'Allow custom (non-GameBanana) mods from this player.',
    );

    // Hide Skin button
    const hideBtn = this.make(
      'Button',
      actions,
      `SynclockHide_${peer.peerId}`,
      `SynclockActionBtn${peer.hidden ? ' SynclockActionActive' : ''}`,
    );
    const hideLbl = this.make('Label', hideBtn, '', 'SynclockActionLabel');
    hideLbl.text = peer.hidden ? 'Show Skin' : 'Hide Skin';
    hideLbl.hittest = false;
    hideBtn.SetPanelEvent('onactivate', () => {
      this.sendOrWarn(
        { cmd: 'set_peer_override', peerId: peer.peerId, hidden: !peer.hidden },
        peer.hidden ? 'Showing player skin' : 'Hiding player skin',
      );
    });

    // Mute SFX button (live ConVar switch)
    const muteBtn = this.make(
      'Button',
      actions,
      `SynclockMute_${peer.peerId}`,
      `SynclockActionBtn${peer.muted ? ' SynclockActionActive' : ''}`,
    );
    const muteLbl = this.make('Label', muteBtn, '', 'SynclockActionLabel');
    muteLbl.text = peer.muted ? 'Unmute SFX' : 'Mute SFX';
    muteLbl.hittest = false;
    muteBtn.SetPanelEvent('onactivate', () => {
      this.sendOrWarn(
        { cmd: 'set_peer_override', peerId: peer.peerId, muted: !peer.muted },
        peer.muted ? 'Player sounds unmuted live' : 'Player sounds muted live',
      );
    });

    // Report NSFW button
    const hash = peer.sliceSha256 ?? '';
    const alreadyFlagged = Boolean(hash && this.flaggedHashes.has(hash));
    const canFlag = Boolean(hash) && !alreadyFlagged;
    const flagBtn = this.make(
      'Button',
      actions,
      `SynclockFlag_${peer.peerId}`,
      `SynclockActionBtn SynclockActionBtnLast SynclockActionDanger${!canFlag ? ' SynclockDisabled' : ''}`,
    );
    const flagLbl = this.make('Label', flagBtn, '', 'SynclockActionLabel');
    flagLbl.text = alreadyFlagged ? 'Reported' : 'Report NSFW';
    flagLbl.hittest = false;
    flagBtn.SetPanelEvent('onactivate', () => {
      if (!hash) {
        this.flashNotice('No synced mod to report');
        return;
      }
      if (this.flaggedHashes.has(hash)) return;
      if (this.sendOrWarn({ cmd: 'flag_mod', sliceSha256: hash, reason: 'nsfw' }, 'Reported as NSFW')) {
        this.flaggedHashes.add(hash);
        this.renderMatchTab(this.bridge.getState());
      }
    });
  }

  private renderSettingsTab(state: StateSnapshot): void {
    const body = this.drawer?.FindChildTraverse('SynclockTabBody_settings');
    if (!isPanelValid(body)) return;
    body.RemoveAndDeleteChildren?.();

    const s: SynclockSettings = state.settings;

    this.buildToggleRow(body, {
      id: 'SynclockSet_enabled',
      title: 'Enable Synclock',
      desc: 'Sync hero skins and sounds with other Synclock players in your matches.',
      value: s.enabled,
      isMaster: true,
      onToggle: (next) => this.patchSettings({ enabled: next }),
    });

    const safetyHdr = this.make('Label', body, 'SynclockSafetyHeader', 'SynclockSectionTitle');
    safetyHdr.text = 'Safety & Privacy';
    safetyHdr.hittest = false;

    this.buildToggleRow(body, {
      id: 'SynclockSet_hideNsfw',
      title: 'Hide NSFW Mods',
      desc: 'Block adult/NSFW mods automatically and show the default hero instead.',
      value: s.hideNsfw,
      onToggle: (next) => this.patchSettings({ hideNsfw: next }),
    });

    this.buildToggleRow(body, {
      id: 'SynclockSet_streamerSfwOnly',
      title: 'Streamer Mode (Verified Safe Only)',
      desc: 'Only load GameBanana mods verified safe for streams.',
      value: s.streamerSfwOnly,
      onToggle: (next) => this.patchSettings({ streamerSfwOnly: next }),
    });

    this.buildToggleRow(body, {
      id: 'SynclockSet_allowStrangerUploads',
      title: 'Auto-Load Custom Uploads',
      desc: 'Off (Recommended): only GameBanana mods and friends you allow load automatically.',
      value: s.allowStrangerUploads,
      onToggle: (next) => this.patchSettings({ allowStrangerUploads: next }),
    });

    const matchHdr = this.make('Label', body, 'SynclockMatchPrefHeader', 'SynclockSectionTitle');
    matchHdr.text = 'Match Behavior';
    matchHdr.hittest = false;

    this.buildSegmentRow(body, {
      id: 'SynclockSet_unmoddedPeerFallback',
      title: 'When a Player Has No Mod',
      desc: "Choose how other players look when they aren't using a mod for their hero.",
      value: s.vanillaWhenPeerUnmodded ? 'vanilla' : 'keep_local',
      options: [
        { value: 'keep_local', label: 'Show My Mod' },
        { value: 'vanilla', label: 'Show Default' },
      ],
      onSelect: (next) => this.patchSettings({ vanillaWhenPeerUnmodded: next === 'vanilla' }),
    });

    this.buildSegmentRow(body, {
      id: 'SynclockSet_maxDownloadWaitMs',
      title: 'Pre-Match Download Wait',
      desc: "How long to wait for other players' mods before loading into the match.",
      value: s.maxDownloadWaitMs,
      options: MAP_LOAD_WAIT_OPTIONS_MS.map((ms) => ({ value: ms, label: formatWaitLabel(ms) })),
      onSelect: (next) => this.patchSettings({ maxDownloadWaitMs: next }),
    });

    this.buildSegmentRow(body, {
      id: 'SynclockSet_cacheCapMb',
      title: 'Download Cache Limit',
      desc: "Disk space reserved for other players' downloaded mods.",
      value: s.cacheCapMb,
      options: CACHE_CAP_OPTIONS_MB.map((mb) => ({ value: mb, label: formatCacheLabel(mb) })),
      onSelect: (next) => this.patchSettings({ cacheCapMb: next }),
    });

    // Per-hero sharing (modded heroes by default so Settings stays compact & scannable)
    const sectionRow = this.make('Panel', body, 'SynclockHeroPrefsHeaderRow', 'SynclockSectionHeaderRow');
    const section = this.make('Label', sectionRow, 'SynclockHeroPrefsHeader', 'SynclockSectionTitleInline');
    section.text = 'Per-Hero Sharing';
    section.hittest = false;

    const moddedHeroes = state.localHeroes.filter((h) => h.installedMods.length > 0);
    if (moddedHeroes.length > 0 && moddedHeroes.length < state.localHeroes.length) {
      const toggleAllBtn = this.make('Button', sectionRow, 'SynclockPrefsToggleAll', 'SynclockTinyLinkBtn');
      const toggleAllLbl = this.make('Label', toggleAllBtn, '', 'SynclockTinyLinkLabel');
      toggleAllLbl.text = this.showAllHeroPrefs
        ? `Modded Only (${moddedHeroes.length})`
        : `Show All (${state.localHeroes.length})`;
      toggleAllLbl.hittest = false;
      toggleAllBtn.SetPanelEvent('onactivate', () => {
        this.showAllHeroPrefs = !this.showAllHeroPrefs;
        this.renderSettingsTab(this.bridge.getState());
      });
    }

    if (state.localHeroes.length === 0) {
      const empty = this.make('Label', body, '', 'SynclockEmpty');
      empty.text = 'No heroes detected yet.';
      return;
    }

    const prefPool =
      !this.showAllHeroPrefs && moddedHeroes.length > 0 ? moddedHeroes : state.localHeroes;
    const sortedHeroes = [...prefPool].sort((a, b) => compareAscii(a.displayName, b.displayName));
    for (const hero of sortedHeroes) {
      const shareEnabled =
        hero.slug in s.perHeroShare ? s.perHeroShare[hero.slug] : hero.shareEnabled;
      const preferLocal =
        hero.slug in s.perHeroPreferLocal ? s.perHeroPreferLocal[hero.slug] : hero.preferLocal;
      const row = this.make(
        'Panel',
        body,
        `SynclockHeroPref_${hero.slug}`,
        'SynclockHeroPrefRow SynclockChildRow',
      );
      const name = this.make('Label', row, '', 'SynclockHeroPrefName');
      name.text = hero.displayName;
      name.hittest = false;

      const shareBtn = this.make(
        'Button',
        row,
        `SynclockHeroShare_${hero.slug}`,
        `SynclockMiniToggle${shareEnabled ? ' SynclockOn' : ''}`,
      );
      const shareLbl = this.make('Label', shareBtn, '', 'SynclockMiniToggleLabel');
      shareLbl.text = shareEnabled ? 'Share Mine: On' : 'Share Mine: Off';
      shareLbl.hittest = false;
      shareBtn.SetPanelEvent('onactivate', () => {
        this.patchSettings({
          perHeroShare: { [hero.slug]: !shareEnabled },
        });
      });
      this.bindTooltip(
        shareBtn,
        'Let other Synclock players in your match see and hear your mod for this hero.',
      );

      const localBtn = this.make(
        'Button',
        row,
        `SynclockHeroPreferLocal_${hero.slug}`,
        `SynclockMiniToggle${preferLocal ? ' SynclockOn' : ''}`,
      );
      const localLbl = this.make('Label', localBtn, '', 'SynclockMiniToggleLabel');
      localLbl.text = preferLocal ? 'Keep Mine: On' : 'Keep Mine: Off';
      localLbl.hittest = false;
      localBtn.SetPanelEvent('onactivate', () => {
        this.patchSettings({
          perHeroPreferLocal: { [hero.slug]: !preferLocal },
        });
      });
      this.bindTooltip(
        localBtn,
        "Always show your own mod on this hero instead of another player's mod.",
      );
    }
  }

  private buildToggleRow(
    parent: PanoramaPanel,
    spec: {
      id: string;
      title: string;
      desc: string;
      value: boolean;
      isMaster?: boolean;
      onToggle: (next: boolean) => void;
    },
  ): void {
    const row = this.make(
      'Panel',
      parent,
      '',
      `SynclockSetRow${spec.isMaster ? ' SynclockMasterRow' : ' SynclockChildRow'}`,
    );
    const head = this.make('Panel', row, '', 'SynclockSetRowHead');
    const textCol = this.make('Panel', head, '', 'SynclockSetRowText');
    const title = this.make('Label', textCol, '', 'SynclockSetRowTitle');
    title.text = spec.title;
    title.hittest = false;
    const desc = this.make('Label', textCol, '', 'SynclockSetRowDesc');
    desc.text = spec.desc;
    desc.hittest = false;

    const btn = this.make(
      'Button',
      head,
      spec.id,
      `SynclockToggle${spec.value ? ' SynclockOn' : ''}`,
    );
    const onText = this.make('Label', btn, '', 'SynclockToggleState SynclockToggleOnText');
    onText.text = 'On';
    onText.hittest = false;
    const offText = this.make('Label', btn, '', 'SynclockToggleState SynclockToggleOffText');
    offText.text = 'Off';
    offText.hittest = false;
    const thumb = this.make('Panel', btn, '', 'SynclockToggleThumb');
    thumb.hittest = false;

    btn.SetPanelEvent('onactivate', () => spec.onToggle(!spec.value));
  }

  private buildSegmentRow<T extends string | number>(
    parent: PanoramaPanel,
    spec: {
      id: string;
      title: string;
      desc: string;
      value: T;
      options: ReadonlyArray<{ value: T; label: string }>;
      onSelect: (next: T) => void;
    },
  ): void {
    const row = this.make('Panel', parent, '', 'SynclockSetRow SynclockChildRow');
    const head = this.make('Panel', row, '', 'SynclockSetRowHead');
    const textCol = this.make('Panel', head, '', 'SynclockSetRowText');
    const title = this.make('Label', textCol, '', 'SynclockSetRowTitle');
    title.text = spec.title;
    title.hittest = false;
    const desc = this.make('Label', textCol, '', 'SynclockSetRowDesc');
    desc.text = spec.desc;
    desc.hittest = false;

    const seg = this.make('Panel', row, spec.id, 'SynclockSegment');
    for (const opt of spec.options) {
      const btn = this.make(
        'Button',
        seg,
        `${spec.id}_${String(opt.value)}`,
        `SynclockSegBtn${spec.value === opt.value ? ' SynclockSelected' : ''}`,
      );
      const lbl = this.make('Label', btn, '', 'SynclockSegLabel');
      lbl.text = opt.label;
      lbl.hittest = false;
      btn.SetPanelEvent('onactivate', () => spec.onSelect(opt.value));
    }
  }

  private patchSettings(patch: Partial<SynclockSettings>): void {
    this.sendOrWarn({ cmd: 'update_settings', patch }, 'Saving...');
  }

  private sendOrWarn(cmd: Parameters<SynclockBridge['sendCommand']>[0], pendingText: string): boolean {
    if (this.isOffline()) {
      this.flashNotice('Agent offline');
      return false;
    }
    const ok = this.bridge.sendCommand(cmd);
    this.flashNotice(ok ? pendingText : 'Queued for agent');
    return ok;
  }

  private onReconnectClick(): void {
    if (!this.reconnectArmed) {
      this.reconnectArmed = true;
      this.reconnectResetTimer = this.cancelTimer(this.reconnectResetTimer);
      this.reconnectResetTimer = this.api.Schedule(4.0, () => {
        this.reconnectResetTimer = null;
        this.reconnectArmed = false;
        if (this.shown) this.renderMatchTab(this.bridge.getState());
      });
      this.renderMatchTab(this.bridge.getState());
      return;
    }

    this.reconnectArmed = false;
    this.reconnectResetTimer = this.cancelTimer(this.reconnectResetTimer);
    this.close();
    this.convar.triggerDisconnect();
  }

  private syncTabButtons(): void {
    if (!isPanelValid(this.drawer)) return;
    for (const tab of TABS) {
      const btn = this.drawer.FindChildTraverse(`SynclockTabBtn_${tab.id}`);
      const body = this.drawer.FindChildTraverse(`SynclockTabBody_${tab.id}`);
      setFlag(btn, 'SynclockSelected', this.activeTab === tab.id);
      setFlag(body, 'SynclockTabActive', this.activeTab === tab.id);
    }
  }

  private syncMenuBadge(): void {
    const offline = this.isOffline();
    if (isPanelValid(this.menuOfflineBadge)) {
      this.menuOfflineBadge.style.visibility = offline ? 'visible' : 'collapse';
    }
  }

  private isOffline(): boolean {
    const st = this.bridge.getStatus();
    return !st.connected || st.transport === 'offline';
  }

  private flashNotice(text: string): void {
    this.transientNotice = text;
    this.renderFooterAndOffline();
    this.noticeTimer = this.cancelTimer(this.noticeTimer);
    this.noticeTimer = this.api.Schedule(2.2, () => {
      this.noticeTimer = null;
      this.transientNotice = '';
      this.renderFooterAndOffline();
    });
  }

  private watchEsc(): void {
    this.watchTimer = null;
    if (!this.shown) return;
    if (!this.isEscapeOpen()) {
      this.close();
      return;
    }
    this.watchTimer = this.api.Schedule(0.12, () => this.watchEsc());
  }

  private ensureAttached(): void {
    this.attachTimer = null;
    if (this.disposed) return;
    if (!this.injectButton()) {
      this.attachTimer = this.api.Schedule(1.5, () => this.ensureAttached());
    }
  }

  private boxOf(p: PanoramaPanel | null | undefined): { top: number; bottom: number } | null {
    try {
      if (!isPanelValid(p) || !p.GetPositionWithinWindow) return null;
      const pos = p.GetPositionWithinWindow();
      const h = p.actuallayoutheight ?? 0;
      const sc = p.actualuiscale_y || 1;
      if (!pos || !Number.isFinite(pos.y) || !(h > 0)) return null;
      return { top: pos.y / sc, bottom: (pos.y + h) / sc };
    } catch {
      return null;
    }
  }

  private fitSubOptions(): void {
    this.fitTimer = null;
    const menu = this.findEscapeMenu();
    const sub = isPanelValid(menu) ? menu.FindChildTraverse('SubOptions') : null;
    if (!isPanelValid(sub) || !isPanelValid(menu)) return;

    const subBox = this.boxOf(sub);
    const heroBox = this.boxOf(menu.FindChildTraverse('changehero'));
    if (!subBox || !heroBox) {
      if (this.fitTries++ < 10) {
        this.fitTimer = this.api.Schedule(0.1, () => this.fitSubOptions());
      }
      return;
    }

    const overlap = Math.ceil(heroBox.bottom + SUB_GAP - subBox.top);
    if (overlap <= 0) return;

    const escBox = this.boxOf(menu.FindChildTraverse('EscapeButton'));
    const room = escBox ? Math.floor(escBox.top - SUB_GAP - subBox.bottom) : this.subMargin - 48;
    const drop = Math.max(0, Math.min(overlap, room, this.subMargin));
    if (drop > 0) {
      this.subMargin -= drop;
      sub.style.marginBottom = `${this.subMargin}px`;
    }

    const rest = overlap - drop;
    const quit = menu.FindChildTraverse('quit');
    if (rest > 0 && isPanelValid(quit) && this.quitGap > 0) {
      this.quitGap = Math.max(0, this.quitGap - rest);
      quit.style.marginTop = `${this.quitGap}px`;
    }
  }

  private scheduleFit(): void {
    this.fitTimer = this.cancelTimer(this.fitTimer);
    if (!this.isEscapeOpen()) return;
    this.fitTries = 0;
    this.fitTimer = this.api.Schedule(0.05, () => this.fitSubOptions());
  }

  private findHud(): PanoramaPanel | null {
    if (isPanelValid(this.hudRoot)) return this.hudRoot;
    let p: PanoramaPanel | null = this.rootPanel;
    let last: PanoramaPanel | null = p;
    let guard = 0;
    while (isPanelValid(p) && guard++ < 40) {
      last = p;
      if (p.FindChildTraverse('EscapeMenu')) {
        this.hudRoot = p;
        return p;
      }
      try {
        p = p.GetParent();
      } catch {
        break;
      }
    }
    this.hudRoot = last;
    return last;
  }

  private findEscapeMenu(): PanoramaPanel | null {
    if (isPanelValid(this.escMenu)) return this.escMenu;
    const hud = this.findHud();
    if (!isPanelValid(hud)) return null;
    try {
      this.escMenu = hud.FindChildTraverse('EscapeMenu');
    } catch {
      this.escMenu = null;
    }
    return isPanelValid(this.escMenu) ? this.escMenu : null;
  }

  private isEscapeOpen(): boolean {
    const hud = this.findHud();
    if (isPanelValid(hud) && hud.BHasClass('ShowEscapeMenu')) return true;
    let cur = this.findEscapeMenu();
    let guard = 0;
    while (isPanelValid(cur) && guard++ < 40) {
      if (cur.BHasClass('ShowEscapeMenu')) return true;
      try {
        cur = cur.GetParent();
      } catch {
        break;
      }
    }
    return false;
  }

  private make(
    panelType: string,
    parent: PanoramaPanel,
    id: string,
    cls: string,
  ): PanoramaPanel {
    const p = this.api.CreatePanel(panelType, parent, id);
    if (cls) {
      for (const token of cls.split(' ')) {
        if (token) p.AddClass(token);
      }
    }
    return p;
  }

  private cancelTimer(h: PanoramaScheduleHandle | number | null): null {
    if (h !== null) {
      try {
        this.api.CancelScheduled(h);
      } catch {
        // ignore
      }
    }
    return null;
  }

  private safeContextPanel(): PanoramaPanel | null {
    try {
      return this.api.GetContextPanel();
    } catch {
      return null;
    }
  }

  private safeMsg(text: string): void {
    try {
      this.api.Msg(text);
    } catch {
      // ignore
    }
  }
}
