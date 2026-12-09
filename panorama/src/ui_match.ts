// This Match tab: in-place matchRenderKey patching, late-join reconnect prompt,
// peer cards, live peer lookup, and Allow/Hide/Mute/Report actions.

import { displayHeroName, portraitImageForHero } from './heroes';
import type { PanoramaPanel, PanoramaScheduleHandle } from './panorama';
import type { LocalHeroState, MatchPeerState, StateSnapshot } from './protocol';
import {
  UiHostContext,
  friendlyPeerStatus,
  hideTextTooltip,
  isPanelValid,
  setFlag,
} from './ui_shared';

export function peerCardKey(peerId: string, heroSlug: string): string {
  const safePeer = peerId.replace(/[^a-zA-Z0-9_-]/g, '_');
  const safeHero = heroSlug.replace(/[^a-zA-Z0-9_-]/g, '_');
  return `${safePeer}__${safeHero}`;
}

export class MatchTabView {
  private matchRenderKey = '';
  private reconnectArmed = false;
  private reconnectResetTimer: PanoramaScheduleHandle | number | null = null;
  private flaggedHashes = new Set<string>();

  constructor(private readonly ctx: UiHostContext) {}

  resetRenderCache(): void {
    this.matchRenderKey = '';
  }

  resetReconnectArm(): void {
    this.reconnectArmed = false;
    this.reconnectResetTimer = this.ctx.cancelTimer(this.reconnectResetTimer);
  }

  render(state: StateSnapshot): void {
    const body = this.ctx.getDrawer()?.FindChildTraverse('SynclockTabBody_match');
    if (!isPanelValid(body)) return;

    const ms = state.matchState;
    const structureKey = [
      ms.inMatch ? '1' : '0',
      ms.matchId ?? '',
      ms.peers.length === 0 ? 'empty' : ms.peers.map((p) => `${p.peerId}:${p.heroSlug}`).join(','),
    ].join('|');

    if (this.matchRenderKey === structureKey) {
      this.patchMatchTabInPlace(body, state);
      return;
    }

    this.matchRenderKey = structureKey;
    body.RemoveAndDeleteChildren?.();

    const meta = this.ctx.make('Panel', body, 'SynclockMatchMeta', 'SynclockMatchMeta');
    const lbl = this.ctx.make('Label', meta, 'SynclockMatchLabel', 'SynclockMatchLabel');
    lbl.text = ms.inMatch
      ? ms.matchId
        ? `Match #${ms.matchId}`
        : 'In Match'
      : 'In Hideout';
    lbl.hittest = false;

    const count = this.ctx.make('Label', meta, 'SynclockMatchCount', 'SynclockMatchCount');
    const uniquePeerCount = new Set(ms.peers.map((p) => p.peerId)).size;
    count.text = `${uniquePeerCount} ${uniquePeerCount === 1 ? 'Player' : 'Players'}`;
    count.hittest = false;

    const missedCount = ms.peers.filter((p) => this.isReloadableLatePeer(p)).length;
    if (ms.inMatch) {
      const box = this.ctx.make('Panel', body, 'SynclockReconnectBox', 'SynclockReconnectBox');
      box.style.visibility = missedCount > 0 ? 'visible' : 'collapse';
      const desc = this.ctx.make('Label', box, 'SynclockReconnectText', 'SynclockReconnectText');
      desc.text = missedCount > 0 ? this.formatReconnectDesc(missedCount) : '';
      desc.hittest = false;

      const btn = this.ctx.make(
        'Button',
        box,
        'SynclockReconnectBtn',
        `SynclockReconnectBtn${this.reconnectArmed ? ' SynclockArmed' : ''}`,
      );
      const btnLbl = this.ctx.make('Label', btn, 'SynclockReconnectBtnLabel', 'SynclockReconnectBtnLabel');
      btnLbl.text = this.reconnectArmed ? 'Click Again to Disconnect' : 'Disconnect & Reload Skins';
      btnLbl.hittest = false;
      btn.SetPanelEvent('onactivate', () => this.onReconnectClick());
    }

    if (!ms.inMatch) {
      const box = this.ctx.make('Panel', body, 'SynclockMatchEmpty', 'SynclockEmptyCard');
      const title = this.ctx.make('Label', box, '', 'SynclockEmptyTitle');
      title.text = 'Not in a match';
      title.hittest = false;
      const desc = this.ctx.make('Label', box, '', 'SynclockEmptyDesc');
      desc.text =
        'Join a match to see other Synclock players here. You can allow friends, hide skins, or mute sounds live.';
      desc.hittest = false;
      return;
    }

    if (ms.peers.length === 0) {
      const box = this.ctx.make('Panel', body, 'SynclockMatchEmpty', 'SynclockEmptyCard');
      const title = this.ctx.make('Label', box, '', 'SynclockEmptyTitle');
      title.text = 'No other Synclock players yet';
      title.hittest = false;
      const desc = this.ctx.make('Label', box, '', 'SynclockEmptyDesc');
      desc.text =
        'Players running Synclock in this match appear automatically as soon as they connect.';
      desc.hittest = false;
      return;
    }

    for (const peer of ms.peers) {
      this.buildPeerCard(body, peer, state.localHeroes);
    }
  }

