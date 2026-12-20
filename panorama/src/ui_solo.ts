// My Mods (Solo) tab: Global universal packs, Modded/All hero portrait grid,
// live All search bar, hero detail view, Skin/Audio selectors, and quick skin reload banner.

import { portraitImageForHero } from './heroes';
import type { PanoramaPanel } from './panorama';
import type {
  GlobalPackState,
  InstalledModInfo,
  LocalHeroState,
  ModSlot,
  StateSnapshot,
} from './protocol';
import { audioRestartNote } from './sync_status';
import {
  SoloHeroFilter,
  UiHostContext,
  buildAudioRestartNote,
  compareAscii,
  formatLocalOnlyBadgeText,
  formatLocalOnlyExplanation,
  hideTextTooltip,
  isHeroModdedForSolo,
  isPanelValid,
  setFlag,
  updateAudioRestartNote,
} from './ui_shared';

function packIsActive(pack: GlobalPackState): boolean {
  return pack.activeHeroCount > 0 || pack.globalAudioActive === true;
}

export class SoloTabView {
  private heroFilter: SoloHeroFilter = 'modded';
  private heroFilterUserChosen = false;
  private selectedHeroSlug: string | null = null;
  private soloRenderKey = '';
  private soloGridItemsKey = '';
  private allSearchQuery = '';

  constructor(private readonly ctx: UiHostContext) {}

  resetRenderCache(): void {
    this.soloRenderKey = '';
    this.soloGridItemsKey = '';
  }

  selectHeroDetail(slug: string | null): void {
    this.selectedHeroSlug = slug;
    this.soloRenderKey = '';
    this.soloGridItemsKey = '';
    if (this.ctx.isOpen()) {
      this.render(this.ctx.bridge.getState());
      this.ctx.scrollBodiesToTop();
    }
  }

  getSelectedHeroSlug(): string | null {
    return this.selectedHeroSlug;
  }

  setHeroFilter(filter: SoloHeroFilter): void {
    const unchanged = this.heroFilterUserChosen && this.heroFilter === filter;
    this.heroFilter = filter;
    this.heroFilterUserChosen = true;
    if (!unchanged) {
      this.soloRenderKey = '';
      this.soloGridItemsKey = '';
    }
    if (this.ctx.isOpen()) {
      this.render(this.ctx.bridge.getState());
      if (!unchanged) this.ctx.scrollBodiesToTop();
    }
  }

  getHeroFilter(): SoloHeroFilter {
    return this.effectiveHeroFilter(this.ctx.bridge.getState());
  }

  getAllSearchQuery(): string {
    return this.allSearchQuery;
  }

