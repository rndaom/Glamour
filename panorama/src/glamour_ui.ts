// CompLock-safe Deadlock Escape-menu integration and 3-tab Glamour drawer.
// Injects a native "GLAMOUR" button into #EscapeMenu -> #SubOptions and loads
// file://{resources}/layout/glamour_drawer.xml dynamically via BLoadLayout.
// Never replaces hud_escape_menu.vxml_c or any CompLock HUD++ layout.

import type { SoundGenDispatcher } from './convar';
import type { PanoramaDollar, PanoramaPanel, PanoramaScheduleHandle } from './panorama';
import type { StateSnapshot, GlamourSettings } from './protocol';
import type { GlamourBridge } from './glamour_bridge';
import { displayHeroName } from './heroes';
import { uploadFailure } from './sync_status';
import { MatchTabView } from './ui_match';
import { SettingsTabView } from './ui_settings';
import {
  DIRECT_MOUNT_BANNER_TEXT,
  QUIT_GAP,
  SUB_BASE,
  SUB_GAP,
  SoloHeroFilter,
  GlamourTabId,
  TABS,
  UiHostContext,
  bindTextTooltip,
  createStyledPanel,
  formatSyncProgressText,
  hideTextTooltip,
  isPanelValid,
  parsePx,
  retirePanelForDelete,
  setFlag,
} from './ui_shared';
import { SoloTabView } from './ui_solo';

export type { SoloHeroFilter, GlamourTabId };

export interface GlamourUiOptions {
  api?: PanoramaDollar;
  rootPanel?: PanoramaPanel | null;
  bridge: GlamourBridge;
  convar: SoundGenDispatcher;
}

export class GlamourEscapeUi {
  private readonly api: PanoramaDollar;
  private readonly rootPanel: PanoramaPanel | null;
  private readonly bridge: GlamourBridge;
  private readonly convar: SoundGenDispatcher;
  private readonly soloTab: SoloTabView;
  private readonly matchTab: MatchTabView;
  private readonly settingsTab: SettingsTabView;

  private hudRoot: PanoramaPanel | null = null;
  private escMenu: PanoramaPanel | null = null;
  private host: PanoramaPanel | null = null;
  private drawer: PanoramaPanel | null = null;
  private menuButton: PanoramaPanel | null = null;
  private menuOfflineBadge: PanoramaPanel | null = null;
  private statusFoot: PanoramaPanel | null = null;
  private statusText: PanoramaPanel | null = null;
  private genLabel: PanoramaPanel | null = null;
  private directMountBanner: PanoramaPanel | null = null;

  private shown = false;
  private sawEscapeOpen = false;
  private activeTab: GlamourTabId = 'solo';
  private transientNotice = '';
  private pendingUserWrites = 0;
  private pendingUserWriteSeqs = new Set<number>();

  private watchTimer: PanoramaScheduleHandle | number | null = null;
  private attachTimer: PanoramaScheduleHandle | number | null = null;
  private fitTimer: PanoramaScheduleHandle | number | null = null;
  private noticeTimer: PanoramaScheduleHandle | number | null = null;

  private subMargin = SUB_BASE;
  private quitGap = QUIT_GAP;
  private fitTries = 0;
  private unsubState: (() => void) | null = null;
  private unsubStatus: (() => void) | null = null;
  private unsubAck: (() => void) | null = null;
  private globalClassHandle: number | null = null;
  private disposed = false;

  constructor(options: GlamourUiOptions) {
    this.api = options.api ?? $;
    this.rootPanel = options.rootPanel ?? this.safeContextPanel();
    this.bridge = options.bridge;
    this.convar = options.convar;

    const hostCtx: UiHostContext = {
      api: this.api,
      bridge: this.bridge,
      convar: this.convar,
      getDrawer: () => this.drawer,
      isOpen: () => this.shown,
      isOffline: () => this.isOffline(),
      make: (panelType, parent, id, cls) => this.make(panelType, parent, id, cls),
      bindTooltip: (panel, text) => this.bindTooltip(panel, text),
      sendOrWarn: (cmd, pendingText) => this.sendOrWarn(cmd, pendingText),
      patchSettings: (patch) => this.patchSettings(patch),
      flashNotice: (text) => this.flashNotice(text),
      close: () => this.close(),
      scrollBodiesToTop: () => this.scrollBodiesToTop(),
      cancelTimer: (h) => this.cancelTimer(h),
      safeMsg: (text) => this.safeMsg(text),
    };
    this.soloTab = new SoloTabView(hostCtx);
    this.matchTab = new MatchTabView(hostCtx);
    this.settingsTab = new SettingsTabView(hostCtx);
  }