  private findLivePeer(peerId: string, heroSlug: string, exactHero = false): MatchPeerState | null {
    const peers = this.ctx.bridge.getState().matchState.peers;
    const exact = peers.find((p) => p.peerId === peerId && p.heroSlug === heroSlug);
    if (exact || exactHero) return exact ?? null;
    return peers.find((p) => p.peerId === peerId) ?? null;
  }

  private isReloadableLatePeer(peer: MatchPeerState): boolean {
    if (!peer.missedWindow) return false;
    if (peer.status.startsWith('Blocked:')) return false;
    if (
      peer.status === 'No mod' ||
      peer.status === 'Waiting' ||
      peer.status === 'Downloading' ||
      peer.status === 'Verifying' ||
      peer.status === 'Prefer Local'
    ) {
      return false;
    }
    return true;
  }

  private formatPeerModText(peer: MatchPeerState): string {
    return (
      peer.modName ??
      (peer.status === 'Waiting'
        ? 'Connected via Synclock'
        : peer.status === 'No mod'
          ? 'No custom mod'
          : 'Default')
    );
  }

  private peerStatusKind(status: string): 'loaded' | 'blocked' | 'warn' | 'neutral' {
    if (status === 'Loaded') return 'loaded';
    if (
      status === 'Blocked: Safety' ||
      status === 'Blocked: Crash Quarantine' ||
      status === 'Blocked: Unsafe URL' ||
      status === 'Blocked: Oversized' ||
      status === 'Blocked: Corrupt VPK' ||
      status === 'Blocked: Hash Mismatch' ||
      status === 'Blocked: Unsafe Archive'
    ) {
      return 'blocked';
    }
    if (
      status === 'Blocked: NSFW' ||
      status === 'Blocked: Streamer SFW' ||
      status === 'Blocked: Unverified Upload' ||
      status === 'Downloading' ||
      status === 'Verifying'
    ) {
      return 'warn';
    }
    return 'neutral';
  }

  private formatReconnectDesc(missedCount: number): string {
    return missedCount === 1
      ? "1 player's mod finished downloading after the map loaded. Disconnect and click Rejoin to see their skin."
      : `${missedCount} players' mods finished downloading after the map loaded. Disconnect and click Rejoin to see their skins.`;
  }

  private patchMatchTabInPlace(body: PanoramaPanel, state: StateSnapshot): void {
    const ms = state.matchState;
    const matchLbl = body.FindChildTraverse('SynclockMatchLabel');
    if (isPanelValid(matchLbl)) {
      matchLbl.text = ms.inMatch
        ? ms.matchId
          ? `Match #${ms.matchId}`
          : 'In Match'
        : 'In Hideout';
    }
    const countLbl = body.FindChildTraverse('SynclockMatchCount');
    if (isPanelValid(countLbl)) {
      const uniquePeerCount = new Set(ms.peers.map((p) => p.peerId)).size;
      countLbl.text = `${uniquePeerCount} ${uniquePeerCount === 1 ? 'Player' : 'Players'}`;
    }

    const missedCount = ms.peers.filter((p) => this.isReloadableLatePeer(p)).length;
    const reconBox = body.FindChildTraverse('SynclockReconnectBox');
    if (isPanelValid(reconBox)) {
      reconBox.style.visibility = ms.inMatch && missedCount > 0 ? 'visible' : 'collapse';
    }
    const reconText = body.FindChildTraverse('SynclockReconnectText');
    if (isPanelValid(reconText) && missedCount > 0) {
      reconText.text = this.formatReconnectDesc(missedCount);
    }
    setFlag(body.FindChildTraverse('SynclockReconnectBtn'), 'SynclockArmed', this.reconnectArmed);
    const reconBtnLbl = body.FindChildTraverse('SynclockReconnectBtnLabel');
    if (isPanelValid(reconBtnLbl)) {
      reconBtnLbl.text = this.reconnectArmed
        ? 'Click Again to Disconnect'
        : 'Disconnect & Reload Skins';
    }

    for (const peer of ms.peers) {
      this.patchPeerCardInPlace(body, peer, state.localHeroes);
    }
  }