  render(state: StateSnapshot): void {
    const body = this.ctx.getDrawer()?.FindChildTraverse('GlamourTabBody_solo');
    if (!isPanelValid(body)) return;

    const offline = this.ctx.isOffline();
    if (state.localHeroes.length === 0) {
      this.selectedHeroSlug = null;
      const emptyKey = `empty:${offline ? 'off' : 'on'}`;
      if (this.soloRenderKey === emptyKey) {
        updateAudioRestartNote(body.FindChildTraverse('GlamourSoloAudioRestart'), state);
        return;
      }
      this.soloRenderKey = emptyKey;
      this.soloGridItemsKey = '';
      body.RemoveAndDeleteChildren?.();
      buildAudioRestartNote(this.ctx, body, 'GlamourSoloAudioRestart', state);
      const box = this.ctx.make('Panel', body, 'GlamourSoloEmpty', 'GlamourEmptyCard');
      const title = this.ctx.make('Label', box, '', 'GlamourEmptyTitle');
      title.text = offline ? 'Waiting for Glamour' : 'No hero mods found yet';
      title.hittest = false;
      const desc = this.ctx.make('Label', box, '', 'GlamourEmptyDesc');
      desc.text = offline
        ? 'Launch Deadlock with Glamour enabled in Steam to swap hero skins and sounds without restarting.'
        : 'Install hero skins or sound packs with Deadlock Mod Manager (addons folder) or drop .vpk files in your Glamour library folder, then restart Deadlock.';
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

  private effectiveHeroFilter(state: StateSnapshot): SoloHeroFilter {
    if (this.heroFilterUserChosen) return this.heroFilter;
    if (state.localHeroes.length === 0) return this.heroFilter;
    const hasModded = state.localHeroes.some((h) => isHeroModdedForSolo(h));
    if (hasModded) return 'modded';
    if (state.globalPacks.length > 0) return 'global';
    return 'all';
  }

  private isMatchedModActive(
    state: StateSnapshot,
    hero: LocalHeroState,
    mod: InstalledModInfo,
  ): boolean {
    if ((mod.packHeroCount ?? 1) >= 2 && mod.packId) {
      const pack = state.globalPacks.find((p) => p.packId === mod.packId);
      if (pack) return packIsActive(pack);
    }
    return hero.activeSkinModId === mod.id || hero.activeAudioModId === mod.id;
  }

  private renderSoloFilterBar(
    body: PanoramaPanel,
    state: StateSnapshot,
    filter: SoloHeroFilter,
    moddedCount: number,
  ): void {
    const bar = this.ctx.make('Panel', body, 'GlamourSoloFilterBar', 'GlamourFilterBar');
    buildAudioRestartNote(this.ctx, body, 'GlamourSoloAudioRestart', state);
    const pills = this.ctx.make('Panel', bar, 'GlamourFilterPills', 'GlamourFilterPills');

    const globalCount = state.globalPacks.length;
    const globalBtn = this.ctx.make(
      'Button',
      pills,
      'GlamourFilterBtn_global',
      `GlamourFilterBtn${filter === 'global' ? ' GlamourSelected' : ''}`,
    );
    const globalLbl = this.ctx.make('Label', globalBtn, 'GlamourFilterLbl_global', 'GlamourFilterLabel');
    globalLbl.text = globalCount > 0 ? `Global (${globalCount})` : 'Global';
    globalLbl.hittest = false;
    globalBtn.SetPanelEvent('onactivate', () => {
      hideTextTooltip(this.ctx.api, globalBtn);
      this.setHeroFilter('global');
    });
    this.ctx.bindTooltip(
      globalBtn,
      'Toggle universal sound or graphics packs across all heroes at once.',
    );

    const moddedBtn = this.ctx.make(
      'Button',
      pills,
      'GlamourFilterBtn_modded',
      `GlamourFilterBtn${filter === 'modded' ? ' GlamourSelected' : ''}`,
    );
    const moddedLbl = this.ctx.make('Label', moddedBtn, 'GlamourFilterLbl_modded', 'GlamourFilterLabel');
    moddedLbl.text = `Modded (${moddedCount})`;
    moddedLbl.hittest = false;
    moddedBtn.SetPanelEvent('onactivate', () => this.setHeroFilter('modded'));

    const allBtn = this.ctx.make(
      'Button',
      pills,
      'GlamourFilterBtn_all',
      `GlamourFilterBtn${filter === 'all' ? ' GlamourSelected' : ''}`,
    );
    const allLbl = this.ctx.make('Label', allBtn, 'GlamourFilterLbl_all', 'GlamourFilterLabel');
    allLbl.text = `All (${state.localHeroes.length})`;
    allLbl.hittest = false;
    allBtn.SetPanelEvent('onactivate', () => this.setHeroFilter('all'));

    const rescanBtn = this.ctx.make('Button', bar, 'GlamourRescanBtn', 'GlamourRescanBtn');
    const rescanLbl = this.ctx.make('Label', rescanBtn, 'GlamourRescanLabel', 'GlamourRescanLabel');
    rescanLbl.text = 'Rescan';
    rescanLbl.hittest = false;
    rescanBtn.SetPanelEvent('onactivate', () => {
      hideTextTooltip(this.ctx.api, rescanBtn);
      this.ctx.sendOrWarn({ cmd: 'rescan_library' }, 'Rescanning mods...');
    });
    this.ctx.bindTooltip(
      rescanBtn,
      'Check your addons and library folders for newly added mods.',
    );
  }

  private renderSoloGrid(body: PanoramaPanel, state: StateSnapshot): void {
    const activeSlug = state.matchState.localHeroSlug;
    const filter = this.effectiveHeroFilter(state);
    const moddedCount = state.localHeroes.filter((h) => isHeroModdedForSolo(h)).length;

    if (filter === 'global') {
      this.renderGlobalPacksView(body, state, moddedCount);
      return;
    }

    const rawQuery = filter === 'all' ? this.allSearchQuery : '';
    const query = rawQuery.trim().toLowerCase();

    const basePool =
      filter === 'modded'
        ? state.localHeroes.filter((h) => isHeroModdedForSolo(h))
        : state.localHeroes;

    const visible = (
      query
        ? basePool.filter(
            (h) =>
              h.displayName.toLowerCase().includes(query) ||
              h.slug.toLowerCase().includes(query) ||
              h.installedMods.some((m) => m.name.toLowerCase().includes(query)),
          )
        : basePool
    )
      .slice()
      .sort((a, b) => {
        if (a.slug === activeSlug && b.slug !== activeSlug) return -1;
        if (b.slug === activeSlug && a.slug !== activeSlug) return 1;
        return compareAscii(a.displayName, b.displayName);
      });

    const matchedMods: Array<{ hero: LocalHeroState; mod: InstalledModInfo }> = [];
    if (filter === 'all' && query) {
      const seenPackIds = new Set<string>();
      for (const hero of visible) {
        const heroMatches =
          hero.displayName.toLowerCase().includes(query) ||
          hero.slug.toLowerCase().includes(query);
        for (const mod of hero.installedMods) {
          if (!heroMatches && !mod.name.toLowerCase().includes(query)) continue;
          if ((mod.packHeroCount ?? 1) >= 2 && mod.packId) {
            if (seenPackIds.has(mod.packId)) continue;
            seenPackIds.add(mod.packId);
          }
          matchedMods.push({ hero, mod });
        }
      }
    }

    const hasGlobalBanner = state.globalPacks.length > 0;
    const shellKey = `grid-shell:${filter}`;
    if (this.soloRenderKey !== shellKey) {
      this.soloRenderKey = shellKey;
      this.soloGridItemsKey = '';
      body.RemoveAndDeleteChildren?.();

      this.renderSoloFilterBar(body, state, filter, moddedCount);
      this.buildSkinReloadBanner(body, state);

      const banner = this.ctx.make('Button', body, 'GlamourGlobalJumpBanner', 'GlamourGlobalBanner');
      banner.style.visibility = hasGlobalBanner ? 'visible' : 'collapse';
      const bannerText = this.ctx.make('Label', banner, 'GlamourGlobalJumpText', 'GlamourGlobalBannerText');
      bannerText.text = hasGlobalBanner ? this.formatGlobalBannerText(state.globalPacks) : '';
      bannerText.hittest = false;
      const bannerAction = this.ctx.make('Label', banner, '', 'GlamourGlobalBannerAction');
      bannerAction.text = 'Manage >';
      bannerAction.hittest = false;
      banner.SetPanelEvent('onactivate', () => this.setHeroFilter('global'));

      if (filter === 'all') {
        this.buildAllSearchBar(body);
      }

      const hint = this.ctx.make('Label', body, 'GlamourGridHint', 'GlamourGridHint');
      hint.text = 'Click a hero portrait to pick their skin or sound pack.';
      hint.hittest = false;

      const host = this.ctx.make('Panel', body, 'GlamourHeroGridHost', '');
      host.style.width = '100%';
      host.style.flowChildren = 'down';
    }

    this.patchSoloGridChrome(body, state, moddedCount, filter);

    const gridHost = body.FindChildTraverse('GlamourHeroGridHost');
    if (!isPanelValid(gridHost)) return;

    const itemsKey = [
      filter,
      query ? `q:${query}` : 'noq',
      visible.map((h) => `${h.slug}:${h.displayName}`).join(','),
      matchedMods
        .map((e) => `${e.hero.slug}:${e.mod.id}:${e.mod.name}:${e.mod.packHeroCount ?? 1}`)
        .join(','),
    ].join('|');

    if (this.soloGridItemsKey === itemsKey) {
      this.patchSoloGridItemsInPlace(gridHost, state, visible, matchedMods);
      return;
    }

    this.soloGridItemsKey = itemsKey;
    gridHost.RemoveAndDeleteChildren?.();

    if (visible.length === 0) {
      const box = this.ctx.make('Panel', gridHost, 'GlamourGridEmpty', 'GlamourEmptyCard');
      const title = this.ctx.make('Label', box, '', 'GlamourEmptyTitle');
      title.text = query
        ? 'No matching heroes or mods'
        : state.globalPacks.length > 0
          ? 'No hero-specific mods active'
          : 'No modded heroes installed yet';
      title.hittest = false;
      const desc = this.ctx.make('Label', box, '', 'GlamourEmptyDesc');
      desc.text = query
        ? `No heroes or installed mods match "${rawQuery.trim()}". Click × to clear.`
        : state.globalPacks.length > 0
          ? 'Use Global above to toggle universal sound or graphics packs across all heroes, or click All to customize a single hero.'
          : 'Add hero skins or sound packs via Deadlock Mod Manager (addons folder), click Rescan above, or click All to browse the full roster.';
      desc.hittest = false;
      return;
    }

    const grid = this.ctx.make('Panel', gridHost, 'GlamourHeroGrid', 'GlamourHeroGrid');
    for (const hero of visible) {
      this.buildHeroPortraitTile(grid, state, hero, hero.slug === activeSlug);
    }

    if (matchedMods.length > 0) {
      const modsBox = this.ctx.make('Panel', gridHost, 'GlamourAllMatchedMods', 'GlamourModList');
      modsBox.style.marginTop = '8px';

      const modsTitle = this.ctx.make('Label', modsBox, 'GlamourAllMatchedModsTitle', 'GlamourSectionTitle');
      modsTitle.text = `Matching Mods (${matchedMods.length})`;
      modsTitle.hittest = false;

      for (const { hero, mod } of matchedMods) {
        const isUniversal = (mod.packHeroCount ?? 1) >= 2;
        const isActive = this.isMatchedModActive(state, hero, mod);
        const btn = this.ctx.make(
          'Button',
          modsBox,
          `GlamourSearchMod_${hero.slug}_${mod.id}`,
          `GlamourModBtn${isActive ? ' GlamourSelected' : ''}`,
        );
        const nameLbl = this.ctx.make('Label', btn, '', 'GlamourModName');
        nameLbl.text = mod.name;
        nameLbl.hittest = false;

        const heroTag = this.ctx.make('Label', btn, '', 'GlamourTag');
        heroTag.text = isUniversal ? `GLOBAL · ${mod.packHeroCount}H` : hero.displayName;
        heroTag.hittest = false;

        const activePill = this.ctx.make(
          'Label',
          btn,
          `GlamourSearchModAct_${hero.slug}_${mod.id}`,
          'GlamourActivePill',
        );
        activePill.text = 'ACTIVE';
        activePill.hittest = false;
        activePill.style.visibility = isActive ? 'visible' : 'collapse';

        btn.SetPanelEvent('onactivate', () => {
          if (isUniversal) {
            this.setHeroFilter('global');
          } else {
            this.selectHeroDetail(hero.slug);
          }
        });
      }
    }
  }

  private buildAllSearchBar(body: PanoramaPanel): void {
    const bar = this.ctx.make('Panel', body, 'GlamourAllSearchBar', 'GlamourAllSearchBar');
    bar.style.width = '100%';
    bar.style.flowChildren = 'right';
    bar.style.marginBottom = '8px';

    const wrap = this.ctx.make('Panel', bar, 'GlamourAllSearchWrap', '');
    wrap.style.width = 'fill-parent-flow( 1.0 )';
    wrap.style.height = '28px';

    const input = this.ctx.make('TextEntry', wrap, 'GlamourAllSearchInput', 'GlamourSearchInput');
    input.text = this.allSearchQuery;
    input.acceptsfocus = true;
    input.acceptsinput = true;
    input.hittest = true;
    input.SetMaxChars?.(64);
    input.style.width = '100%';
    input.style.height = '28px';

    const placeholder = this.ctx.make(
      'Label',
      wrap,
      'GlamourAllSearchPlaceholder',
      'GlamourSearchPlaceholder',
    );
    placeholder.text = 'Filter heroes or mods...';
    placeholder.hittest = false;
    placeholder.style.ignoreParentFlow = 'true';
    placeholder.style.verticalAlign = 'center';
    placeholder.style.visibility = this.allSearchQuery ? 'collapse' : 'visible';

    const clearBtn = this.ctx.make('Button', bar, 'GlamourAllSearchClear', 'GlamourSearchClearBtn');
    clearBtn.style.width = '28px';
    clearBtn.style.height = '28px';
    clearBtn.style.marginLeft = '6px';
    clearBtn.style.visibility = this.allSearchQuery ? 'visible' : 'collapse';

    const clearLbl = this.ctx.make('Label', clearBtn, 'GlamourAllSearchClearLbl', 'GlamourSearchClearLabel');
    clearLbl.text = '×';
    clearLbl.hittest = false;
    clearLbl.style.horizontalAlign = 'center';
    clearLbl.style.verticalAlign = 'center';

    const syncFromInput = (): void => {
      if (!isPanelValid(input)) return;
      const next = typeof input.text === 'string' ? input.text : '';
      if (next === this.allSearchQuery) return;
      this.allSearchQuery = next;
      if (this.ctx.isOpen()) {
        const soloBody = this.ctx.getDrawer()?.FindChildTraverse('GlamourTabBody_solo');
        if (isPanelValid(soloBody)) {
          this.renderSoloGrid(soloBody, this.ctx.bridge.getState());
        }
      }
    };

    input.SetPanelEvent('ontextentrychange', syncFromInput);
    input.SetPanelEvent('oninputsubmit', syncFromInput);
    clearBtn.SetPanelEvent('onactivate', () => {
      this.allSearchQuery = '';
      if (isPanelValid(input)) {
        input.text = '';
      }
      if (this.ctx.isOpen()) {
        const soloBody = this.ctx.getDrawer()?.FindChildTraverse('GlamourTabBody_solo');
        if (isPanelValid(soloBody)) {
          this.renderSoloGrid(soloBody, this.ctx.bridge.getState());
        }
      }
    });
  }

  private patchAllSearchBar(body: PanoramaPanel): void {
    const placeholder = body.FindChildTraverse('GlamourAllSearchPlaceholder');
    if (isPanelValid(placeholder)) {
      placeholder.style.visibility = this.allSearchQuery ? 'collapse' : 'visible';
    }
    const clearBtn = body.FindChildTraverse('GlamourAllSearchClear');
    if (isPanelValid(clearBtn)) {
      clearBtn.style.visibility = this.allSearchQuery ? 'visible' : 'collapse';
    }
  }

  private formatGlobalBannerText(packs: readonly GlobalPackState[]): string {
    const activePacks = packs.filter(packIsActive).length;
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
      const aActive = packIsActive(a) ? 1 : 0;
      const bActive = packIsActive(b) ? 1 : 0;
      if (aActive !== bActive) return bActive - aActive;
      if (b.heroCount !== a.heroCount) return b.heroCount - a.heroCount;
      return compareAscii(a.name, b.name);
    });

    const structureKey = [
      'global',
      state.mountMode ?? '',
      packs
        .map(
          (p) =>
            `${p.packId}:${p.name}:${p.heroCount}:${p.visualHeroCount ?? ''}:${p.audioHeroCount ?? ''}:${p.hasVisuals ? 1 : 0}:${p.hasAudio ? 1 : 0}:${p.safetyOk ? 1 : 0}:${p.unsafeHeroCount}:${p.nsfw ? 1 : 0}`,
        )
        .join(','),
    ].join('|');

    if (this.soloRenderKey === structureKey) {
      this.patchGlobalPacksInPlace(body, state, packs, moddedCount);
      return;
    }

    this.soloRenderKey = structureKey;
    this.soloGridItemsKey = '';
    body.RemoveAndDeleteChildren?.();

    this.renderSoloFilterBar(body, state, 'global', moddedCount);
    this.buildSkinReloadBanner(body, state);

    const hint = this.ctx.make('Label', body, 'GlamourGridHint', 'GlamourGridHint');
    hint.text =
      'Toggle multi-hero sound and visual packs at once. Enable All preserves dedicated single-hero skins; click All On to override.';
    hint.hittest = false;

    if (packs.length === 0) {
      const box = this.ctx.make('Panel', body, 'GlamourGlobalEmpty', 'GlamourEmptyCard');
      const title = this.ctx.make('Label', box, '', 'GlamourEmptyTitle');
      title.text = 'No universal packs detected';
      title.hittest = false;
      const desc = this.ctx.make('Label', box, '', 'GlamourEmptyDesc');
      desc.text =
        'Mods that span 2 or more heroes (like full SFX packs or multi-hero graphics packs) appear here for one-click enable/disable. Single-hero skins appear under Modded.';
      desc.hittest = false;
      return;
    }

    const list = this.ctx.make('Panel', body, 'GlamourGlobalList', 'GlamourGlobalList');
    for (const pack of packs) {
      this.buildGlobalPackCard(list, pack);
    }
  }

