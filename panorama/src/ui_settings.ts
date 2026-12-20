// Settings tab: in-place settingsRenderKey patching, master/safety toggles,
// and segmented option pickers.

import type { PanoramaPanel } from './panorama';
import {
  CACHE_CAP_OPTIONS_MB,
  MAP_LOAD_WAIT_OPTIONS_MS,
  StateSnapshot,
  GlamourSettings,
} from './protocol';
import {
  UiHostContext,
  buildAudioRestartNote,
  formatCacheLabel,
  formatWaitLabel,
  isPanelValid,
  setFlag,
  updateAudioRestartNote,
} from './ui_shared';

export class SettingsTabView {
  private settingsBuilt = false;

  constructor(private readonly ctx: UiHostContext) {}

  resetRenderCache(): void {
    this.settingsBuilt = false;
  }

  render(state: StateSnapshot): void {
    const body = this.ctx.getDrawer()?.FindChildTraverse('GlamourTabBody_settings');
    if (!isPanelValid(body)) return;

    const s: GlamourSettings = state.settings;
    if (this.settingsBuilt) {
      this.patchSettingsTabInPlace(body, state);
      return;
    }

    this.settingsBuilt = true;
    body.RemoveAndDeleteChildren?.();

    this.buildToggleRow(body, {
      id: 'GlamourSet_enabled',
      title: 'Enable Glamour',
      desc: 'Sync hero skins and sounds with other Glamour players in your matches.',
      value: s.enabled,
      isMaster: true,
      getValue: () => this.ctx.bridge.getState().settings.enabled,
      onToggle: (next) => this.ctx.patchSettings({ enabled: next }),
    });

    const safetyHdr = this.ctx.make('Label', body, 'GlamourSafetyHeader', 'GlamourSectionTitle');
    safetyHdr.text = 'Safety & Privacy';
    safetyHdr.hittest = false;

    this.buildToggleRow(body, {
      id: 'GlamourSet_hideNsfw',
      title: 'Hide NSFW Mods',
      desc: 'Block adult/NSFW mods automatically and show the default hero instead.',
      value: s.hideNsfw,
      getValue: () => this.ctx.bridge.getState().settings.hideNsfw,
      onToggle: (next) => this.ctx.patchSettings({ hideNsfw: next }),
    });

    this.buildToggleRow(body, {
      id: 'GlamourSet_streamerSfwOnly',
      title: 'Streamer Mode (Verified Safe Only)',
      desc: 'Only load GameBanana mods verified safe for streams.',
      value: s.streamerSfwOnly,
      getValue: () => this.ctx.bridge.getState().settings.streamerSfwOnly,
      onToggle: (next) => this.ctx.patchSettings({ streamerSfwOnly: next }),
    });

    this.buildToggleRow(body, {
      id: 'GlamourSet_allowStrangerCustomSkins',
      title: 'Auto-load Custom Skins',
      desc: 'Load safety-checked custom skins from strangers without clicking.',
      value: s.allowStrangerCustomSkins,
      getValue: () => this.ctx.bridge.getState().settings.allowStrangerCustomSkins,
      onToggle: (next) => this.ctx.patchSettings({ allowStrangerCustomSkins: next }),
    });

    this.buildToggleRow(body, {
      id: 'GlamourSet_allowStrangerCustomAudio',
      title: 'Auto-load Custom Audio',
      desc: 'Load safety-checked custom audio from strangers without clicking.',
      value: s.allowStrangerCustomAudio,
      getValue: () => this.ctx.bridge.getState().settings.allowStrangerCustomAudio,
      onToggle: (next) => this.ctx.patchSettings({ allowStrangerCustomAudio: next }),
    });
    buildAudioRestartNote(this.ctx, body, 'GlamourSettingsAudioRestart', state);

    const matchHdr = this.ctx.make('Label', body, 'GlamourMatchPrefHeader', 'GlamourSectionTitle');
    matchHdr.text = 'Match Behavior';
    matchHdr.hittest = false;

    this.buildSegmentRow(body, {
      id: 'GlamourSet_unmoddedPeerFallback',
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
      id: 'GlamourSet_maxDownloadWaitMs',
      title: 'Pre-Match Download Wait',
      desc: "How long to wait for other players' mods before loading into the match.",
      value: s.maxDownloadWaitMs,
      options: MAP_LOAD_WAIT_OPTIONS_MS.map((ms) => ({ value: ms, label: formatWaitLabel(ms) })),
      onSelect: (next) => this.ctx.patchSettings({ maxDownloadWaitMs: next }),
    });

    this.buildSegmentRow(body, {
      id: 'GlamourSet_cacheCapMb',
      title: 'Download Cache Limit',
      desc: "Disk space reserved for other players' downloaded mods.",
      value: s.cacheCapMb,
      options: CACHE_CAP_OPTIONS_MB.map((mb) => ({ value: mb, label: formatCacheLabel(mb) })),
      onSelect: (next) => this.ctx.patchSettings({ cacheCapMb: next }),
    });

  }