  private buildPeerCard(
    parent: PanoramaPanel,
    peer: MatchPeerState,
    localHeroes: readonly LocalHeroState[],
  ): void {
    const peerId = peer.peerId;
    const heroSlug = peer.heroSlug;
    const cardKey = peerCardKey(peerId, heroSlug);
    const card = this.ctx.make('Panel', parent, `SynclockPeer_${cardKey}`, 'SynclockPeerCard');

    const head = this.ctx.make('Panel', card, '', 'SynclockPeerHead');

    const portraitWrap = this.ctx.make('Panel', head, '', 'SynclockPeerPortraitWrap');
    portraitWrap.hittest = false;
    const portrait = this.ctx.make('Image', portraitWrap, `SynclockPeerImg_${cardKey}`, 'SynclockPeerPortrait');
    portrait.hittest = false;
    if (peer.heroSlug) {
      try {
        const src = portraitImageForHero(peer.heroSlug, localHeroes);
        if (portrait.SetImage) portrait.SetImage(src);
        if (portrait.SetScaling) portrait.SetScaling('stretch-to-cover-preserve-aspect');
      } catch {
        // ignore
      }
    } else {
      portraitWrap.style.visibility = 'collapse';
    }

    const headText = this.ctx.make('Panel', head, '', 'SynclockPeerHeadText');
    const nameRow = this.ctx.make('Panel', headText, '', 'SynclockPeerNameRow');
    const name = this.ctx.make('Label', nameRow, `SynclockPeerName_${cardKey}`, 'SynclockPeerName');
    name.text = peer.playerName;
    name.hittest = false;

    const hero = this.ctx.make('Label', nameRow, `SynclockPeerHero_${cardKey}`, 'SynclockPeerHero');
    hero.text = peer.heroSlug ? displayHeroName(peer.heroSlug, localHeroes) : 'Selecting hero...';
    hero.hittest = false;

    const info = this.ctx.make('Panel', headText, '', 'SynclockPeerInfo');
    const modLbl = this.ctx.make('Label', info, `SynclockPeerMod_${cardKey}`, 'SynclockPeerMod');
    modLbl.text = this.formatPeerModText(peer);
    modLbl.hittest = false;

    const missedTag = this.ctx.make(
      'Label',
      info,
      `SynclockPeerMissed_${cardKey}`,
      'SynclockTag SynclockTagWarn',
    );
    missedTag.text = 'LATE';
    missedTag.hittest = false;
    missedTag.style.visibility = this.isReloadableLatePeer(peer) ? 'visible' : 'collapse';

    const statusKind = this.peerStatusKind(peer.status);
    const statusCls =
      statusKind === 'loaded'
        ? 'SynclockStatusBadge SynclockStatusLoaded'
        : statusKind === 'blocked'
          ? 'SynclockStatusBadge SynclockStatusBlocked'
          : statusKind === 'warn'
            ? 'SynclockStatusBadge SynclockStatusWarn'
            : 'SynclockStatusBadge';
    const badge = this.ctx.make('Label', info, `SynclockPeerStatus_${cardKey}`, statusCls);
    badge.text = friendlyPeerStatus(peer.status);
    badge.hittest = false;

    const needsTrust = !peer.trusted && peer.status === 'Blocked: Unverified Upload';
    const hint = this.ctx.make('Label', card, `SynclockPeerHint_${cardKey}`, 'SynclockPeerHint');
    hint.text = 'Custom mod not listed on GameBanana — click Allow to load it.';
    hint.hittest = false;
    hint.style.visibility = needsTrust ? 'visible' : 'collapse';

    const actions = this.ctx.make('Panel', card, '', 'SynclockPeerActions');

    // Allow / Allowed friend button (unlocks custom uploads under default safe mode)
    const trustBtn = this.ctx.make(
      'Button',
      actions,
      `SynclockTrust_${cardKey}`,
      `SynclockActionBtn${
        peer.trusted
          ? ' SynclockActionTrusted'
          : needsTrust
            ? ' SynclockActionTrustPrompt'
            : ''
      }`,
    );
    const trustLbl = this.ctx.make('Label', trustBtn, `SynclockTrustLbl_${cardKey}`, 'SynclockActionLabel');
    trustLbl.text = peer.trusted ? 'Allowed' : 'Allow';
    trustLbl.hittest = false;
    trustBtn.SetPanelEvent('onactivate', () => {
      hideTextTooltip(this.ctx.api, trustBtn);
      const cur = this.findLivePeer(peerId, heroSlug);
      const curTrusted = cur ? cur.trusted : false;
      const curModName = cur ? cur.modName : null;
      this.ctx.sendOrWarn(
        { cmd: 'set_peer_override', peerId, trusted: !curTrusted },
        curTrusted
          ? 'Removed friend approval'
          : curModName
            ? 'Approved — downloading mod...'
            : 'Approved — future custom mods will load automatically',
      );
    });
    trustBtn.SetPanelEvent('onmouseover', () => {
      const cur = this.findLivePeer(peerId, heroSlug);
      const tip = cur?.trusted
        ? 'Click to stop auto-loading custom uploads from this player.'
        : 'Allow custom (non-GameBanana) mods from this player.';
      try {
        this.ctx.api.DispatchEvent('CitadelUIShowTextTooltip', trustBtn, tip);
      } catch {
        // ignore
      }
    });
    trustBtn.SetPanelEvent('onmouseout', () => {
      hideTextTooltip(this.ctx.api, trustBtn);
    });

    // Hide Skin button
    const hideBtn = this.ctx.make(
      'Button',
      actions,
      `SynclockHide_${cardKey}`,
      `SynclockActionBtn${peer.hidden ? ' SynclockActionActive' : ''}`,
    );
    const hideLbl = this.ctx.make('Label', hideBtn, `SynclockHideLbl_${cardKey}`, 'SynclockActionLabel');
    hideLbl.text = peer.hidden ? 'Show Skin' : 'Hide Skin';
    hideLbl.hittest = false;
    hideBtn.SetPanelEvent('onactivate', () => {
      const cur = this.findLivePeer(peerId, heroSlug);
      const curHidden = cur ? cur.hidden : false;
      this.ctx.sendOrWarn(
        { cmd: 'set_peer_override', peerId, hidden: !curHidden },
        curHidden ? 'Showing player skin' : 'Hiding player skin',
      );
    });

    // Mute SFX button (live ConVar switch)
    const muteBtn = this.ctx.make(
      'Button',
      actions,
      `SynclockMute_${cardKey}`,
      `SynclockActionBtn${peer.muted ? ' SynclockActionActive' : ''}`,
    );
    const muteLbl = this.ctx.make('Label', muteBtn, `SynclockMuteLbl_${cardKey}`, 'SynclockActionLabel');
    muteLbl.text = peer.muted ? 'Unmute SFX' : 'Mute SFX';
    muteLbl.hittest = false;
    muteBtn.SetPanelEvent('onactivate', () => {
      const cur = this.findLivePeer(peerId, heroSlug);
      const curMuted = cur ? cur.muted : false;
      this.ctx.sendOrWarn(
        { cmd: 'set_peer_override', peerId, muted: !curMuted },
        curMuted ? 'Player sounds unmuted live' : 'Player sounds muted live',
      );
    });

    // Report NSFW button
    const hash = peer.sliceSha256 ?? '';
    const alreadyFlagged = Boolean(hash && this.flaggedHashes.has(hash));
    const canFlag = Boolean(hash) && !alreadyFlagged;
    const flagBtn = this.ctx.make(
      'Button',
      actions,
      `SynclockFlag_${cardKey}`,
      `SynclockActionBtn SynclockActionBtnLast SynclockActionDanger${!canFlag ? ' SynclockDisabled' : ''}`,
    );
    const flagLbl = this.ctx.make('Label', flagBtn, `SynclockFlagLbl_${cardKey}`, 'SynclockActionLabel');
    flagLbl.text = alreadyFlagged ? 'Reported' : 'Report NSFW';
    flagLbl.hittest = false;
    flagBtn.SetPanelEvent('onactivate', () => {
      const cur = this.findLivePeer(peerId, heroSlug, true);
      const curHash = cur?.sliceSha256 ?? '';
      if (!curHash) {
        this.ctx.flashNotice('No synced mod to report');
        return;
      }
      if (this.flaggedHashes.has(curHash)) return;
      if (this.ctx.sendOrWarn({ cmd: 'flag_mod', sliceSha256: curHash, reason: 'nsfw' }, 'Reported as NSFW')) {
        this.flaggedHashes.add(curHash);
        this.render(this.ctx.bridge.getState());
      }
    });
  }