  start(): void {
    this.disposed = false;
    this.unsubState = this.bridge.onState(() => {
      this.syncMenuBadge();
      if (this.shown) this.renderActiveState();
    });
    this.unsubStatus = this.bridge.onStatus((status) => {
      if (!status.connected || status.transport === 'offline') {
        this.pendingUserWrites = 0;
        this.pendingUserWriteSeqs.clear();
      }
      this.syncMenuBadge();
      if (this.shown) this.renderFooterAndOffline();
    });
    this.unsubAck = this.bridge.onAck((ack) => {
      const hasSeq = typeof ack.seq === 'number' && ack.seq > 0;
      if (!ack.ok) {
        if (hasSeq) {
          if (this.pendingUserWriteSeqs.delete(ack.seq!)) {
            this.pendingUserWrites = Math.max(0, this.pendingUserWrites - 1);
          }
        } else {
          this.pendingUserWrites = Math.max(0, this.pendingUserWrites - 1);
          const first = this.pendingUserWriteSeqs.values().next().value;
          if (first !== undefined) this.pendingUserWriteSeqs.delete(first);
        }
        if (ack.error) {
          this.flashNotice(ack.error);
        }
        return;
      }
      if (hasSeq) {
        if (!this.pendingUserWriteSeqs.delete(ack.seq!)) {
          return;
        }
        this.pendingUserWrites = Math.max(0, this.pendingUserWrites - 1);
      } else {
        if (this.pendingUserWrites <= 0) {
          return;
        }
        this.pendingUserWrites -= 1;
        const first = this.pendingUserWriteSeqs.values().next().value;
        if (first !== undefined) this.pendingUserWriteSeqs.delete(first);
      }
      if (
        !this.isSyncProgressActive() &&
        (!this.transientNotice || this.transientNotice === 'Saving...')
      ) {
        this.flashNotice('Saved');
      }
    });

    try {
      const handle = this.api.RegisterForUnhandledEvent('GlobalClassChanged', (name: unknown) => {
        if (this.disposed) return;
        if (name === 'ShowEscapeMenu') {
          this.injectButton();
          if (this.shown) {
            if (this.isEscapeOpen()) {
              this.sawEscapeOpen = true;
              if (this.watchTimer === null) {
                this.watchTimer = this.api.Schedule(0.12, () => this.watchEsc());
              }
            } else if (this.sawEscapeOpen) {
              this.close();
            }
          }
        }
      });
      if (typeof handle === 'number') {
        this.globalClassHandle = handle;
      }
    } catch {
      // ignore if event registration is unavailable
    }

    this.ensureAttached();
  }

