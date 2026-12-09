// Settings tab: in-place settingsRenderKey patching, master/safety toggles,
// and segmented option pickers.

import type { PanoramaPanel } from './panorama';
import {
  CACHE_CAP_OPTIONS_MB,
  MAP_LOAD_WAIT_OPTIONS_MS,
  StateSnapshot,
  SynclockSettings,
} from './protocol';
import {
  UiHostContext,
  formatCacheLabel,
  formatWaitLabel,
  isPanelValid,
  setFlag,
} from './ui_shared';

export class SettingsTabView {
  private settingsBuilt = false;

  constructor(private readonly ctx: UiHostContext) {}

  resetRenderCache(): void {
    this.settingsBuilt = false;
  }

  render(state: StateSnapshot): void {
    const body = this.ctx.getDrawer()?.FindChildTraverse('SynclockTabBody_settings');
    if (!isPanelValid(body)) return;

    const s: SynclockSettings = state.settings;
    if (this.settingsBuilt) {
      this.patchSettingsTabInPlace(body, state);
      return;
    }

    this.settingsBuilt = true;
    body.RemoveAndDeleteChildren?.();

    this.buildToggleRow(body, {
      id: 'SynclockSet_enabled',
      title: 'Enable Synclock',
      desc: 'Sync hero skins and sounds with other Synclock players in your matches.',
      value: s.enabled,
      isMaster: true,
      getValue: () => this.ctx.bridge.getState().settings.enabled,
      onToggle: (next) => this.ctx.patchSettings({ enabled: next }),
    });

    const safetyHdr = this.ctx.make('Label', body, 'SynclockSafetyHeader', 'SynclockSectionTitle');
    safetyHdr.text = 'Safety & Privacy';
    safetyHdr.hittest = false;

    this.buildToggleRow(body, {
      id: 'SynclockSet_hideNsfw',
      title: 'Hide NSFW Mods',
      desc: 'Block adult/NSFW mods automatically and show the default hero instead.',
      value: s.hideNsfw,
      getValue: () => this.ctx.bridge.getState().settings.hideNsfw,
      onToggle: (next) => this.ctx.patchSettings({ hideNsfw: next }),
    });

    this.buildToggleRow(body, {
      id: 'SynclockSet_streamerSfwOnly',
      title: 'Streamer Mode (Verified Safe Only)',
      desc: 'Only load GameBanana mods verified safe for streams.',
      value: s.streamerSfwOnly,
      getValue: () => this.ctx.bridge.getState().settings.streamerSfwOnly,
      onToggle: (next) => this.ctx.patchSettings({ streamerSfwOnly: next }),
    });

    this.buildToggleRow(body, {
      id: 'SynclockSet_allowStrangerUploads',
      title: 'Auto-Load Custom Uploads',
      desc: 'Off (Recommended): only GameBanana mods and friends you allow load automatically.',
      value: s.allowStrangerUploads,
      getValue: () => this.ctx.bridge.getState().settings.allowStrangerUploads,
      onToggle: (next) => this.ctx.patchSettings({ allowStrangerUploads: next }),
    });

    const matchHdr = this.ctx.make('Label', body, 'SynclockMatchPrefHeader', 'SynclockSectionTitle');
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
      onSelect: (next) => this.ctx.patchSettings({ vanillaWhenPeerUnmodded: next === 'vanilla' }),
    });

    this.buildSegmentRow(body, {
      id: 'SynclockSet_maxDownloadWaitMs',
      title: 'Pre-Match Download Wait',
      desc: "How long to wait for other players' mods before loading into the match.",
      value: s.maxDownloadWaitMs,
      options: MAP_LOAD_WAIT_OPTIONS_MS.map((ms) => ({ value: ms, label: formatWaitLabel(ms) })),
      onSelect: (next) => this.ctx.patchSettings({ maxDownloadWaitMs: next }),
    });

    this.buildSegmentRow(body, {
      id: 'SynclockSet_cacheCapMb',
      title: 'Download Cache Limit',
      desc: "Disk space reserved for other players' downloaded mods.",
      value: s.cacheCapMb,
      options: CACHE_CAP_OPTIONS_MB.map((mb) => ({ value: mb, label: formatCacheLabel(mb) })),
      onSelect: (next) => this.ctx.patchSettings({ cacheCapMb: next }),
    });

  }

  private patchSettingsTabInPlace(body: PanoramaPanel, state: StateSnapshot): void {
    const s = state.settings;
    setFlag(body.FindChildTraverse('SynclockSet_enabled'), 'SynclockOn', s.enabled);
    setFlag(body.FindChildTraverse('SynclockSet_hideNsfw'), 'SynclockOn', s.hideNsfw);
    setFlag(body.FindChildTraverse('SynclockSet_streamerSfwOnly'), 'SynclockOn', s.streamerSfwOnly);
    setFlag(
      body.FindChildTraverse('SynclockSet_allowStrangerUploads'),
      'SynclockOn',
      s.allowStrangerUploads,
    );

    const fallbackVal = s.vanillaWhenPeerUnmodded ? 'vanilla' : 'keep_local';
    setFlag(
      body.FindChildTraverse('SynclockSet_unmoddedPeerFallback_keep_local'),
      'SynclockSelected',
      fallbackVal === 'keep_local',
    );
    setFlag(
      body.FindChildTraverse('SynclockSet_unmoddedPeerFallback_vanilla'),
      'SynclockSelected',
      fallbackVal === 'vanilla',
    );
    for (const ms of MAP_LOAD_WAIT_OPTIONS_MS) {
      setFlag(
        body.FindChildTraverse(`SynclockSet_maxDownloadWaitMs_${ms}`),
        'SynclockSelected',
        s.maxDownloadWaitMs === ms,
      );
    }
    for (const mb of CACHE_CAP_OPTIONS_MB) {
      setFlag(
        body.FindChildTraverse(`SynclockSet_cacheCapMb_${mb}`),
        'SynclockSelected',
        s.cacheCapMb === mb,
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
      getValue: () => boolean;
      onToggle: (next: boolean) => void;
    },
  ): void {
    const row = this.ctx.make(
      'Panel',
      parent,
      '',
      `SynclockSetRow${spec.isMaster ? ' SynclockMasterRow' : ' SynclockChildRow'}`,
    );
    const head = this.ctx.make('Panel', row, '', 'SynclockSetRowHead');
    const textCol = this.ctx.make('Panel', head, '', 'SynclockSetRowText');
    const title = this.ctx.make('Label', textCol, '', 'SynclockSetRowTitle');
    title.text = spec.title;
    title.hittest = false;
    const desc = this.ctx.make('Label', textCol, '', 'SynclockSetRowDesc');
    desc.text = spec.desc;
    desc.hittest = false;

    const btn = this.ctx.make(
      'Button',
      head,
      spec.id,
      `SynclockToggle${spec.value ? ' SynclockOn' : ''}`,
    );
    const onText = this.ctx.make('Label', btn, '', 'SynclockToggleState SynclockToggleOnText');
    onText.text = 'On';
    onText.hittest = false;
    const offText = this.ctx.make('Label', btn, '', 'SynclockToggleState SynclockToggleOffText');
    offText.text = 'Off';
    offText.hittest = false;
    const thumb = this.ctx.make('Panel', btn, '', 'SynclockToggleThumb');
    thumb.hittest = false;

    btn.SetPanelEvent('onactivate', () => spec.onToggle(!spec.getValue()));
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
    const row = this.ctx.make('Panel', parent, '', 'SynclockSetRow SynclockChildRow');
    const head = this.ctx.make('Panel', row, '', 'SynclockSetRowHead');
    const textCol = this.ctx.make('Panel', head, '', 'SynclockSetRowText');
    const title = this.ctx.make('Label', textCol, '', 'SynclockSetRowTitle');
    title.text = spec.title;
    title.hittest = false;
    const desc = this.ctx.make('Label', textCol, '', 'SynclockSetRowDesc');
    desc.text = spec.desc;
    desc.hittest = false;

    const seg = this.ctx.make('Panel', row, spec.id, 'SynclockSegment');
    for (const opt of spec.options) {
      const btn = this.ctx.make(
        'Button',
        seg,
        `${spec.id}_${String(opt.value)}`,
        `SynclockSegBtn${spec.value === opt.value ? ' SynclockSelected' : ''}`,
      );
      const lbl = this.ctx.make('Label', btn, '', 'SynclockSegLabel');
      lbl.text = opt.label;
      lbl.hittest = false;
      btn.SetPanelEvent('onactivate', () => spec.onSelect(opt.value));
    }
  }
}