  private patchSettingsTabInPlace(body: PanoramaPanel, state: StateSnapshot): void {
    const s = state.settings;
    updateAudioRestartNote(body.FindChildTraverse('GlamourSettingsAudioRestart'), state);
    setFlag(body.FindChildTraverse('GlamourSet_enabled'), 'GlamourOn', s.enabled);
    setFlag(body.FindChildTraverse('GlamourSet_hideNsfw'), 'GlamourOn', s.hideNsfw);
    setFlag(body.FindChildTraverse('GlamourSet_streamerSfwOnly'), 'GlamourOn', s.streamerSfwOnly);
    setFlag(
      body.FindChildTraverse('GlamourSet_allowStrangerCustomSkins'),
      'GlamourOn',
      s.allowStrangerCustomSkins,
    );
    setFlag(
      body.FindChildTraverse('GlamourSet_allowStrangerCustomAudio'),
      'GlamourOn',
      s.allowStrangerCustomAudio,
    );

    const fallbackVal = s.vanillaWhenPeerUnmodded ? 'vanilla' : 'keep_local';
    setFlag(
      body.FindChildTraverse('GlamourSet_unmoddedPeerFallback_keep_local'),
      'GlamourSelected',
      fallbackVal === 'keep_local',
    );
    setFlag(
      body.FindChildTraverse('GlamourSet_unmoddedPeerFallback_vanilla'),
      'GlamourSelected',
      fallbackVal === 'vanilla',
    );
    for (const ms of MAP_LOAD_WAIT_OPTIONS_MS) {
      setFlag(
        body.FindChildTraverse(`GlamourSet_maxDownloadWaitMs_${ms}`),
        'GlamourSelected',
        s.maxDownloadWaitMs === ms,
      );
    }
    for (const mb of CACHE_CAP_OPTIONS_MB) {
      setFlag(
        body.FindChildTraverse(`GlamourSet_cacheCapMb_${mb}`),
        'GlamourSelected',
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
      `GlamourSetRow${spec.isMaster ? ' GlamourMasterRow' : ' GlamourChildRow'}`,
    );
    const head = this.ctx.make('Panel', row, '', 'GlamourSetRowHead');
    const textCol = this.ctx.make('Panel', head, '', 'GlamourSetRowText');
    const title = this.ctx.make('Label', textCol, '', 'GlamourSetRowTitle');
    title.text = spec.title;
    title.hittest = false;
    const desc = this.ctx.make('Label', textCol, '', 'GlamourSetRowDesc');
    desc.text = spec.desc;
    desc.hittest = false;

    const btn = this.ctx.make(
      'Button',
      head,
      spec.id,
      `GlamourToggle${spec.value ? ' GlamourOn' : ''}`,
    );
    const onText = this.ctx.make('Label', btn, '', 'GlamourToggleState GlamourToggleOnText');
    onText.text = 'On';
    onText.hittest = false;
    const offText = this.ctx.make('Label', btn, '', 'GlamourToggleState GlamourToggleOffText');
    offText.text = 'Off';
    offText.hittest = false;
    const thumb = this.ctx.make('Panel', btn, '', 'GlamourToggleThumb');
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
    const row = this.ctx.make('Panel', parent, '', 'GlamourSetRow GlamourChildRow');
    const head = this.ctx.make('Panel', row, '', 'GlamourSetRowHead');
    const textCol = this.ctx.make('Panel', head, '', 'GlamourSetRowText');
    const title = this.ctx.make('Label', textCol, '', 'GlamourSetRowTitle');
    title.text = spec.title;
    title.hittest = false;
    const desc = this.ctx.make('Label', textCol, '', 'GlamourSetRowDesc');
    desc.text = spec.desc;
    desc.hittest = false;

    const seg = this.ctx.make('Panel', row, spec.id, 'GlamourSegment');
    for (const opt of spec.options) {
      const btn = this.ctx.make(
        'Button',
        seg,
        `${spec.id}_${String(opt.value)}`,
        `GlamourSegBtn${spec.value === opt.value ? ' GlamourSelected' : ''}`,
      );
      const lbl = this.ctx.make('Label', btn, '', 'GlamourSegLabel');
      lbl.text = opt.label;
      lbl.hittest = false;
      btn.SetPanelEvent('onactivate', () => spec.onSelect(opt.value));
    }
  }
}