  stop(): void {
    this.disposed = true;
    this.close();
    this.pendingUserWrites = 0;
    this.pendingUserWriteSeqs.clear();
    this.attachTimer = this.cancelTimer(this.attachTimer);
    this.fitTimer = this.cancelTimer(this.fitTimer);
    this.noticeTimer = this.cancelTimer(this.noticeTimer);
    if (this.globalClassHandle !== null) {
      try {
        this.api.UnregisterForUnhandledEvent?.('GlobalClassChanged', this.globalClassHandle);
      } catch {
        // ignore
      }
      this.globalClassHandle = null;
    }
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
      hideTextTooltip(this.api, this.menuButton);
      try {
        const row = this.menuButton.GetParent();
        if (isPanelValid(row) && row.id === 'GlamourMenuRow') {
          retirePanelForDelete(row);
        }
      } catch {
        // ignore
      }
    }
    this.menuButton = null;
    this.menuOfflineBadge = null;
    retirePanelForDelete(this.host);
    this.host = null;
    this.drawer = null;
    this.directMountBanner = null;
  }

  open(): void {
    try {
      const escOpenAtClick = this.isEscapeOpen();
      if (!this.ensureDrawer()) {
        this.safeMsg('[Glamour] open() aborted: ensureDrawer() returned false');
        return;
      }
      this.shown = true;
      this.sawEscapeOpen = escOpenAtClick;
      this.matchTab.resetReconnectArm();
      this.bridge.sendCommand({ cmd: 'request_state' });
      this.renderActiveState();
      setFlag(this.host, 'GlamourOpen', true);
      setFlag(this.drawer, 'GlamourOpen', true);
      this.watchTimer = this.cancelTimer(this.watchTimer);
      if (escOpenAtClick) {
        this.watchTimer = this.api.Schedule(0.12, () => this.watchEsc());
      }
      this.safeMsg('[Glamour] drawer opened');
    } catch (err) {
      const stack = err && typeof err === 'object' && 'stack' in err ? String((err as { stack?: unknown }).stack ?? '') : '';
      this.safeMsg(`[Glamour] open() error: ${String(err)} ${stack}`);
    }
  }

  close(): void {
    const wasShown = this.shown;
    this.shown = false;
    this.sawEscapeOpen = false;
    this.pendingUserWrites = 0;
    this.pendingUserWriteSeqs.clear();
    this.matchTab.resetReconnectArm();
    this.watchTimer = this.cancelTimer(this.watchTimer);
    if (wasShown) {
      hideTextTooltip(this.api, this.drawer);
    }
    if (isPanelValid(this.host)) setFlag(this.host, 'GlamourOpen', false);
    if (isPanelValid(this.drawer)) setFlag(this.drawer, 'GlamourOpen', false);
  }

  toggle(): void {
    if (this.shown) this.close();
    else this.open();
  }

  selectTab(tab: GlamourTabId): void {
    this.activeTab = tab;
    if (this.shown) {
      this.syncTabButtons();
      this.renderActiveState();
      this.scrollBodiesToTop();
    }
  }

  selectHeroDetail(slug: string | null): void {
    this.soloTab.selectHeroDetail(slug);
  }

  getSelectedHeroSlug(): string | null {
    return this.soloTab.getSelectedHeroSlug();
  }

  setHeroFilter(filter: SoloHeroFilter): void {
    this.soloTab.setHeroFilter(filter);
  }

  getHeroFilter(): SoloHeroFilter {
    return this.soloTab.getHeroFilter();
  }

  getAllSearchQuery(): string {
    return this.soloTab.getAllSearchQuery();
  }

  getActiveTab(): GlamourTabId {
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
        hideTextTooltip(this.api, btn);
        try {
          this.toggle();
        } catch (err) {
          const stack = err && typeof err === 'object' && 'stack' in err ? String((err as { stack?: unknown }).stack ?? '') : '';
          this.safeMsg(`[Glamour] toggle() error: ${String(err)} ${stack}`);
        }
      });
      btn.SetPanelEvent('onmouseover', () => {
        const offline = this.isOffline();
        const tip = offline ? 'Glamour — Agent offline' : 'Glamour';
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

    const existingRow = sub.FindChildTraverse('GlamourMenuRow');
    if (isPanelValid(existingRow)) {
      this.menuButton = sub.FindChildTraverse('GlamourMenuButton');
      this.menuOfflineBadge = sub.FindChildTraverse('GlamourMenuOfflineBadge');
      if (isPanelValid(this.menuButton)) {
        bindMenuButton(this.menuButton);
      }
      this.syncMenuBadge();
      return true;
    }

    const row = this.make('Panel', sub, 'GlamourMenuRow', 'GlamourMenuRow');
    row.style.flowChildren = 'right';
    row.style.overflow = 'noclip';

    const btn = this.make('Button', row, 'GlamourMenuButton', 'nav_menu_item minor');
    this.menuButton = btn;
    bindMenuButton(btn);

    const lbl = this.make('Label', btn, 'GlamourMenuButtonLabel', 'menuButtonLabel');
    lbl.text = 'GLAMOUR';
    lbl.hittest = false;

    const badge = this.make('Label', row, 'GlamourMenuOfflineBadge', '');
    badge.text = 'OFFLINE';
    badge.hittest = false;
    badge.style.visibility = 'collapse';
    badge.style.verticalAlign = 'center';
    badge.style.marginLeft = '8px';
    badge.style.padding = '2px 6px 1px 6px';
    badge.style.borderRadius = '8px';
    badge.style.border = '1px solid #DFC07A88';
    badge.style.backgroundColor = '#221D12E6';
    badge.style.color = '#E9CD8A';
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

    for (let i = 0; i < 8; i++) {
      const stale = menu.FindChildTraverse('GlamourHost');
      if (!isPanelValid(stale)) break;
      retirePanelForDelete(stale);
    }

    const host = this.make('Panel', menu, 'GlamourHost', '');
    try {
      host.hittest = false;
    } catch {
      // ignore
    }
    try {
      host.BLoadLayout('file://{resources}/layout/glamour_drawer.xml', false, false);
    } catch (err) {
      this.safeMsg(`[Glamour] drawer layout load failed: ${String(err)}`);
    }

    const drawer = host.FindChildTraverse('GlamourDrawer');
    if (!isPanelValid(drawer)) {
      this.safeMsg('[Glamour] ensureDrawer: GlamourDrawer panel not found after BLoadLayout');
      return false;
    }

    this.host = host;
    this.drawer = drawer;
    this.soloTab.resetRenderCache();
    this.matchTab.resetRenderCache();
    this.settingsTab.resetRenderCache();
    this.statusFoot = drawer.FindChildTraverse('GlamourFoot');
    this.statusText = drawer.FindChildTraverse('GlamourStatusText');
    this.genLabel = drawer.FindChildTraverse('GlamourGenLabel');
    this.directMountBanner = null;
    if (isPanelValid(this.statusFoot)) {
      const retry = this.make('Button', this.statusFoot, 'GlamourRetrySync', 'GlamourRescanBtn');
      const label = this.make('Label', retry, '', 'GlamourRescanLabel');
      label.text = 'Retry sync';
      label.hittest = false;
      retry.SetPanelEvent('onactivate', () => {
        if (retry.style.visibility !== 'visible') return;
        this.sendOrWarn({ cmd: 'rescan_library' }, 'Retrying upload...');
      });
    }

    // Stop clicks on drawer blank space from hitting backdrop.
    drawer.SetPanelEvent('onactivate', () => {});

    const backdrop = host.FindChildTraverse('GlamourBackdrop');
    if (isPanelValid(backdrop)) {
      backdrop.SetPanelEvent('onactivate', () => this.close());
    }

    const closeBtn = drawer.FindChildTraverse('GlamourClose');
    if (isPanelValid(closeBtn)) {
      closeBtn.SetPanelEvent('onactivate', () => this.close());
    }

    const retryBtn = drawer.FindChildTraverse('GlamourRetryBtn');
    if (isPanelValid(retryBtn)) {
      retryBtn.SetPanelEvent('onactivate', () => {
        this.flashNotice('Reconnecting...');
        this.bridge.reconnect();
      });
    }

    const tabBar = drawer.FindChildTraverse('GlamourTabs');
    const bodyHost = drawer.FindChildTraverse('GlamourBodies');
    if (isPanelValid(tabBar) && isPanelValid(bodyHost)) {
      try {
        tabBar.RemoveAndDeleteChildren?.();
        bodyHost.RemoveAndDeleteChildren?.();
      } catch {
        // ignore
      }
      this.directMountBanner = this.buildDirectMountBanner(bodyHost);
      for (const tab of TABS) {
        const tb = this.make('Button', tabBar, `GlamourTabBtn_${tab.id}`, 'GlamourTabBtn');
        const tl = this.make('Label', tb, '', 'GlamourTabLabel');
        tl.text = tab.label;
        tl.hittest = false;
        tb.SetPanelEvent('onactivate', () => this.selectTab(tab.id));

        this.make('Panel', bodyHost, `GlamourTabBody_${tab.id}`, 'GlamourTabBody');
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
    setFlag(this.drawer, 'GlamourMasterOff', !state.settings.enabled);

    this.soloTab.render(state);
    this.matchTab.render(state);
    this.settingsTab.render(state);
  }

  private buildDirectMountBanner(parent: PanoramaPanel): PanoramaPanel {
    const banner = this.make(
      'Panel',
      parent,
      'GlamourDirectMountBanner',
      'GlamourDirectMountBanner',
    );
    banner.style.width = '100%';
    banner.style.flowChildren = 'right';
    banner.style.marginBottom = '8px';
    banner.style.visibility = 'collapse';

    const txt = this.make(
      'Label',
      banner,
      'GlamourDirectMountText',
      'GlamourDirectMountText',
    );
    txt.text = DIRECT_MOUNT_BANNER_TEXT;
    txt.hittest = false;
    txt.style.width = 'fill-parent-flow( 1.0 )';
    return banner;
  }

  private isSyncProgressActive(state: StateSnapshot = this.bridge.getState()): boolean {
    if (this.isOffline()) return false;
    const progress = state.syncProgress;
    return Boolean(progress && progress.active && progress.total > 0);
  }

  private renderFooterAndOffline(): void {
    if (!isPanelValid(this.drawer)) return;
    const offline = this.isOffline();
    const state = this.bridge.getState();
    const syncProgress = state.syncProgress;
    const isSyncing = Boolean(!offline && syncProgress && syncProgress.active && syncProgress.total > 0);
    const failure = !offline && !this.transientNotice && !syncProgress?.active && state.settings.enabled
      ? uploadFailure(syncProgress?.label, (slug) => displayHeroName(slug, state.localHeroes))
      : null;
    const retry = this.drawer.FindChildTraverse('GlamourRetrySync');
    if (isPanelValid(retry)) retry.style.visibility = failure?.retry ? 'visible' : 'collapse';

    setFlag(this.drawer, 'GlamourOffline', offline);
    setFlag(this.statusFoot, 'GlamourFootOffline', offline);
    setFlag(this.statusFoot, 'GlamourFootSyncing', isSyncing);
    setFlag(this.statusFoot, 'GlamourFootFailed', Boolean(failure));

    if (isPanelValid(this.directMountBanner)) {
      this.directMountBanner.style.visibility =
        !offline && state.mountMode === 'direct' ? 'visible' : 'collapse';
    }

    const offlineText = this.drawer.FindChildTraverse('GlamourOfflineText');
    if (isPanelValid(offlineText)) {
      offlineText.text =
        "Glamour isn't running — launch Deadlock through Steam with Glamour's launch option.";
    }

    if (isPanelValid(this.statusText)) {
      this.statusText.hittest = Boolean(failure);
      if (failure) this.bindTooltip(this.statusText, failure.details);
      if (this.transientNotice) {
        this.statusText.text = this.transientNotice;
      } else if (offline) {
        this.statusText.text = 'Not Running';
      } else if (isSyncing && syncProgress) {
        this.statusText.text = formatSyncProgressText(syncProgress);
      } else if (failure) {
        this.statusText.text = failure.summary;
      } else if (!state.settings.enabled) {
        this.statusText.text = 'Ready · Sync Paused';
      } else {
        this.statusText.text = 'Ready · Live Sync On';
      }
    }

    if (isPanelValid(this.genLabel)) {
      if (offline || failure) {
        this.genLabel.text = '';
      } else if (state.matchState.inMatch && state.matchState.peers.length > 0) {
        const syncedPeerIds = new Set(
          state.matchState.peers
            .filter((p) => p.status === 'Loaded')
            .map((p) => p.peerId),
        );
        if (syncedPeerIds.size > 0) {
          const n = syncedPeerIds.size;
          this.genLabel.text = n === 1 ? '1 Player Synced' : `${n} Players Synced`;
        } else {
          const n = new Set(state.matchState.peers.map((p) => p.peerId)).size;
          this.genLabel.text = n === 1 ? '1 Player In Match' : `${n} Players In Match`;
        }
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

  private bindTooltip(panel: PanoramaPanel, text: string): void {
    bindTextTooltip(this.api, panel, text);
  }

  private scrollBodiesToTop(): void {
    const bodies = this.drawer?.FindChildTraverse('GlamourBodies');
    if (isPanelValid(bodies)) {
      try {
        bodies.ScrollToTop?.();
      } catch {
        // ignore
      }
    }
  }

  private patchSettings(patch: Partial<GlamourSettings>): void {
    this.sendOrWarn({ cmd: 'update_settings', patch }, 'Saving...');
  }

  private sendOrWarn(cmd: Parameters<GlamourBridge['sendCommand']>[0], pendingText: string): boolean {
    if (this.isOffline()) {
      this.flashNotice('Agent offline');
      return false;
    }
    const isUserWrite = cmd.cmd !== 'request_state' && cmd.cmd !== 'report_roster';
    const ok = this.bridge.sendCommand(cmd);
    if (isUserWrite) {
      this.pendingUserWrites += 1;
      const seq = this.bridge.getLastCommandSeq();
      if (seq > 0) this.pendingUserWriteSeqs.add(seq);
    }
    this.flashNotice(ok ? pendingText : 'Queued for agent');
    return ok;
  }

  private syncTabButtons(): void {
    if (!isPanelValid(this.drawer)) return;
    for (const tab of TABS) {
      const btn = this.drawer.FindChildTraverse(`GlamourTabBtn_${tab.id}`);
      const body = this.drawer.FindChildTraverse(`GlamourTabBody_${tab.id}`);
      setFlag(btn, 'GlamourSelected', this.activeTab === tab.id);
      setFlag(body, 'GlamourTabActive', this.activeTab === tab.id);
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
      this.pendingUserWrites = 0;
      this.pendingUserWriteSeqs.clear();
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
    // Do not permanently cache `last` when `#EscapeMenu` was not found yet, so retries
    // after HUD mount continue walking ancestors until `#EscapeMenu` exists.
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
    return createStyledPanel(this.api, panelType, parent, id, cls);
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