  private isGlobalPackAllOn(pack: GlobalPackState): boolean {
    if (pack.heroCount <= 0 || pack.globalAudioActive === false) return false;
    if (pack.hasVisuals && pack.hasAudio) {
      const visualTotal = pack.visualHeroCount ?? pack.heroCount;
      const audioTotal = pack.audioHeroCount ?? pack.heroCount;
      return pack.activeSkinCount >= visualTotal && pack.activeAudioCount >= audioTotal;
    }
    return pack.activeHeroCount >= pack.heroCount;
  }

  private isGlobalPackPartial(pack: GlobalPackState): boolean {
    return packIsActive(pack) && !this.isGlobalPackAllOn(pack);
  }

  private buildGlobalPackCard(parent: PanoramaPanel, pack: GlobalPackState): void {
    const isAllOn = this.isGlobalPackAllOn(pack);
    const isPartial = this.isGlobalPackPartial(pack);
    const cardCls = [
      'GlamourGlobalCard',
      isAllOn ? 'GlamourGlobalAllOn' : isPartial ? 'GlamourGlobalPartial' : '',
    ]
      .filter(Boolean)
      .join(' ');
    const card = this.ctx.make('Panel', parent, `GlamourGlobalCard_${pack.packId}`, cardCls);

    const topRow = this.ctx.make('Panel', card, '', 'GlamourGlobalTopRow');
    const info = this.ctx.make('Panel', topRow, '', 'GlamourGlobalInfo');

    const title = this.ctx.make('Label', info, `GlamourGlobalTitle_${pack.packId}`, 'GlamourGlobalTitle');
    title.text = pack.name;
    title.hittest = false;

    const metaRow = this.ctx.make('Panel', info, '', 'GlamourGlobalMetaRow');
    const typeTag = this.ctx.make('Label', metaRow, '', 'GlamourTag');
    typeTag.text =
      pack.hasVisuals && pack.hasAudio
        ? 'SKIN + SFX'
        : pack.hasAudio
          ? 'AUDIO'
          : 'VISUAL';
    typeTag.hittest = false;

    const countTag = this.ctx.make('Label', metaRow, '', 'GlamourTag');
    countTag.text = `${pack.heroCount} HEROES`;
    countTag.hittest = false;

    const statusTag = this.ctx.make(
      'Label',
      metaRow,
      `GlamourGlobalStatus_${pack.packId}`,
      this.globalPackStatusClass(pack),
    );
    statusTag.text = this.globalPackStatusText(pack);
    statusTag.hittest = false;

    if (!pack.safetyOk) {
      const warnTag = this.ctx.make('Label', metaRow, `GlamourGlobalLocalOnly_${pack.packId}`, 'GlamourTag GlamourTagWarn');
      warnTag.text = 'LOCAL ONLY';
      warnTag.hittest = true;
      this.ctx.bindTooltip(
        warnTag,
        `${pack.unsafeHeroCount} hero slice(s) exceeded online sync safety limits and will only play locally.`,
      );
    }

    const actions = this.ctx.make('Panel', topRow, '', 'GlamourGlobalActions');

    const enableBtn = this.ctx.make(
      'Button',
      actions,
      `GlamourGlobalOn_${pack.packId}`,
      'GlamourGlobalBtn GlamourGlobalBtnOn',
    );
    const enableLbl = this.ctx.make('Label', enableBtn, `GlamourGlobalOnLbl_${pack.packId}`, 'GlamourGlobalBtnLabel');
    enableLbl.text = isPartial ? 'All On' : 'Enable All';
    enableLbl.hittest = false;
    enableBtn.style.visibility = isAllOn ? 'collapse' : 'visible';
    enableBtn.SetPanelEvent('onactivate', () => {
      const latestState = this.ctx.bridge.getState();
      const cur = latestState.globalPacks.find((p) => p.packId === pack.packId) ?? pack;
      const directMode = latestState.mountMode === 'direct';
      const overrideCustom = this.isGlobalPackPartial(cur);
      const cmd = overrideCustom
        ? ({
            cmd: 'select_global_pack',
            packId: pack.packId,
            enabled: true,
            overrideCustom: true,
          } as const)
        : ({ cmd: 'select_global_pack', packId: pack.packId, enabled: true } as const);
      const notice =
        cur.hasAudio && !cur.hasVisuals
          ? directMode
            ? `${cur.name} enabled across ${cur.heroCount} heroes (restart Deadlock to apply)`
            : `${cur.name} enabled across ${cur.heroCount} heroes`
          : overrideCustom
            ? `${cur.name} applied to all ${cur.heroCount} heroes`
            : cur.heroCount >= 10
              ? `${cur.name} enabled (custom hero skins preserved)`
              : `${cur.name} enabled across ${cur.heroCount} heroes`;
      this.ctx.sendOrWarn(cmd, notice);
    });

    const disableBtn = this.ctx.make(
      'Button',
      actions,
      `GlamourGlobalOff_${pack.packId}`,
      'GlamourGlobalBtn GlamourGlobalBtnOff',
    );
    const disableLbl = this.ctx.make('Label', disableBtn, `GlamourGlobalOffLbl_${pack.packId}`, 'GlamourGlobalBtnLabel');
    disableLbl.text = isPartial ? 'All Off' : 'Disable All';
    disableLbl.hittest = false;
    disableBtn.style.visibility = isAllOn || isPartial ? 'visible' : 'collapse';
    disableBtn.SetPanelEvent('onactivate', () => {
      const latestState = this.ctx.bridge.getState();
      const cur = latestState.globalPacks.find((p) => p.packId === pack.packId) ?? pack;
      const directMode = latestState.mountMode === 'direct';
      this.ctx.sendOrWarn(
        { cmd: 'select_global_pack', packId: pack.packId, enabled: false },
        cur.hasAudio && !cur.hasVisuals && directMode
          ? `${cur.name} disabled across all heroes (restart Deadlock to apply)`
          : `${cur.name} disabled across all heroes`,
      );
    });

    if (pack.hasVisuals && pack.hasAudio) {
      const slotRow = this.ctx.make('Panel', card, '', 'GlamourGlobalSlotRow');
      const visualTotal = pack.visualHeroCount ?? pack.heroCount;
      const audioTotal = pack.audioHeroCount ?? pack.heroCount;

      const skinOn = pack.activeSkinCount > 0;
      const skinBtn = this.ctx.make(
        'Button',
        slotRow,
        `GlamourGlobalSkin_${pack.packId}`,
        `GlamourMiniToggle${skinOn ? ' GlamourOn' : ''}`,
      );
      const skinLbl = this.ctx.make('Label', skinBtn, `GlamourGlobalSkinLbl_${pack.packId}`, 'GlamourMiniToggleLabel');
      skinLbl.text = skinOn ? `Visuals: ${pack.activeSkinCount}/${visualTotal}` : 'Visuals: Off';
      skinLbl.hittest = false;
      skinBtn.SetPanelEvent('onactivate', () => {
        const latestState = this.ctx.bridge.getState();
        const cur = latestState.globalPacks.find((p) => p.packId === pack.packId) ?? pack;
        const turnOn = cur.activeSkinCount === 0;
        this.ctx.sendOrWarn(
          { cmd: 'select_global_pack', packId: pack.packId, enabled: turnOn, slot: 'skin' },
          turnOn ? `${cur.name} visuals enabled` : `${cur.name} visuals disabled`,
        );
      });

      const audioOn = pack.activeAudioCount > 0 || pack.globalAudioActive === true;
      const audioBtn = this.ctx.make(
        'Button',
        slotRow,
        `GlamourGlobalAudio_${pack.packId}`,
        `GlamourMiniToggle${audioOn ? ' GlamourOn' : ''}`,
      );
      const audioLbl = this.ctx.make('Label', audioBtn, `GlamourGlobalAudioLbl_${pack.packId}`, 'GlamourMiniToggleLabel');
      audioLbl.text = audioOn ? `Audio: ${pack.activeAudioCount}/${audioTotal}` : 'Audio: Off';
      audioLbl.hittest = false;
      audioBtn.SetPanelEvent('onactivate', () => {
        const latestState = this.ctx.bridge.getState();
        const cur = latestState.globalPacks.find((p) => p.packId === pack.packId) ?? pack;
        const directMode = latestState.mountMode === 'direct';
        const turnOn = cur.activeAudioCount === 0 && !cur.globalAudioActive;
        this.ctx.sendOrWarn(
          { cmd: 'select_global_pack', packId: pack.packId, enabled: turnOn, slot: 'audio' },
          turnOn
            ? directMode
              ? `${cur.name} audio enabled (restart Deadlock to apply)`
              : `${cur.name} audio enabled`
            : directMode
              ? `${cur.name} audio disabled (restart Deadlock to apply)`
              : `${cur.name} audio disabled`,
        );
      });
    }
  }