  private patchPeerCardInPlace(
    body: PanoramaPanel,
    peer: MatchPeerState,
    localHeroes: readonly LocalHeroState[],
  ): void {
    const cardKey = peerCardKey(peer.peerId, peer.heroSlug);
    const nameLbl = body.FindChildTraverse(`SynclockPeerName_${cardKey}`);
    if (isPanelValid(nameLbl)) nameLbl.text = peer.playerName;

    const heroLbl = body.FindChildTraverse(`SynclockPeerHero_${cardKey}`);
    if (isPanelValid(heroLbl)) {
      heroLbl.text = peer.heroSlug ? displayHeroName(peer.heroSlug, localHeroes) : 'Selecting hero...';
    }

    const modLbl = body.FindChildTraverse(`SynclockPeerMod_${cardKey}`);
    if (isPanelValid(modLbl)) modLbl.text = this.formatPeerModText(peer);

    const missedTag = body.FindChildTraverse(`SynclockPeerMissed_${cardKey}`);
    if (isPanelValid(missedTag)) {
      missedTag.style.visibility = this.isReloadableLatePeer(peer) ? 'visible' : 'collapse';
    }

    const badge = body.FindChildTraverse(`SynclockPeerStatus_${cardKey}`);
    if (isPanelValid(badge)) {
      const kind = this.peerStatusKind(peer.status);
      badge.text = friendlyPeerStatus(peer.status);
      setFlag(badge, 'SynclockStatusLoaded', kind === 'loaded');
      setFlag(badge, 'SynclockStatusBlocked', kind === 'blocked');
      setFlag(badge, 'SynclockStatusWarn', kind === 'warn');
    }

    const needsTrust = !peer.trusted && peer.status === 'Blocked: Unverified Upload';
    const hint = body.FindChildTraverse(`SynclockPeerHint_${cardKey}`);
    if (isPanelValid(hint)) {
      hint.style.visibility = needsTrust ? 'visible' : 'collapse';
    }

    const trustBtn = body.FindChildTraverse(`SynclockTrust_${cardKey}`);
    setFlag(trustBtn, 'SynclockActionTrusted', peer.trusted);
    setFlag(trustBtn, 'SynclockActionTrustPrompt', needsTrust);
    const trustLbl = body.FindChildTraverse(`SynclockTrustLbl_${cardKey}`);
    if (isPanelValid(trustLbl)) trustLbl.text = peer.trusted ? 'Allowed' : 'Allow';

    const hideBtn = body.FindChildTraverse(`SynclockHide_${cardKey}`);
    setFlag(hideBtn, 'SynclockActionActive', peer.hidden);
    const hideLbl = body.FindChildTraverse(`SynclockHideLbl_${cardKey}`);
    if (isPanelValid(hideLbl)) hideLbl.text = peer.hidden ? 'Show Skin' : 'Hide Skin';

    const muteBtn = body.FindChildTraverse(`SynclockMute_${cardKey}`);
    setFlag(muteBtn, 'SynclockActionActive', peer.muted);
    const muteLbl = body.FindChildTraverse(`SynclockMuteLbl_${cardKey}`);
    if (isPanelValid(muteLbl)) muteLbl.text = peer.muted ? 'Unmute SFX' : 'Mute SFX';

    const hash = peer.sliceSha256 ?? '';
    const alreadyFlagged = Boolean(hash && this.flaggedHashes.has(hash));
    const canFlag = Boolean(hash) && !alreadyFlagged;
    setFlag(body.FindChildTraverse(`SynclockFlag_${cardKey}`), 'SynclockDisabled', !canFlag);
    const flagLbl = body.FindChildTraverse(`SynclockFlagLbl_${cardKey}`);
    if (isPanelValid(flagLbl)) flagLbl.text = alreadyFlagged ? 'Reported' : 'Report NSFW';
  }

  private onReconnectClick(): void {
    if (!this.reconnectArmed) {
      this.reconnectArmed = true;
      this.reconnectResetTimer = this.ctx.cancelTimer(this.reconnectResetTimer);
      this.reconnectResetTimer = this.ctx.api.Schedule(4.0, () => {
        this.reconnectResetTimer = null;
        this.reconnectArmed = false;
        if (this.ctx.isOpen()) this.render(this.ctx.bridge.getState());
      });
      this.render(this.ctx.bridge.getState());
      return;
    }

    this.reconnectArmed = false;
    this.reconnectResetTimer = this.ctx.cancelTimer(this.reconnectResetTimer);
    this.ctx.close();
    this.ctx.convar.triggerDisconnect();
  }
}
