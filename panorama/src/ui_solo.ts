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
import {
  SoloHeroFilter,
  UiHostContext,
  compareAscii,
  formatLocalOnlyBadgeText,
  formatLocalOnlyExplanation,
  hideTextTooltip,
  isHeroModdedForSolo,
  isPanelValid,
  setFlag,
} from './ui_shared';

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
    const body = this.ctx.getDrawer()?.FindChildTraverse('SynclockTabBody_solo');
    if (!isPanelValid(body)) return;

    const offline = this.ctx.isOffline();
    if (state.localHeroes.length === 0) {
      this.selectedHeroSlug = null;
      const emptyKey = `empty:${offline ? 'off' : 'on'}`;
      if (this.soloRenderKey === emptyKey) return;
      this.soloRenderKey = emptyKey;
      this.soloGridItemsKey = '';
      body.RemoveAndDeleteChildren?.();
      const box = this.ctx.make('Panel', body, 'SynclockSoloEmpty', 'SynclockEmptyCard');
      const title = this.ctx.make('Label', box, '', 'SynclockEmptyTitle');
      title.text = offline ? 'Waiting for Synclock' : 'No hero mods found yet';
      title.hittest = false;
      const desc = this.ctx.make('Label', box, '', 'SynclockEmptyDesc');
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
      if (pack) return pack.activeHeroCount > 0;
    }
    return hero.activeSkinModId === mod.id || hero.activeAudioModId === mod.id;
  }

  private renderSoloFilterBar(
    body: PanoramaPanel,
    state: StateSnapshot,
    filter: SoloHeroFilter,
    moddedCount: number,
  ): void {
    const bar = this.ctx.make('Panel', body, 'SynclockSoloFilterBar', 'SynclockFilterBar');
    const pills = this.ctx.make('Panel', bar, 'SynclockFilterPills', 'SynclockFilterPills');

    const globalCount = state.globalPacks.length;
    const globalBtn = this.ctx.make(
      'Button',
      pills,
      'SynclockFilterBtn_global',
      `SynclockFilterBtn${filter === 'global' ? ' SynclockSelected' : ''}`,
    );
    const globalLbl = this.ctx.make('Label', globalBtn, 'SynclockFilterLbl_global', 'SynclockFilterLabel');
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
      'SynclockFilterBtn_modded',
      `SynclockFilterBtn${filter === 'modded' ? ' SynclockSelected' : ''}`,
    );
    const moddedLbl = this.ctx.make('Label', moddedBtn, 'SynclockFilterLbl_modded', 'SynclockFilterLabel');
    moddedLbl.text = `Modded (${moddedCount})`;
    moddedLbl.hittest = false;
    moddedBtn.SetPanelEvent('onactivate', () => this.setHeroFilter('modded'));

    const allBtn = this.ctx.make(
      'Button',
      pills,
      'SynclockFilterBtn_all',
      `SynclockFilterBtn${filter === 'all' ? ' SynclockSelected' : ''}`,
    );
    const allLbl = this.ctx.make('Label', allBtn, 'SynclockFilterLbl_all', 'SynclockFilterLabel');
    allLbl.text = `All (${state.localHeroes.length})`;
    allLbl.hittest = false;
    allBtn.SetPanelEvent('onactivate', () => this.setHeroFilter('all'));

    const rescanBtn = this.ctx.make('Button', bar, 'SynclockRescanBtn', 'SynclockRescanBtn');
    const rescanLbl = this.ctx.make('Label', rescanBtn, 'SynclockRescanLabel', 'SynclockRescanLabel');
    rescanLbl.text = 'Rescan';
    rescanLbl.hittest = false;
    rescanBtn.SetPanelEvent('onactivate', () => {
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

      const banner = this.ctx.make('Button', body, 'SynclockGlobalJumpBanner', 'SynclockGlobalBanner');
      banner.style.visibility = hasGlobalBanner ? 'visible' : 'collapse';
      const bannerText = this.ctx.make('Label', banner, 'SynclockGlobalJumpText', 'SynclockGlobalBannerText');
      bannerText.text = hasGlobalBanner ? this.formatGlobalBannerText(state.globalPacks) : '';
      bannerText.hittest = false;
      const bannerAction = this.ctx.make('Label', banner, '', 'SynclockGlobalBannerAction');
      bannerAction.text = 'Manage >';
      bannerAction.hittest = false;
      banner.SetPanelEvent('onactivate', () => this.setHeroFilter('global'));

      if (filter === 'all') {
        this.buildAllSearchBar(body);
      }

      const hint = this.ctx.make('Label', body, 'SynclockGridHint', 'SynclockGridHint');
      hint.text = 'Click a hero portrait to pick their skin or sound pack.';
      hint.hittest = false;

      const host = this.ctx.make('Panel', body, 'SynclockHeroGridHost', '');
      host.style.width = '100%';
      host.style.flowChildren = 'down';
    }

    this.patchSoloGridChrome(body, state, moddedCount, filter);

    const gridHost = body.FindChildTraverse('SynclockHeroGridHost');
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
      const box = this.ctx.make('Panel', gridHost, 'SynclockGridEmpty', 'SynclockEmptyCard');
      const title = this.ctx.make('Label', box, '', 'SynclockEmptyTitle');
      title.text = query
        ? 'No matching heroes or mods'
        : state.globalPacks.length > 0
          ? 'No hero-specific mods active'
          : 'No modded heroes installed yet';
      title.hittest = false;
      const desc = this.ctx.make('Label', box, '', 'SynclockEmptyDesc');
      desc.text = query
        ? `No heroes or installed mods match "${rawQuery.trim()}". Click × to clear.`
        : state.globalPacks.length > 0
          ? 'Use Global above to toggle universal sound or graphics packs across all heroes, or click All to customize a single hero.'
          : 'Add hero skins or sound packs via Deadlock Mod Manager (addons folder), click Rescan above, or click All to browse the full roster.';
      desc.hittest = false;
      return;
    }

    const grid = this.ctx.make('Panel', gridHost, 'SynclockHeroGrid', 'SynclockHeroGrid');
    for (const hero of visible) {
      this.buildHeroPortraitTile(grid, state, hero, hero.slug === activeSlug);
    }

    if (matchedMods.length > 0) {
      const modsBox = this.ctx.make('Panel', gridHost, 'SynclockAllMatchedMods', 'SynclockModList');
      modsBox.style.marginTop = '8px';

      const modsTitle = this.ctx.make('Label', modsBox, 'SynclockAllMatchedModsTitle', 'SynclockSectionTitle');
      modsTitle.text = `Matching Mods (${matchedMods.length})`;
      modsTitle.hittest = false;

      for (const { hero, mod } of matchedMods) {
        const isUniversal = (mod.packHeroCount ?? 1) >= 2;
        const isActive = this.isMatchedModActive(state, hero, mod);
        const btn = this.ctx.make(
          'Button',
          modsBox,
          `SynclockSearchMod_${hero.slug}_${mod.id}`,
          `SynclockModBtn${isActive ? ' SynclockSelected' : ''}`,
        );
        const nameLbl = this.ctx.make('Label', btn, '', 'SynclockModName');
        nameLbl.text = mod.name;
        nameLbl.hittest = false;

        const heroTag = this.ctx.make('Label', btn, '', 'SynclockTag');
        heroTag.text = isUniversal ? `GLOBAL · ${mod.packHeroCount}H` : hero.displayName;
        heroTag.hittest = false;

        const activePill = this.ctx.make(
          'Label',
          btn,
          `SynclockSearchModAct_${hero.slug}_${mod.id}`,
          'SynclockActivePill',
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
    const bar = this.ctx.make('Panel', body, 'SynclockAllSearchBar', 'SynclockAllSearchBar');
    bar.style.width = '100%';
    bar.style.flowChildren = 'right';
    bar.style.marginBottom = '8px';

    const wrap = this.ctx.make('Panel', bar, 'SynclockAllSearchWrap', '');
    wrap.style.width = 'fill-parent-flow( 1.0 )';
    wrap.style.height = '28px';

    const input = this.ctx.make('TextEntry', wrap, 'SynclockAllSearchInput', 'SynclockSearchInput');
    input.text = this.allSearchQuery;
    input.acceptsfocus = true;
    input.acceptsinput = true;
    input.hittest = true;
    input.SetMaxChars?.(64);
    input.style.width = '100%';
    input.style.height = '28px';
    input.style.padding = '4px 8px';
    input.style.borderRadius = '2px';
    input.style.border = '1px solid #D4B47555';
    input.style.backgroundColor = '#0E100CE6';
    input.style.color = '#FFEFD7';
    input.style.fontSize = '12px';

    const placeholder = this.ctx.make(
      'Label',
      wrap,
      'SynclockAllSearchPlaceholder',
      'SynclockSearchPlaceholder',
    );
    placeholder.text = 'Filter heroes or mods...';
    placeholder.hittest = false;
    placeholder.style.ignoreParentFlow = 'true';
    placeholder.style.verticalAlign = 'center';
    placeholder.style.marginLeft = '9px';
    placeholder.style.fontSize = '12px';
    placeholder.style.color = '#FFEFD766';
    placeholder.style.visibility = this.allSearchQuery ? 'collapse' : 'visible';

    const clearBtn = this.ctx.make('Button', bar, 'SynclockAllSearchClear', 'SynclockSearchClearBtn');
    clearBtn.style.width = '28px';
    clearBtn.style.height = '28px';
    clearBtn.style.marginLeft = '6px';
    clearBtn.style.borderRadius = '2px';
    clearBtn.style.border = '1px solid #D4B47555';
    clearBtn.style.backgroundColor = '#12140F';
    clearBtn.style.visibility = this.allSearchQuery ? 'visible' : 'collapse';

    const clearLbl = this.ctx.make('Label', clearBtn, 'SynclockAllSearchClearLbl', 'SynclockSearchClearLabel');
    clearLbl.text = '×';
    clearLbl.hittest = false;
    clearLbl.style.horizontalAlign = 'center';
    clearLbl.style.verticalAlign = 'center';
    clearLbl.style.fontSize = '14px';
    clearLbl.style.color = '#FFEFD7CC';

    const syncFromInput = (): void => {
      if (!isPanelValid(input)) return;
      const next = typeof input.text === 'string' ? input.text : '';
      if (next === this.allSearchQuery) return;
      this.allSearchQuery = next;
      if (this.ctx.isOpen()) {
        const soloBody = this.ctx.getDrawer()?.FindChildTraverse('SynclockTabBody_solo');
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
        const soloBody = this.ctx.getDrawer()?.FindChildTraverse('SynclockTabBody_solo');
        if (isPanelValid(soloBody)) {
          this.renderSoloGrid(soloBody, this.ctx.bridge.getState());
        }
      }
    });
  }

  private patchAllSearchBar(body: PanoramaPanel): void {
    const placeholder = body.FindChildTraverse('SynclockAllSearchPlaceholder');
    if (isPanelValid(placeholder)) {
      placeholder.style.visibility = this.allSearchQuery ? 'collapse' : 'visible';
    }
    const clearBtn = body.FindChildTraverse('SynclockAllSearchClear');
    if (isPanelValid(clearBtn)) {
      clearBtn.style.visibility = this.allSearchQuery ? 'visible' : 'collapse';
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

    const hint = this.ctx.make('Label', body, 'SynclockGridHint', 'SynclockGridHint');
    hint.text =
      'Toggle multi-hero sound and visual packs at once. Enable All preserves dedicated single-hero skins; click All On to override.';
    hint.hittest = false;

    if (packs.length === 0) {
      const box = this.ctx.make('Panel', body, 'SynclockGlobalEmpty', 'SynclockEmptyCard');
      const title = this.ctx.make('Label', box, '', 'SynclockEmptyTitle');
      title.text = 'No universal packs detected';
      title.hittest = false;
      const desc = this.ctx.make('Label', box, '', 'SynclockEmptyDesc');
      desc.text =
        'Mods that span 2 or more heroes (like full SFX packs or multi-hero graphics packs) appear here for one-click enable/disable. Single-hero skins appear under Modded.';
      desc.hittest = false;
      return;
    }

    const list = this.ctx.make('Panel', body, 'SynclockGlobalList', 'SynclockGlobalList');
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
    const card = this.ctx.make('Panel', parent, `SynclockGlobalCard_${pack.packId}`, cardCls);

    const topRow = this.ctx.make('Panel', card, '', 'SynclockGlobalTopRow');
    const info = this.ctx.make('Panel', topRow, '', 'SynclockGlobalInfo');

    const title = this.ctx.make('Label', info, `SynclockGlobalTitle_${pack.packId}`, 'SynclockGlobalTitle');
    title.text = pack.name;
    title.hittest = false;

    const metaRow = this.ctx.make('Panel', info, '', 'SynclockGlobalMetaRow');
    const typeTag = this.ctx.make('Label', metaRow, '', 'SynclockTag');
    typeTag.text =
      pack.hasVisuals && pack.hasAudio
        ? 'SKIN + SFX'
        : pack.hasAudio
          ? 'AUDIO'
          : 'VISUAL';
    typeTag.hittest = false;

    const countTag = this.ctx.make('Label', metaRow, '', 'SynclockTag');
    countTag.text = `${pack.heroCount} HEROES`;
    countTag.hittest = false;

    const statusTag = this.ctx.make(
      'Label',
      metaRow,
      `SynclockGlobalStatus_${pack.packId}`,
      this.globalPackStatusClass(pack),
    );
    statusTag.text = this.globalPackStatusText(pack);
    statusTag.hittest = false;

    if (!pack.safetyOk) {
      const warnTag = this.ctx.make('Label', metaRow, `SynclockGlobalLocalOnly_${pack.packId}`, 'SynclockTag SynclockTagWarn');
      warnTag.text = 'LOCAL ONLY';
      warnTag.hittest = true;
      this.ctx.bindTooltip(
        warnTag,
        `${pack.unsafeHeroCount} hero slice(s) exceeded online sync safety limits and will only play locally.`,
      );
    }

    const actions = this.ctx.make('Panel', topRow, '', 'SynclockGlobalActions');

    const enableBtn = this.ctx.make(
      'Button',
      actions,
      `SynclockGlobalOn_${pack.packId}`,
      'SynclockGlobalBtn SynclockGlobalBtnOn',
    );
    const enableLbl = this.ctx.make('Label', enableBtn, `SynclockGlobalOnLbl_${pack.packId}`, 'SynclockGlobalBtnLabel');
    enableLbl.text = isPartial ? 'All On' : 'Enable All';
    enableLbl.hittest = false;
    enableBtn.style.visibility = isAllOn ? 'collapse' : 'visible';
    enableBtn.SetPanelEvent('onactivate', () => {
      const latestState = this.ctx.bridge.getState();
      const cur = latestState.globalPacks.find((p) => p.packId === pack.packId) ?? pack;
      const directMode = latestState.mountMode === 'direct';
      const overrideCustom = cur.activeHeroCount > 0 && cur.activeHeroCount < cur.heroCount;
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
            : `${cur.name} enabled live across ${cur.heroCount} heroes!`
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
      `SynclockGlobalOff_${pack.packId}`,
      'SynclockGlobalBtn SynclockGlobalBtnOff',
    );
    const disableLbl = this.ctx.make('Label', disableBtn, `SynclockGlobalOffLbl_${pack.packId}`, 'SynclockGlobalBtnLabel');
    disableLbl.text = isPartial ? 'All Off' : 'Disable All';
    disableLbl.hittest = false;
    disableBtn.style.visibility = isAllOn || isPartial ? 'visible' : 'collapse';
    disableBtn.SetPanelEvent('onactivate', () => {
      const latestState = this.ctx.bridge.getState();
      const cur = latestState.globalPacks.find((p) => p.packId === pack.packId) ?? pack;
      const directMode = latestState.mountMode === 'direct';
      this.ctx.sendOrWarn(
        { cmd: 'select_global_pack', packId: pack.packId, enabled: false },
        cur.hasAudio && !cur.hasVisuals
          ? directMode
            ? `${cur.name} disabled across all heroes (restart Deadlock to apply)`
            : `${cur.name} disabled live across all heroes`
          : `${cur.name} disabled across all heroes`,
      );
    });

    if (pack.hasVisuals && pack.hasAudio) {
      const slotRow = this.ctx.make('Panel', card, '', 'SynclockGlobalSlotRow');
      const visualTotal = pack.visualHeroCount ?? pack.heroCount;
      const audioTotal = pack.audioHeroCount ?? pack.heroCount;

      const skinOn = pack.activeSkinCount > 0;
      const skinBtn = this.ctx.make(
        'Button',
        slotRow,
        `SynclockGlobalSkin_${pack.packId}`,
        `SynclockMiniToggle${skinOn ? ' SynclockOn' : ''}`,
      );
      const skinLbl = this.ctx.make('Label', skinBtn, `SynclockGlobalSkinLbl_${pack.packId}`, 'SynclockMiniToggleLabel');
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

      const audioOn = pack.activeAudioCount > 0;
      const audioBtn = this.ctx.make(
        'Button',
        slotRow,
        `SynclockGlobalAudio_${pack.packId}`,
        `SynclockMiniToggle${audioOn ? ' SynclockOn' : ''}`,
      );
      const audioLbl = this.ctx.make('Label', audioBtn, `SynclockGlobalAudioLbl_${pack.packId}`, 'SynclockMiniToggleLabel');
      audioLbl.text = audioOn ? `Audio: ${pack.activeAudioCount}/${audioTotal}` : 'Audio: Off';
      audioLbl.hittest = false;
      audioBtn.SetPanelEvent('onactivate', () => {
        const latestState = this.ctx.bridge.getState();
        const cur = latestState.globalPacks.find((p) => p.packId === pack.packId) ?? pack;
        const directMode = latestState.mountMode === 'direct';
        const turnOn = cur.activeAudioCount === 0;
        this.ctx.sendOrWarn(
          { cmd: 'select_global_pack', packId: pack.packId, enabled: turnOn, slot: 'audio' },
          turnOn
            ? directMode
              ? `${cur.name} audio enabled (restart Deadlock to apply)`
              : `${cur.name} audio enabled live!`
            : directMode
              ? `${cur.name} audio disabled (restart Deadlock to apply)`
              : `${cur.name} audio disabled live`,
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
        const visualTotal = pack.visualHeroCount ?? pack.heroCount;
        const audioTotal = pack.audioHeroCount ?? pack.heroCount;
        const skinOn = pack.activeSkinCount > 0;
        setFlag(body.FindChildTraverse(`SynclockGlobalSkin_${pack.packId}`), 'SynclockOn', skinOn);
        const skinLbl = body.FindChildTraverse(`SynclockGlobalSkinLbl_${pack.packId}`);
        if (isPanelValid(skinLbl)) {
          skinLbl.text = skinOn ? `Visuals: ${pack.activeSkinCount}/${visualTotal}` : 'Visuals: Off';
        }
        const audioOn = pack.activeAudioCount > 0;
        setFlag(body.FindChildTraverse(`SynclockGlobalAudio_${pack.packId}`), 'SynclockOn', audioOn);
        const audioLbl = body.FindChildTraverse(`SynclockGlobalAudioLbl_${pack.packId}`);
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
      'SynclockHeroTile',
      isCurrentHero ? 'SynclockCurrentHero' : '',
      isActive ? 'SynclockTileActive' : '',
      !hasAnyInstalled ? 'SynclockTileEmpty' : '',
    ]
      .filter(Boolean)
      .join(' ');

    const tile = this.ctx.make('Button', parent, `SynclockHeroTile_${hero.slug}`, cls);

    const img = this.ctx.make('Image', tile, `SynclockHeroImg_${hero.slug}`, 'SynclockHeroPortraitImg');
    img.hittest = false;
    try {
      const src = portraitImageForHero(hero.slug, state.localHeroes);
      if (img.SetImage) img.SetImage(src);
      if (img.SetScaling) img.SetScaling('stretch-to-cover-preserve-aspect');
    } catch {
      // ignore mock or image errors
    }

    const scrim = this.ctx.make('Panel', tile, '', 'SynclockHeroTileScrim');
    scrim.hittest = false;

    const namePlate = this.ctx.make('Label', tile, `SynclockTileName_${hero.slug}`, 'SynclockTileName');
    namePlate.text = hero.displayName;
    namePlate.hittest = false;

    const badge = this.ctx.make(
      'Label',
      tile,
      `SynclockTileBadge_${hero.slug}`,
      this.tileBadgeClass(hasSkin, hasAudio, hero.installedMods.length),
    );
    badge.text = this.tileBadgeText(hasSkin, hasAudio, hero.installedMods.length);
    badge.hittest = false;
    badge.style.visibility = badge.text ? 'visible' : 'collapse';

    const nowBadge = this.ctx.make('Label', tile, `SynclockTileNow_${hero.slug}`, 'SynclockTileNow');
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
    const globalLbl = body.FindChildTraverse('SynclockFilterLbl_global');
    if (isPanelValid(globalLbl)) {
      globalLbl.text =
        state.globalPacks.length > 0 ? `Global (${state.globalPacks.length})` : 'Global';
    }
    const moddedLbl = body.FindChildTraverse('SynclockFilterLbl_modded');
    if (isPanelValid(moddedLbl)) moddedLbl.text = `Modded (${moddedCount})`;
    const allLbl = body.FindChildTraverse('SynclockFilterLbl_all');
    if (isPanelValid(allLbl)) allLbl.text = `All (${state.localHeroes.length})`;
    const hasGlobalBanner = state.globalPacks.length > 0;
    const jumpBanner = body.FindChildTraverse('SynclockGlobalJumpBanner');
    if (isPanelValid(jumpBanner)) {
      jumpBanner.style.visibility = hasGlobalBanner ? 'visible' : 'collapse';
    }
    const jumpText = body.FindChildTraverse('SynclockGlobalJumpText');
    if (isPanelValid(jumpText) && hasGlobalBanner) {
      jumpText.text = this.formatGlobalBannerText(state.globalPacks);
    }
    setFlag(body.FindChildTraverse('SynclockFilterBtn_global'), 'SynclockSelected', filter === 'global');
    setFlag(body.FindChildTraverse('SynclockFilterBtn_modded'), 'SynclockSelected', filter === 'modded');
    setFlag(body.FindChildTraverse('SynclockFilterBtn_all'), 'SynclockSelected', filter === 'all');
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
      const tile = gridHost.FindChildTraverse(`SynclockHeroTile_${hero.slug}`);
      setFlag(tile, 'SynclockCurrentHero', isCurrentHero);
      setFlag(tile, 'SynclockTileActive', hasSkin || hasAudio);
      setFlag(tile, 'SynclockTileEmpty', hero.installedMods.length === 0);

      const badge = gridHost.FindChildTraverse(`SynclockTileBadge_${hero.slug}`);
      if (isPanelValid(badge)) {
        const text = this.tileBadgeText(hasSkin, hasAudio, hero.installedMods.length);
        badge.text = text;
        badge.style.visibility = text ? 'visible' : 'collapse';
        setFlag(badge, 'SynclockTileBadgeActive', hasSkin || hasAudio);
        setFlag(badge, 'SynclockTileBadgeAudio', !hasSkin && hasAudio);
      }
      const nowBadge = gridHost.FindChildTraverse(`SynclockTileNow_${hero.slug}`);
      if (isPanelValid(nowBadge)) {
        nowBadge.style.visibility = isCurrentHero ? 'visible' : 'collapse';
      }
    }

    for (const { hero, mod } of matchedMods) {
      const isActive = this.isMatchedModActive(state, hero, mod);
      setFlag(
        gridHost.FindChildTraverse(`SynclockSearchMod_${hero.slug}_${mod.id}`),
        'SynclockSelected',
        isActive,
      );
      const pill = gridHost.FindChildTraverse(`SynclockSearchModAct_${hero.slug}_${mod.id}`);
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
    const topBar = this.ctx.make('Panel', body, 'SynclockDetailTop', 'SynclockDetailTop');
    const backBtn = this.ctx.make('Button', topBar, 'SynclockBackBtn', 'SynclockBackBtn');
    const backLbl = this.ctx.make('Label', backBtn, '', 'SynclockBackLabel');
    backLbl.text = '< All Heroes';
    backLbl.hittest = false;
    backBtn.SetPanelEvent('onactivate', () => this.selectHeroDetail(null));

    const spacer = this.ctx.make('Panel', topBar, '', 'SynclockFlexSpacer');
    spacer.hittest = false;

    const hasAnyActive = hero.activeSkinModId !== null || hero.activeAudioModId !== null;
    const resetBtn = this.ctx.make('Button', topBar, `SynclockResetHero_${hero.slug}`, 'SynclockResetBtn');
    resetBtn.style.visibility = hasAnyActive ? 'visible' : 'collapse';
    const resetLbl = this.ctx.make('Label', resetBtn, '', 'SynclockResetLabel');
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
      `SynclockDetailHeader_${hero.slug}`,
      `SynclockDetailHeader${isCurrentHero ? ' SynclockCurrentHero' : ''}`,
    );

    const portraitWrap = this.ctx.make('Panel', header, '', 'SynclockDetailPortraitWrap');
    portraitWrap.hittest = false;
    const portrait = this.ctx.make('Image', portraitWrap, `SynclockDetailImg_${hero.slug}`, 'SynclockDetailPortrait');
    portrait.hittest = false;
    try {
      const src = portraitImageForHero(hero.slug, state.localHeroes);
      if (portrait.SetImage) portrait.SetImage(src);
      if (portrait.SetScaling) portrait.SetScaling('stretch-to-cover-preserve-aspect');
    } catch {
      // ignore
    }

    const meta = this.ctx.make('Panel', header, '', 'SynclockDetailMeta');
    const nameRow = this.ctx.make('Panel', meta, '', 'SynclockDetailNameRow');
    const nameLbl = this.ctx.make('Label', nameRow, 'SynclockDetailHeroName', 'SynclockDetailHeroName');
    nameLbl.text = hero.displayName;
    nameLbl.hittest = false;

    const playingTag = this.ctx.make('Label', nameRow, 'SynclockDetailPlayingTag', 'SynclockTag');
    playingTag.text = 'PLAYING';
    playingTag.hittest = false;
    playingTag.style.visibility = isCurrentHero ? 'visible' : 'collapse';

    const summaryLbl = this.ctx.make('Label', meta, 'SynclockDetailSummary', 'SynclockDetailSummary');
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
      `SynclockDetailSync_${hero.slug}`,
      'SynclockSectionTitle',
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
      id: `SynclockDetailShare_${hero.slug}`,
      title: 'Show mine to others',
      desc: 'Let other Synclock players see and hear your mod when you play this hero.',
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
      id: `SynclockDetailSeeOthers_${hero.slug}`,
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
    const row = this.ctx.make('Panel', parent, '', 'SynclockSetRow SynclockChildRow');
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
    const title = this.ctx.make('Label', parent, `SynclockSlotTitle_${slot}`, 'SynclockSectionTitle');
    title.text = heading;
    title.hittest = false;

    const hint = this.ctx.make('Label', parent, `SynclockSlotHint_${slot}`, 'SynclockSectionHint');
    hint.text = subtitle;
    hint.hittest = false;

    const list = this.ctx.make('Panel', parent, `SynclockSlotList_${slot}`, 'SynclockModList');
    const prefix = slot === 'skin' ? 'SynclockSkinBtn' : 'SynclockAudioBtn';
    const vanillaLabel = slot === 'skin' ? 'Default Skin' : 'Default Sounds';

    const vanillaBtn = this.ctx.make(
      'Button',
      list,
      `${prefix}_${hero.slug}_vanilla`,
      `SynclockModBtn${activeModId === null ? ' SynclockSelected' : ''}`,
    );
    const vanillaName = this.ctx.make('Label', vanillaBtn, '', 'SynclockModName');
    vanillaName.text = vanillaLabel;
    vanillaName.hittest = false;
    const vanillaActive = this.ctx.make(
      'Label',
      vanillaBtn,
      `${prefix}_act_${hero.slug}_vanilla`,
      'SynclockActivePill',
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
            : 'Default sounds restored live!',
      );
    });

    if (mods.length === 0) {
      const noneLbl = this.ctx.make('Label', list, `SynclockSlotNone_${slot}`, 'SynclockSlotEmpty');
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
      const cls = `SynclockModBtn${selected ? ' SynclockSelected' : ''}${isCorrupt ? ' SynclockUnsafe' : ''}`;
      const btn = this.ctx.make('Button', list, `${prefix}_${hero.slug}_${mod.id}`, cls);

      let rowContainer = btn;
      if (isLocalOnly) {
        btn.style.flowChildren = 'down';
        rowContainer = this.ctx.make('Panel', btn, '', '');
        rowContainer.style.width = '100%';
        rowContainer.style.flowChildren = 'right';
        rowContainer.hittest = false;
      }

      const modLbl = this.ctx.make('Label', rowContainer, '', 'SynclockModName');
      modLbl.text = mod.name;
      modLbl.hittest = false;

      if ((mod.packHeroCount ?? 1) >= 2) {
        const t = this.ctx.make('Label', rowContainer, '', 'SynclockTag');
        t.text = `GLOBAL · ${mod.packHeroCount}H`;
        t.hittest = false;
      }
      if (mod.hasVisuals && mod.hasAudio) {
        const t = this.ctx.make('Label', rowContainer, '', 'SynclockTag');
        t.text = 'SKIN + SFX';
        t.hittest = false;
      }
      if (mod.nsfw) {
        const t = this.ctx.make('Label', rowContainer, '', 'SynclockTag SynclockTagWarn');
        t.text = 'NSFW';
        t.hittest = false;
      }
      if (isCorrupt) {
        const t = this.ctx.make(
          'Label',
          rowContainer,
          `${prefix}_blk_${hero.slug}_${mod.id}`,
          'SynclockTag SynclockTagDanger',
        );
        t.text = 'BLOCKED';
        t.hittest = false;
      } else if (isLocalOnly) {
        const t = this.ctx.make(
          'Label',
          rowContainer,
          `${prefix}_loc_${hero.slug}_${mod.id}`,
          'SynclockTag SynclockTagWarn',
        );
        t.text = formatLocalOnlyBadgeText(mod);
        t.hittest = false;
      }

      const activePill = this.ctx.make(
        'Label',
        rowContainer,
        `${prefix}_act_${hero.slug}_${mod.id}`,
        'SynclockActivePill',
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
          'SynclockLocalOnlyReason',
        );
        subLbl.text = explanation;
        subLbl.hittest = false;
        subLbl.style.width = '100%';
        subLbl.style.marginTop = '3px';
        subLbl.style.fontSize = '11px';
        subLbl.style.color = '#FFB13DCC';
        this.ctx.bindTooltip(btn, explanation);
      } else if (isCorrupt && mod.safetyReason) {
        this.ctx.bindTooltip(btn, `Blocked: ${mod.safetyReason}`);
      }

      btn.SetPanelEvent('onactivate', () => {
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
              : `${mod.name} active live!`;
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
    const audioHint = body.FindChildTraverse('SynclockSlotHint_audio');
    if (isPanelValid(audioHint)) {
      audioHint.text = this.formatAudioHintText(state);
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
    setFlag(body.FindChildTraverse(`SynclockDetailSeeOthers_${hero.slug}`), 'SynclockOn', !preferLocal);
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
    const banner = this.ctx.make('Panel', body, 'SynclockSkinReloadBanner', 'SynclockSkinReloadBanner');
    banner.style.visibility = this.skinReloadBannerVisible(state) ? 'visible' : 'collapse';

    const txt = this.ctx.make('Label', banner, 'SynclockSkinReloadText', 'SynclockSkinReloadText');
    txt.text = this.formatSkinReloadText(state);
    txt.hittest = false;

    const btn = this.ctx.make('Button', banner, 'SynclockApplySkinNowBtn', 'SynclockSkinReloadBtn');
    const lbl = this.ctx.make('Label', btn, 'SynclockApplySkinNowLbl', 'SynclockSkinReloadBtnLabel');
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
      this.ctx.safeMsg(`[Synclock] quick skin reload error: ${String(err)}`);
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
}