  private globalPackStatusText(pack: GlobalPackState): string {
    if (pack.activeHeroCount <= 0) return pack.globalAudioActive ? 'GLOBAL AUDIO ON' : 'OFF';
    if (pack.globalAudioActive === false) return 'GLOBAL AUDIO OFF';
    if (this.isGlobalPackAllOn(pack)) return 'ALL ON';
    if (pack.hasVisuals && pack.hasAudio && pack.activeHeroCount >= pack.heroCount) {
      return 'PARTIAL';
    }
    return `${pack.activeHeroCount}/${pack.heroCount} ON`;
  }

  private globalPackStatusClass(pack: GlobalPackState): string {
    if (!packIsActive(pack)) return 'GlamourTag';
    if (this.isGlobalPackAllOn(pack)) return 'GlamourTag GlamourTagGood';
    return 'GlamourTag GlamourTagWarn';
  }

  private patchGlobalPacksInPlace(
    body: PanoramaPanel,
    state: StateSnapshot,
    packs: readonly GlobalPackState[],
    moddedCount: number,
  ): void {
    const globalLbl = body.FindChildTraverse('GlamourFilterLbl_global');
    if (isPanelValid(globalLbl)) {
      globalLbl.text = packs.length > 0 ? `Global (${packs.length})` : 'Global';
    }
    const moddedLbl = body.FindChildTraverse('GlamourFilterLbl_modded');
    if (isPanelValid(moddedLbl)) moddedLbl.text = `Modded (${moddedCount})`;
    const allLbl = body.FindChildTraverse('GlamourFilterLbl_all');
    if (isPanelValid(allLbl)) allLbl.text = `All (${state.localHeroes.length})`;
    setFlag(body.FindChildTraverse('GlamourFilterBtn_global'), 'GlamourSelected', true);
    setFlag(body.FindChildTraverse('GlamourFilterBtn_modded'), 'GlamourSelected', false);
    setFlag(body.FindChildTraverse('GlamourFilterBtn_all'), 'GlamourSelected', false);
    updateAudioRestartNote(body.FindChildTraverse('GlamourSoloAudioRestart'), state);
    this.patchSkinReloadBanner(body, state);

    for (const pack of packs) {
      const isAllOn = this.isGlobalPackAllOn(pack);
      const isPartial = this.isGlobalPackPartial(pack);
      const card = body.FindChildTraverse(`GlamourGlobalCard_${pack.packId}`);
      setFlag(card, 'GlamourGlobalAllOn', isAllOn);
      setFlag(card, 'GlamourGlobalPartial', isPartial);

      const statusTag = body.FindChildTraverse(`GlamourGlobalStatus_${pack.packId}`);
      if (isPanelValid(statusTag)) {
        statusTag.text = this.globalPackStatusText(pack);
        setFlag(statusTag, 'GlamourTagGood', isAllOn);
        setFlag(statusTag, 'GlamourTagWarn', isPartial);
      }

      const onBtn = body.FindChildTraverse(`GlamourGlobalOn_${pack.packId}`);
      if (isPanelValid(onBtn)) onBtn.style.visibility = isAllOn ? 'collapse' : 'visible';
      const onLbl = body.FindChildTraverse(`GlamourGlobalOnLbl_${pack.packId}`);
      if (isPanelValid(onLbl)) onLbl.text = isPartial ? 'All On' : 'Enable All';

      const offBtn = body.FindChildTraverse(`GlamourGlobalOff_${pack.packId}`);
      if (isPanelValid(offBtn)) offBtn.style.visibility = isAllOn || isPartial ? 'visible' : 'collapse';
      const offLbl = body.FindChildTraverse(`GlamourGlobalOffLbl_${pack.packId}`);
      if (isPanelValid(offLbl)) offLbl.text = isPartial ? 'All Off' : 'Disable All';

      if (pack.hasVisuals && pack.hasAudio) {
        const visualTotal = pack.visualHeroCount ?? pack.heroCount;
        const audioTotal = pack.audioHeroCount ?? pack.heroCount;
        const skinOn = pack.activeSkinCount > 0;
        setFlag(body.FindChildTraverse(`GlamourGlobalSkin_${pack.packId}`), 'GlamourOn', skinOn);
        const skinLbl = body.FindChildTraverse(`GlamourGlobalSkinLbl_${pack.packId}`);
        if (isPanelValid(skinLbl)) {
          skinLbl.text = skinOn ? `Visuals: ${pack.activeSkinCount}/${visualTotal}` : 'Visuals: Off';
        }
        const audioOn = pack.activeAudioCount > 0 || pack.globalAudioActive === true;
        setFlag(body.FindChildTraverse(`GlamourGlobalAudio_${pack.packId}`), 'GlamourOn', audioOn);
        const audioLbl = body.FindChildTraverse(`GlamourGlobalAudioLbl_${pack.packId}`);
        if (isPanelValid(audioLbl)) {
          audioLbl.text = audioOn ? `Audio: ${pack.activeAudioCount}/${audioTotal}` : 'Audio: Off';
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
      'GlamourHeroTile',
      isCurrentHero ? 'GlamourCurrentHero' : '',
      isActive ? 'GlamourTileActive' : '',
      !hasAnyInstalled ? 'GlamourTileEmpty' : '',
    ]
      .filter(Boolean)
      .join(' ');

    const tile = this.ctx.make('Button', parent, `GlamourHeroTile_${hero.slug}`, cls);

    const img = this.ctx.make('Image', tile, `GlamourHeroImg_${hero.slug}`, 'GlamourHeroPortraitImg');
    img.hittest = false;
    try {
      const src = portraitImageForHero(hero.slug, state.localHeroes);
      if (img.SetImage) img.SetImage(src);
      if (img.SetScaling) img.SetScaling('stretch-to-cover-preserve-aspect');
    } catch {
      // ignore mock or image errors
    }

    const scrim = this.ctx.make('Panel', tile, '', 'GlamourHeroTileScrim');
    scrim.hittest = false;

    const namePlate = this.ctx.make('Label', tile, `GlamourTileName_${hero.slug}`, 'GlamourTileName');
    namePlate.text = hero.displayName;
    namePlate.hittest = false;

    const badge = this.ctx.make(
      'Label',
      tile,
      `GlamourTileBadge_${hero.slug}`,
      this.tileBadgeClass(hasSkin, hasAudio, hero.installedMods.length),
    );
    badge.text = this.tileBadgeText(hasSkin, hasAudio, hero.installedMods.length, this.heroShared(state, hero));
    badge.hittest = false;
    badge.style.visibility = badge.text ? 'visible' : 'collapse';

    const nowBadge = this.ctx.make('Label', tile, `GlamourTileNow_${hero.slug}`, 'GlamourTileNow');
    nowBadge.text = 'NOW';
    nowBadge.hittest = false;
    nowBadge.style.visibility = isCurrentHero ? 'visible' : 'collapse';

    tile.SetPanelEvent('onactivate', () => {
      try {
        this.ctx.api.DispatchEvent('CitadelUIHideTextTooltip', tile);
      } catch {
        // ignore
      }
      this.selectHeroDetail(hero.slug);
    });
    tile.SetPanelEvent('onmouseover', () => {
      const latest = this.ctx.bridge.getState().localHeroes.find((h) => h.slug === hero.slug) ?? hero;
      const tip = this.formatHeroTooltip(latest);
      try {
        this.ctx.api.DispatchEvent('CitadelUIShowTextTooltip', tile, tip);
      } catch {
        // ignore
      }
    });
    tile.SetPanelEvent('onmouseout', () => {
      try {
        this.ctx.api.DispatchEvent('CitadelUIHideTextTooltip', tile);
      } catch {
        // ignore
      }
    });
  }

  private patchSoloGridChrome(
    body: PanoramaPanel,
    state: StateSnapshot,
    moddedCount: number,
    filter: SoloHeroFilter,
  ): void {
    const globalLbl = body.FindChildTraverse('GlamourFilterLbl_global');
    if (isPanelValid(globalLbl)) {
      globalLbl.text =
        state.globalPacks.length > 0 ? `Global (${state.globalPacks.length})` : 'Global';
    }
    const moddedLbl = body.FindChildTraverse('GlamourFilterLbl_modded');
    if (isPanelValid(moddedLbl)) moddedLbl.text = `Modded (${moddedCount})`;
    const allLbl = body.FindChildTraverse('GlamourFilterLbl_all');
    if (isPanelValid(allLbl)) allLbl.text = `All (${state.localHeroes.length})`;
    const hasGlobalBanner = state.globalPacks.length > 0;
    const jumpBanner = body.FindChildTraverse('GlamourGlobalJumpBanner');
    if (isPanelValid(jumpBanner)) {
      jumpBanner.style.visibility = hasGlobalBanner ? 'visible' : 'collapse';
    }
    const jumpText = body.FindChildTraverse('GlamourGlobalJumpText');
    if (isPanelValid(jumpText) && hasGlobalBanner) {
      jumpText.text = this.formatGlobalBannerText(state.globalPacks);
    }
    setFlag(body.FindChildTraverse('GlamourFilterBtn_global'), 'GlamourSelected', filter === 'global');
    setFlag(body.FindChildTraverse('GlamourFilterBtn_modded'), 'GlamourSelected', filter === 'modded');
    setFlag(body.FindChildTraverse('GlamourFilterBtn_all'), 'GlamourSelected', filter === 'all');
    updateAudioRestartNote(body.FindChildTraverse('GlamourSoloAudioRestart'), state);
    this.patchSkinReloadBanner(body, state);
    if (filter === 'all') {
      this.patchAllSearchBar(body);
    }
  }

  private patchSoloGridItemsInPlace(
    gridHost: PanoramaPanel,
    state: StateSnapshot,
    visible: readonly LocalHeroState[],
    matchedMods: ReadonlyArray<{ hero: LocalHeroState; mod: InstalledModInfo }>,
  ): void {
    const activeSlug = state.matchState.localHeroSlug;
    for (const hero of visible) {
      const hasSkin = hero.activeSkinModId !== null;
      const hasAudio = hero.activeAudioModId !== null;
      const isCurrentHero = hero.slug === activeSlug;
      const tile = gridHost.FindChildTraverse(`GlamourHeroTile_${hero.slug}`);
      setFlag(tile, 'GlamourCurrentHero', isCurrentHero);
      setFlag(tile, 'GlamourTileActive', hasSkin || hasAudio);
      setFlag(tile, 'GlamourTileEmpty', hero.installedMods.length === 0);

      const badge = gridHost.FindChildTraverse(`GlamourTileBadge_${hero.slug}`);
      if (isPanelValid(badge)) {
        const text = this.tileBadgeText(hasSkin, hasAudio, hero.installedMods.length, this.heroShared(state, hero));
        badge.text = text;
        badge.style.visibility = text ? 'visible' : 'collapse';
        setFlag(badge, 'GlamourTileBadgeActive', hasSkin || hasAudio);
        setFlag(badge, 'GlamourTileBadgeAudio', !hasSkin && hasAudio);
      }
      const nowBadge = gridHost.FindChildTraverse(`GlamourTileNow_${hero.slug}`);
      if (isPanelValid(nowBadge)) {
        nowBadge.style.visibility = isCurrentHero ? 'visible' : 'collapse';
      }
    }

    for (const { hero, mod } of matchedMods) {
      const isActive = this.isMatchedModActive(state, hero, mod);
      setFlag(
        gridHost.FindChildTraverse(`GlamourSearchMod_${hero.slug}_${mod.id}`),
        'GlamourSelected',
        isActive,
      );
      const pill = gridHost.FindChildTraverse(`GlamourSearchModAct_${hero.slug}_${mod.id}`);
      if (isPanelValid(pill)) {
        pill.style.visibility = isActive ? 'visible' : 'collapse';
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

  private formatAudioHintText(state: StateSnapshot): string {
    const note = audioRestartNote(state.connected && state.audioRestartPending);
    if (note) return note;
    if (state.mountMode === 'direct') {
      return 'Direct-file mode: audio changes apply after restarting Deadlock.';
    }
    return 'Switches live immediately — no restart needed.';
  }

  private renderSoloDetail(body: PanoramaPanel, state: StateSnapshot, hero: LocalHeroState): void {
    const visualMods = hero.installedMods.filter((m) => m.hasVisuals);
    const audioMods = hero.installedMods.filter((m) => m.hasAudio);
    const structureKey = [
      'detail',
      hero.slug,
      hero.displayName,
      state.mountMode ?? '',
      visualMods
        .map(
          (m) =>
            `${m.id}:${m.name}:${m.hasVisuals ? 1 : 0}:${m.hasAudio ? 1 : 0}:${m.nsfw ? 1 : 0}:${m.packHeroCount ?? 1}:${m.skinSafetyOk ?? m.safetyOk ? 1 : 0}:${m.localOnly ? 1 : 0}:${m.corrupt ? 1 : 0}:${m.sliceByteSize ?? 0}:${m.safetyReason ?? ''}`,
        )
        .join(','),
      audioMods
        .map(
          (m) =>
            `${m.id}:${m.name}:${m.hasVisuals ? 1 : 0}:${m.hasAudio ? 1 : 0}:${m.nsfw ? 1 : 0}:${m.packHeroCount ?? 1}:${m.audioSafetyOk ?? m.safetyOk ? 1 : 0}:${m.localOnly ? 1 : 0}:${m.corrupt ? 1 : 0}:${m.sliceByteSize ?? 0}:${m.safetyReason ?? ''}`,
        )
        .join(','),
    ].join('|');

    if (this.soloRenderKey === structureKey) {
      this.patchSoloDetailInPlace(body, state, hero, visualMods, audioMods);
      return;
    }

    this.soloRenderKey = structureKey;
    this.soloGridItemsKey = '';
    body.RemoveAndDeleteChildren?.();

    const isCurrentHero = state.matchState.localHeroSlug === hero.slug;

    // Header: Back button + 1-click Reset to Default button
    const topBar = this.ctx.make('Panel', body, 'GlamourDetailTop', 'GlamourDetailTop');
    const backBtn = this.ctx.make('Button', topBar, 'GlamourBackBtn', 'GlamourBackBtn');
    const backLbl = this.ctx.make('Label', backBtn, '', 'GlamourBackLabel');
    backLbl.text = '< All Heroes';
    backLbl.hittest = false;
    backBtn.SetPanelEvent('onactivate', () => this.selectHeroDetail(null));

    const spacer = this.ctx.make('Panel', topBar, '', 'GlamourFlexSpacer');
    spacer.hittest = false;

    const hasAnyActive = hero.activeSkinModId !== null || hero.activeAudioModId !== null;
    const resetBtn = this.ctx.make('Button', topBar, `GlamourResetHero_${hero.slug}`, 'GlamourResetBtn');
    resetBtn.style.visibility = hasAnyActive ? 'visible' : 'collapse';
    const resetLbl = this.ctx.make('Label', resetBtn, '', 'GlamourResetLabel');
    resetLbl.text = 'Reset to Default';
    resetLbl.hittest = false;
    resetBtn.SetPanelEvent('onactivate', () => {
      this.ctx.sendOrWarn(
        { cmd: 'select_local_mod', heroSlug: hero.slug, modId: null, slot: 'both' },
        'Reset to default hero & sounds',
      );
    });

    const header = this.ctx.make(
      'Panel',
      body,
      `GlamourDetailHeader_${hero.slug}`,
      `GlamourDetailHeader${isCurrentHero ? ' GlamourCurrentHero' : ''}`,
    );

    const portraitWrap = this.ctx.make('Panel', header, '', 'GlamourDetailPortraitWrap');
    portraitWrap.hittest = false;
    const portrait = this.ctx.make('Image', portraitWrap, `GlamourDetailImg_${hero.slug}`, 'GlamourDetailPortrait');
    portrait.hittest = false;
    try {
      const src = portraitImageForHero(hero.slug, state.localHeroes);
      if (portrait.SetImage) portrait.SetImage(src);
      if (portrait.SetScaling) portrait.SetScaling('stretch-to-cover-preserve-aspect');
    } catch {
      // ignore
    }

    const meta = this.ctx.make('Panel', header, '', 'GlamourDetailMeta');
    const nameRow = this.ctx.make('Panel', meta, '', 'GlamourDetailNameRow');
    const nameLbl = this.ctx.make('Label', nameRow, 'GlamourDetailHeroName', 'GlamourDetailHeroName');
    nameLbl.text = hero.displayName;
    nameLbl.hittest = false;

    const playingTag = this.ctx.make('Label', nameRow, 'GlamourDetailPlayingTag', 'GlamourTag');
    playingTag.text = 'PLAYING';
    playingTag.hittest = false;
    playingTag.style.visibility = isCurrentHero ? 'visible' : 'collapse';

    const summaryLbl = this.ctx.make('Label', meta, 'GlamourDetailSummary', 'GlamourDetailSummary');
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
      this.formatAudioHintText(state),
      audioMods,
      hero.activeAudioModId,
    );

    // Per-hero match sharing toggles right inside the hero detail view
    const syncHdr = this.ctx.make(
      'Label',
      body,
      `GlamourDetailSync_${hero.slug}`,
      'GlamourSectionTitle',
    );
    syncHdr.text = 'Match Sharing';
    syncHdr.hittest = false;

    const shareEnabled =
      hero.slug in state.settings.perHeroShare
        ? state.settings.perHeroShare[hero.slug]
        : hero.shareEnabled;
    const preferLocal =
      hero.slug in state.settings.perHeroPreferLocal
        ? state.settings.perHeroPreferLocal[hero.slug]
        : hero.preferLocal;

    this.buildDetailToggleRow(body, {
      id: `GlamourDetailShare_${hero.slug}`,
      title: 'Show mine to others',
      desc: 'Let other Glamour players see and hear your mod when you play this hero.',
      value: shareEnabled,
      onToggle: () => {
        const cur = this.ctx.bridge.getState();
        const curHero = cur.localHeroes.find((h) => h.slug === hero.slug) ?? hero;
        const curVal =
          hero.slug in cur.settings.perHeroShare
            ? cur.settings.perHeroShare[hero.slug]
            : curHero.shareEnabled;
        this.ctx.patchSettings({ perHeroShare: { [hero.slug]: !curVal } });
      },
    });

    this.buildDetailToggleRow(body, {
      id: `GlamourDetailSeeOthers_${hero.slug}`,
      title: "See others' mods",
      desc: "See other players' mods on this hero. Turn off to always show yours.",
      value: !preferLocal,
      onToggle: () => {
        const cur = this.ctx.bridge.getState();
        const curHero = cur.localHeroes.find((h) => h.slug === hero.slug) ?? hero;
        const curPrefer =
          hero.slug in cur.settings.perHeroPreferLocal
            ? cur.settings.perHeroPreferLocal[hero.slug]
            : curHero.preferLocal;
        this.ctx.patchSettings({ perHeroPreferLocal: { [hero.slug]: !curPrefer } });
      },
    });
  }

  private buildDetailToggleRow(
    parent: PanoramaPanel,
    spec: {
      id: string;
      title: string;
      desc: string;
      value: boolean;
      onToggle: () => void;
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

    btn.SetPanelEvent('onactivate', () => spec.onToggle());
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
    const title = this.ctx.make('Label', parent, `GlamourSlotTitle_${slot}`, 'GlamourSectionTitle');
    title.text = heading;
    title.hittest = false;

    const hint = this.ctx.make('Label', parent, `GlamourSlotHint_${slot}`, 'GlamourSectionHint');
    hint.text = subtitle;
    hint.hittest = false;

    const list = this.ctx.make('Panel', parent, `GlamourSlotList_${slot}`, 'GlamourModList');
    const prefix = slot === 'skin' ? 'GlamourSkinBtn' : 'GlamourAudioBtn';
    const vanillaLabel = slot === 'skin' ? 'Default Skin' : 'Default Sounds';

    const vanillaBtn = this.ctx.make(
      'Button',
      list,
      `${prefix}_${hero.slug}_vanilla`,
      `GlamourModBtn${activeModId === null ? ' GlamourSelected' : ''}`,
    );
    const vanillaName = this.ctx.make('Label', vanillaBtn, '', 'GlamourModName');
    vanillaName.text = vanillaLabel;
    vanillaName.hittest = false;
    const vanillaActive = this.ctx.make(
      'Label',
      vanillaBtn,
      `${prefix}_act_${hero.slug}_vanilla`,
      'GlamourActivePill',
    );
    vanillaActive.text = 'ACTIVE';
    vanillaActive.hittest = false;
    vanillaActive.style.visibility = activeModId === null ? 'visible' : 'collapse';
    vanillaBtn.SetPanelEvent('onactivate', () => {
      const directMode = this.ctx.bridge.getState().mountMode === 'direct';
      this.ctx.sendOrWarn(
        { cmd: 'select_local_mod', heroSlug: hero.slug, modId: null, slot },
        slot === 'skin'
          ? directMode
            ? 'Default skin — restart Deadlock to apply'
            : 'Default skin — applies on next map load'
          : directMode
            ? 'Default sounds — restart Deadlock to apply'
            : 'Default sounds selected',
      );
    });

    if (mods.length === 0) {
      const noneLbl = this.ctx.make('Label', list, `GlamourSlotNone_${slot}`, 'GlamourSlotEmpty');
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
      const bothSlotsSafe = (mod.skinSafetyOk ?? mod.safetyOk) && (mod.audioSafetyOk ?? mod.safetyOk);
      const isLocalOnly = !isCorrupt && (!slotSafe || (mod.localOnly === true && bothSlotsSafe));
      const cls = `GlamourModBtn${selected ? ' GlamourSelected' : ''}${isCorrupt ? ' GlamourUnsafe' : ''}`;
      const btn = this.ctx.make('Button', list, `${prefix}_${hero.slug}_${mod.id}`, cls);

      let rowContainer = btn;
      if (isLocalOnly) {
        btn.style.flowChildren = 'down';
        rowContainer = this.ctx.make('Panel', btn, '', '');
        rowContainer.style.width = '100%';
        rowContainer.style.flowChildren = 'right';
        rowContainer.hittest = false;
      }

      const modLbl = this.ctx.make('Label', rowContainer, '', 'GlamourModName');
      modLbl.text = mod.name;
      modLbl.hittest = false;

      if ((mod.packHeroCount ?? 1) >= 2) {
        const t = this.ctx.make('Label', rowContainer, '', 'GlamourTag');
        t.text = `GLOBAL · ${mod.packHeroCount}H`;
        t.hittest = false;
      }
      if (mod.hasVisuals && mod.hasAudio) {
        const t = this.ctx.make('Label', rowContainer, '', 'GlamourTag');
        t.text = 'SKIN + SFX';
        t.hittest = false;
      }
      if (mod.nsfw) {
        const t = this.ctx.make('Label', rowContainer, '', 'GlamourTag GlamourTagWarn');
        t.text = 'NSFW';
        t.hittest = false;
      }
      if (isCorrupt) {
        const t = this.ctx.make(
          'Label',
          rowContainer,
          `${prefix}_blk_${hero.slug}_${mod.id}`,
          'GlamourTag GlamourTagDanger',
        );
        t.text = 'BLOCKED';
        t.hittest = false;
      } else if (isLocalOnly) {
        const t = this.ctx.make(
          'Label',
          rowContainer,
          `${prefix}_loc_${hero.slug}_${mod.id}`,
          'GlamourTag GlamourTagWarn',
        );
        t.text = formatLocalOnlyBadgeText(mod);
        t.hittest = false;
      }

      const activePill = this.ctx.make(
        'Label',
        rowContainer,
        `${prefix}_act_${hero.slug}_${mod.id}`,
        'GlamourActivePill',
      );
      activePill.text = 'ACTIVE';
      activePill.hittest = false;
      activePill.style.visibility = selected ? 'visible' : 'collapse';

      if (isLocalOnly) {
        const explanation = formatLocalOnlyExplanation(mod);
        const subLbl = this.ctx.make(
          'Label',
          btn,
          `${prefix}_reason_${hero.slug}_${mod.id}`,
          'GlamourLocalOnlyReason',
        );
        subLbl.text = explanation;
        subLbl.hittest = false;
        subLbl.style.width = '100%';
        subLbl.style.marginTop = '3px';
        subLbl.style.fontSize = '11px';
        subLbl.style.color = '#E9CD8ACC';
        this.ctx.bindTooltip(btn, explanation);
      } else if (isCorrupt && mod.safetyReason) {
        this.ctx.bindTooltip(btn, `Blocked: ${mod.safetyReason}`);
      }

      btn.SetPanelEvent('onactivate', () => {
        hideTextTooltip(this.ctx.api, btn);
        if (isCorrupt) {
          this.ctx.flashNotice(
            mod.safetyReason
              ? `Blocked: ${mod.safetyReason}`
              : 'Blocked by safety check (corrupt or unsupported asset)',
          );
          return;
        }
        const directMode = this.ctx.bridge.getState().mountMode === 'direct';
        const okNotice = isLocalOnly
          ? `${mod.name} active locally (not synced${mod.safetyReason ? `: ${mod.safetyReason}` : ''})`
          : slot === 'skin'
            ? directMode
              ? `${mod.name} queued — restart Deadlock to apply`
              : `${mod.name} queued — applies on next map load`
            : directMode
              ? `${mod.name} queued — restart Deadlock to apply`
              : `${mod.name} selected`;
        this.ctx.sendOrWarn({ cmd: 'select_local_mod', heroSlug: hero.slug, modId: mod.id, slot }, okNotice);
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
    const resetBtn = body.FindChildTraverse(`GlamourResetHero_${hero.slug}`);
    if (isPanelValid(resetBtn)) resetBtn.style.visibility = hasAnyActive ? 'visible' : 'collapse';

    setFlag(body.FindChildTraverse(`GlamourDetailHeader_${hero.slug}`), 'GlamourCurrentHero', isCurrentHero);
    const playingTag = body.FindChildTraverse('GlamourDetailPlayingTag');
    if (isPanelValid(playingTag)) playingTag.style.visibility = isCurrentHero ? 'visible' : 'collapse';
    const summaryLbl = body.FindChildTraverse('GlamourDetailSummary');
    if (isPanelValid(summaryLbl)) summaryLbl.text = this.formatHeroActiveSummary(hero);
    this.patchSkinReloadBanner(body, state);
    const skinHint = body.FindChildTraverse('GlamourSlotHint_skin');
    if (isPanelValid(skinHint)) {
      skinHint.text = this.formatSkinHintText(state);
    }
    const audioHint = body.FindChildTraverse('GlamourSlotHint_audio');
    if (isPanelValid(audioHint)) {
      audioHint.text = this.formatAudioHintText(state);
    }

    const setRowActive = (prefix: string, idSuffix: string, active: boolean): void => {
      setFlag(body.FindChildTraverse(`${prefix}_${hero.slug}_${idSuffix}`), 'GlamourSelected', active);
      const pill = body.FindChildTraverse(`${prefix}_act_${hero.slug}_${idSuffix}`);
      if (isPanelValid(pill)) pill.style.visibility = active ? 'visible' : 'collapse';
    };

    setRowActive('GlamourSkinBtn', 'vanilla', hero.activeSkinModId === null);
    for (const mod of visualMods) {
      setRowActive('GlamourSkinBtn', mod.id, hero.activeSkinModId === mod.id);
    }

    setRowActive('GlamourAudioBtn', 'vanilla', hero.activeAudioModId === null);
    for (const mod of audioMods) {
      setRowActive('GlamourAudioBtn', mod.id, hero.activeAudioModId === mod.id);
    }

    const shareEnabled =
      hero.slug in state.settings.perHeroShare
        ? state.settings.perHeroShare[hero.slug]
        : hero.shareEnabled;
    const preferLocal =
      hero.slug in state.settings.perHeroPreferLocal
        ? state.settings.perHeroPreferLocal[hero.slug]
        : hero.preferLocal;
    setFlag(body.FindChildTraverse(`GlamourDetailShare_${hero.slug}`), 'GlamourOn', shareEnabled);
    setFlag(body.FindChildTraverse(`GlamourDetailSeeOthers_${hero.slug}`), 'GlamourOn', !preferLocal);
  }

  private skinReloadBannerVisible(state: StateSnapshot): boolean {
    return (
      !this.ctx.isOffline() &&
      state.mountMode !== 'direct' &&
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
    const banner = this.ctx.make('Panel', body, 'GlamourSkinReloadBanner', 'GlamourSkinReloadBanner');
    banner.style.visibility = this.skinReloadBannerVisible(state) ? 'visible' : 'collapse';

    const txt = this.ctx.make('Label', banner, 'GlamourSkinReloadText', 'GlamourSkinReloadText');
    txt.text = this.formatSkinReloadText(state);
    txt.hittest = false;

    const btn = this.ctx.make('Button', banner, 'GlamourApplySkinNowBtn', 'GlamourSkinReloadBtn');
    const lbl = this.ctx.make('Label', btn, 'GlamourApplySkinNowLbl', 'GlamourSkinReloadBtnLabel');
    lbl.text = 'Apply Skin Now';
    lbl.hittest = false;
    btn.SetPanelEvent('onactivate', () => {
      hideTextTooltip(this.ctx.api, btn);
      this.triggerQuickSkinReload(this.ctx.bridge.getState());
    });
    this.ctx.bindTooltip(
      btn,
      'Reloads your local solo Hideout or Sandbox (~1-2s) so the new 3D skin appears immediately. Never active in online matches or parties.',
    );
  }

  private patchSkinReloadBanner(body: PanoramaPanel, state: StateSnapshot): void {
    const banner = body.FindChildTraverse('GlamourSkinReloadBanner');
    if (isPanelValid(banner)) {
      banner.style.visibility = this.skinReloadBannerVisible(state) ? 'visible' : 'collapse';
    }
    const txt = body.FindChildTraverse('GlamourSkinReloadText');
    if (isPanelValid(txt)) {
      txt.text = this.formatSkinReloadText(state);
    }
  }

  private triggerQuickSkinReload(state: StateSnapshot): void {
    if (state.mountMode === 'direct' || state.matchState.inMatch || !state.matchState.canQuickReloadSkin) return;
    const map = state.matchState.currentMap;
    if (map !== 'dl_hideout' && map !== 'new_player_basics' && map !== 'hero_testing') return;
    this.ctx.close();
    try {
      if (map === 'new_player_basics') {
        this.ctx.api.DispatchEvent('CitadelStartHeroTesting', false);
      } else {
        this.ctx.api.DispatchEvent('CitadelConCommand', 'gameui_hide');
        this.ctx.api.DispatchEvent('CitadelConCommand', `map ${map}`);
      }
    } catch (err) {
      this.ctx.safeMsg(`[Glamour] quick skin reload error: ${String(err)}`);
    }
  }

  private heroShared(state: StateSnapshot, hero: LocalHeroState): boolean {
    return hero.slug in state.settings.perHeroShare
      ? state.settings.perHeroShare[hero.slug]
      : hero.shareEnabled;
  }

  private tileBadgeText(hasSkin: boolean, hasAudio: boolean, installedCount: number, shared: boolean): string {
    if ((hasSkin || hasAudio) && !shared) return 'NOT SHARED';
    if (hasSkin && hasAudio) return 'BOTH';
    if (hasSkin) return 'SKIN';
    if (hasAudio) return 'SFX';
    if (installedCount > 0) return `+${installedCount}`;
    return '';
  }

  private tileBadgeClass(hasSkin: boolean, hasAudio: boolean, installedCount: number): string {
    if (hasSkin) return 'GlamourTileBadge GlamourTileBadgeActive';
    if (hasAudio) return 'GlamourTileBadge GlamourTileBadgeActive GlamourTileBadgeAudio';
    if (installedCount > 0) return 'GlamourTileBadge';
    return 'GlamourTileBadge';
  }

  private formatHeroActiveSummary(hero: LocalHeroState): string {
    const skinMod = hero.installedMods.find((m) => m.id === hero.activeSkinModId) ?? null;
    const audioMod = hero.installedMods.find((m) => m.id === hero.activeAudioModId) ?? null;
    return `Skin: ${skinMod ? skinMod.name : 'Default'}  ·  SFX: ${audioMod ? audioMod.name : 'Default'}`;
  }

  private formatHeroTooltip(hero: LocalHeroState): string {
    return `${hero.displayName} — ${this.formatHeroActiveSummary(hero)}`;
  }
}
