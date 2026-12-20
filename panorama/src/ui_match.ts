// This Match tab: in-place matchRenderKey patching, late-join reconnect prompt,
// peer cards, live peer lookup, and Allow/Hide/Mute/Report actions.

import { displayHeroName, portraitImageForHero } from './heroes';
import type { PanoramaPanel, PanoramaScheduleHandle } from './panorama';
import type { LocalHeroState, MatchPeerState, StateSnapshot } from './protocol';
import { blockedPeerHash, isCrashBlocked } from './sync_status';
import {
  UiHostContext,
  buildAudioRestartNote,
  formatCustomModActionLabel,
  formatCustomModMeta,
  formatPendingAudioLabel,
  friendlyPeerStatus,
  hideTextTooltip,
  isPanelValid,
  setFlag,
  updateAudioRestartNote,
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
    const body = this.ctx.getDrawer()?.FindChildTraverse('GlamourTabBody_match');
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

    const meta = this.ctx.make('Panel', body, 'GlamourMatchMeta', 'GlamourMatchMeta');
    const lbl = this.ctx.make('Label', meta, 'GlamourMatchLabel', 'GlamourMatchLabel');
    lbl.text = ms.inMatch
      ? ms.matchId
        ? `Match #${ms.matchId}`
        : 'In Match'
      : 'In Hideout';
    lbl.hittest = false;

    const count = this.ctx.make('Label', meta, 'GlamourMatchCount', 'GlamourMatchCount');
    const uniquePeerCount = new Set(ms.peers.map((p) => p.peerId)).size;
    count.text = `${uniquePeerCount} ${uniquePeerCount === 1 ? 'Player' : 'Players'}`;
    count.hittest = false;

    buildAudioRestartNote(this.ctx, body, 'GlamourMatchAudioRestart', state);

    const missedCount = new Set(
      ms.peers.filter((p) => this.isReloadableLatePeer(p)).map((p) => p.peerId),
    ).size;
    if (ms.inMatch) {
      const localChanged = ms.pendingSkinReload && state.mountMode !== 'direct';
      const box = this.ctx.make('Panel', body, 'GlamourReconnectBox', 'GlamourReconnectBox');
      box.style.visibility = localChanged || missedCount > 0 ? 'visible' : 'collapse';
      const desc = this.ctx.make('Label', box, 'GlamourReconnectText', 'GlamourReconnectText');
      desc.text = this.formatReconnectDesc(missedCount, localChanged);
      desc.hittest = false;

      const btn = this.ctx.make(
        'Button',
        box,
        'GlamourReconnectBtn',
        `GlamourReconnectBtn${this.reconnectArmed ? ' GlamourArmed' : ''}`,
      );
      const btnLbl = this.ctx.make('Label', btn, 'GlamourReconnectBtnLabel', 'GlamourReconnectBtnLabel');
      btnLbl.text = this.reconnectArmed ? 'Click Again to Disconnect' : 'Disconnect & Reload Skins';
      btnLbl.hittest = false;
      btn.SetPanelEvent('onactivate', () => this.onReconnectClick());
    }

    if (!ms.inMatch) {
      const box = this.ctx.make('Panel', body, 'GlamourMatchEmpty', 'GlamourEmptyCard');
      const title = this.ctx.make('Label', box, '', 'GlamourEmptyTitle');
      title.text = 'Not in a match';
      title.hittest = false;
      const desc = this.ctx.make('Label', box, '', 'GlamourEmptyDesc');
      desc.text =
        'Join a match to see other Glamour players here. You can allow friends, hide skins, or mute sounds.';
      desc.hittest = false;
      return;
    }

    if (ms.peers.length === 0) {
      const box = this.ctx.make('Panel', body, 'GlamourMatchEmpty', 'GlamourEmptyCard');
      const title = this.ctx.make('Label', box, '', 'GlamourEmptyTitle');
      title.text = 'No other Glamour players yet';
      title.hittest = false;
      const desc = this.ctx.make('Label', box, '', 'GlamourEmptyDesc');
      desc.text =
        'Players running Glamour in this match appear automatically as soon as they connect.';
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
    if (peer.status === 'Hidden') return false;
    if (peer.status.startsWith('Blocked:')) return false;
    if (
      peer.status === 'No mod' ||
      peer.status === 'Waiting' ||
      peer.status === 'Downloading' ||
      peer.status === 'Verifying' ||
      peer.status === 'Prefer Local' ||
      peer.status === 'Static Mode (Needs WinFsp)'
    ) {
      return false;
    }
    return true;
  }

  private formatPeerModText(peer: MatchPeerState): string {
    if (peer.status === 'Blocked: Crash Quarantine') {
      const mod = peer.sliceSha256 ? `Mod ${peer.sliceSha256.slice(0, 8)}` : 'Mod';
      return `${mod} blocked after two crashes. Blocked mods expire after seven days.`;
    }
    if (peer.audioStatus === 'Blocked: Crash Quarantine') {
      return `${peer.audioLayerName || 'Audio'} blocked after two crashes. Blocked mods expire after seven days.`;
    }
    if ((peer.audioLayerName || peer.audioStatus) && !peer.audioPendingApproval) {
      const status = peer.muted ? 'Muted' : peer.audioStatus && friendlyPeerStatus(peer.audioStatus);
      const name = peer.audioLayerName || 'Audio';
      const audio = status ? `${name} (${status})` : name;
      return peer.modName ? `${peer.modName} + ${audio}` : audio;
    }
    return (
      peer.modName ??
      (peer.status === 'Waiting'
        ? 'Connected via Glamour'
        : peer.status === 'No mod'
          ? 'No custom mod'
          : 'Default')
    );
  }

  private canApproveAudio(peer: MatchPeerState): boolean {
    return Boolean(peer.audioPendingApproval && !peer.hidden && !peer.muted && !peer.trusted
      && (peer.status === 'Loaded' || peer.status === 'Loaded (partial)' || peer.missedWindow || peer.audioLayerName));
  }

  private peerStatusKind(status: string): 'loaded' | 'blocked' | 'warn' | 'info' | 'neutral' {
    if (status === 'Loaded') return 'loaded';
    if (status === 'Blocked: Unverified Upload') return 'info';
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
      status === 'Loaded (partial)' ||
      status === 'Static Mode (Needs WinFsp)' ||
      status === 'Downloading' ||
      status === 'Verifying'
    ) {
      return 'warn';
    }
    return 'neutral';
  }

  private blockedHash(peer: MatchPeerState): string | null {
    return blockedPeerHash(peer, this.ctx.bridge.getState().settings.quarantinedHashes);
  }

  private trustButtonLabel(peer: MatchPeerState): string {
    if (isCrashBlocked(peer)) return this.blockedHash(peer) ? 'Allow again' : 'Blocked';
    if (peer.trusted) return 'Allowed';
    if (peer.status === 'Blocked: Unverified Upload') {
      return formatCustomModActionLabel(peer);
    }
    return 'Allow';
  }

  private formatReconnectDesc(missedCount: number, localChanged: boolean): string {
    if (localChanged) {
      return 'Your skin selection changed after the map loaded. Rejoin to reload skins.';
    }
    if (missedCount === 0) return '';
    return missedCount === 1
      ? "1 player's mod finished downloading after the map loaded. Disconnect and click Rejoin to see their skin."
      : `${missedCount} players' mods finished downloading after the map loaded. Disconnect and click Rejoin to see their skins.`;
  }

  private patchMatchTabInPlace(body: PanoramaPanel, state: StateSnapshot): void {
    const ms = state.matchState;
    updateAudioRestartNote(body.FindChildTraverse('GlamourMatchAudioRestart'), state);
    const matchLbl = body.FindChildTraverse('GlamourMatchLabel');
    if (isPanelValid(matchLbl)) {
      matchLbl.text = ms.inMatch
        ? ms.matchId
          ? `Match #${ms.matchId}`
          : 'In Match'
        : 'In Hideout';
    }
    const countLbl = body.FindChildTraverse('GlamourMatchCount');
    if (isPanelValid(countLbl)) {
      const uniquePeerCount = new Set(ms.peers.map((p) => p.peerId)).size;
      countLbl.text = `${uniquePeerCount} ${uniquePeerCount === 1 ? 'Player' : 'Players'}`;
    }

    const missedCount = new Set(
      ms.peers.filter((p) => this.isReloadableLatePeer(p)).map((p) => p.peerId),
    ).size;
    const reconBox = body.FindChildTraverse('GlamourReconnectBox');
    const localChanged = ms.pendingSkinReload && state.mountMode !== 'direct';
    if (isPanelValid(reconBox)) {
      reconBox.style.visibility = ms.inMatch && (localChanged || missedCount > 0) ? 'visible' : 'collapse';
    }
    const reconText = body.FindChildTraverse('GlamourReconnectText');
    if (isPanelValid(reconText)) {
      reconText.text = this.formatReconnectDesc(missedCount, localChanged);
    }
    setFlag(body.FindChildTraverse('GlamourReconnectBtn'), 'GlamourArmed', this.reconnectArmed);
    const reconBtnLbl = body.FindChildTraverse('GlamourReconnectBtnLabel');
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
    const card = this.ctx.make('Panel', parent, `GlamourPeer_${cardKey}`, 'GlamourPeerCard');

    const head = this.ctx.make('Panel', card, '', 'GlamourPeerHead');

    const portraitWrap = this.ctx.make('Panel', head, '', 'GlamourPeerPortraitWrap');
    portraitWrap.hittest = false;
    const portrait = this.ctx.make('Image', portraitWrap, `GlamourPeerImg_${cardKey}`, 'GlamourPeerPortrait');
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

    const headText = this.ctx.make('Panel', head, '', 'GlamourPeerHeadText');
    const nameRow = this.ctx.make('Panel', headText, '', 'GlamourPeerNameRow');
    const name = this.ctx.make('Label', nameRow, `GlamourPeerName_${cardKey}`, 'GlamourPeerName');
    name.text = peer.playerName;
    name.hittest = false;

    const hero = this.ctx.make('Label', nameRow, `GlamourPeerHero_${cardKey}`, 'GlamourPeerHero');
    hero.text = peer.heroSlug ? displayHeroName(peer.heroSlug, localHeroes) : 'Selecting hero...';
    hero.hittest = false;

    const info = this.ctx.make('Panel', headText, '', 'GlamourPeerInfo');
    const modLbl = this.ctx.make('Label', info, `GlamourPeerMod_${cardKey}`, 'GlamourPeerMod');
    modLbl.text = this.formatPeerModText(peer);
    modLbl.hittest = false;

    const missedTag = this.ctx.make(
      'Label',
      info,
      `GlamourPeerMissed_${cardKey}`,
      'GlamourTag GlamourTagWarn',
    );
    missedTag.text = 'LATE';
    missedTag.hittest = false;
    missedTag.style.visibility = this.isReloadableLatePeer(peer) ? 'visible' : 'collapse';

    const statusKind = this.peerStatusKind(peer.status);
    const statusCls =
      statusKind === 'loaded'
        ? 'GlamourStatusBadge GlamourStatusLoaded'
        : statusKind === 'blocked'
          ? 'GlamourStatusBadge GlamourStatusBlocked'
          : statusKind === 'warn'
            ? 'GlamourStatusBadge GlamourStatusWarn'
            : statusKind === 'info'
              ? 'GlamourStatusBadge GlamourStatusInfo'
              : 'GlamourStatusBadge';
    const badge = this.ctx.make('Label', info, `GlamourPeerStatus_${cardKey}`, statusCls);
    badge.text = friendlyPeerStatus(peer.status, peer);
    badge.hittest = false;

    const needsTrust = !peer.trusted && peer.status === 'Blocked: Unverified Upload';
    const hint = this.ctx.make('Label', card, `GlamourPeerHint_${cardKey}`, 'GlamourPeerHint');
    hint.text = peer.status === 'Loaded (partial)' ? 'Some files didn’t fit.' : formatCustomModMeta(peer);
    hint.hittest = false;
    hint.style.visibility = needsTrust || peer.status === 'Loaded (partial)' ? 'visible' : 'collapse';

    const hasPendingAudio = this.canApproveAudio(peer);
    const audioRow = this.ctx.make('Panel', card, `GlamourAudioRow_${cardKey}`, 'GlamourPeerAudioRow');
    audioRow.style.visibility = hasPendingAudio ? 'visible' : 'collapse';
    const loadAudioBtn = this.ctx.make(
      'Button',
      audioRow,
      `GlamourLoadAudio_${cardKey}`,
      'GlamourAudioLoadBtn',
    );
    const loadAudioLbl = this.ctx.make(
      'Label',
      loadAudioBtn,
      `GlamourLoadAudioLbl_${cardKey}`,
      'GlamourAudioLoadLabel',
    );
    loadAudioLbl.text = formatPendingAudioLabel(peer);
    loadAudioLbl.hittest = false;
    loadAudioBtn.SetPanelEvent('onactivate', () => {
      hideTextTooltip(this.ctx.api, loadAudioBtn);
      this.ctx.sendOrWarn(
        { cmd: 'set_peer_override', peerId, trusted: true },
        'Loading custom audio...',
      );
    });
    this.ctx.bindTooltip(
      loadAudioBtn,
      "Load this player's custom sound pack now and trust future custom mods from them.",
    );

    const actions = this.ctx.make('Panel', card, '', 'GlamourPeerActions');

    // Load / Allow friend button (unlocks custom mods under default balanced mode)
    const trustBtn = this.ctx.make(
      'Button',
      actions,
      `GlamourTrust_${cardKey}`,
      `GlamourActionBtn GlamourActionPrimary${
        peer.trusted
          ? ' GlamourActionTrusted'
          : needsTrust
            ? ' GlamourActionTrustPrompt'
            : ''
      }`,
    );
    const trustLbl = this.ctx.make('Label', trustBtn, `GlamourTrustLbl_${cardKey}`, 'GlamourActionLabel');
    trustLbl.text = this.trustButtonLabel(peer);
    trustLbl.hittest = false;
    setFlag(trustBtn, 'GlamourDisabled', isCrashBlocked(peer) && !this.blockedHash(peer));
    trustBtn.SetPanelEvent('onactivate', () => {
      hideTextTooltip(this.ctx.api, trustBtn);
      const cur = this.findLivePeer(peerId, heroSlug, true);
      if (!cur || !isPanelValid(trustBtn)) return;
      if (isCrashBlocked(cur)) {
        const hash = this.blockedHash(cur);
        if (hash) this.ctx.sendOrWarn({ cmd: 'unquarantine_hash', hash }, 'Allowing mod...');
        return;
      }
      const curTrusted = cur.trusted;
      const curModName = cur.modName;
      const isAudioOnly = !(cur.hasVisuals ?? true) && Boolean(cur.hasAudio);
      const pendingText = curTrusted
        ? 'Removed from trusted friends'
        : cur?.status === 'Blocked: Unverified Upload'
          ? isAudioOnly
            ? 'Loading custom audio...'
            : 'Loading custom mod...'
          : curModName
            ? 'Trusted — loading mod...'
            : 'Trusted — future custom mods will load automatically';
      this.ctx.sendOrWarn({ cmd: 'set_peer_override', peerId, trusted: !curTrusted }, pendingText);
    });
    trustBtn.SetPanelEvent('onmouseover', () => {
      const cur = this.findLivePeer(peerId, heroSlug, true);
      const isAudioOnly = cur ? !(cur.hasVisuals ?? true) && Boolean(cur.hasAudio) : false;
      const tip = cur && isCrashBlocked(cur)
        ? this.blockedHash(cur)
          ? 'Allow this mod again without changing player trust.'
          : 'Review Blocked mods in Settings.'
        : cur?.trusted
        ? 'Click to stop auto-loading custom mods from this player.'
        : cur?.status === 'Blocked: Unverified Upload'
          ? isAudioOnly
            ? 'Load this custom sound pack and trust future custom mods from this player.'
            : 'Load this custom mod and trust future custom mods from this player.'
          : 'Auto-load custom mods from this player.';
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
      `GlamourHide_${cardKey}`,
      `GlamourActionBtn${peer.hidden ? ' GlamourActionActive' : ''}`,
    );
    const hideLbl = this.ctx.make('Label', hideBtn, `GlamourHideLbl_${cardKey}`, 'GlamourActionLabel');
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
      `GlamourMute_${cardKey}`,
      `GlamourActionBtn${peer.muted ? ' GlamourActionActive' : ''}`,
    );
    const muteLbl = this.ctx.make('Label', muteBtn, `GlamourMuteLbl_${cardKey}`, 'GlamourActionLabel');
    muteLbl.text = peer.muted ? 'Unmute SFX' : 'Mute SFX';
    muteLbl.hittest = false;
    muteBtn.SetPanelEvent('onactivate', () => {
      const cur = this.findLivePeer(peerId, heroSlug);
      const curMuted = cur ? cur.muted : false;
      this.ctx.sendOrWarn(
        { cmd: 'set_peer_override', peerId, muted: !curMuted },
        curMuted ? 'Player sounds unmuted' : 'Player sounds muted',
      );
    });

    // Report NSFW button
    const hash = peer.sliceSha256 ?? '';
    const alreadyFlagged = Boolean(hash && this.flaggedHashes.has(hash));
    const canFlag = Boolean(hash) && !alreadyFlagged;
    const flagBtn = this.ctx.make(
      'Button',
      actions,
      `GlamourFlag_${cardKey}`,
      `GlamourActionBtn GlamourActionBtnLast GlamourActionDanger${!canFlag ? ' GlamourDisabled' : ''}`,
    );
    const flagLbl = this.ctx.make('Label', flagBtn, `GlamourFlagLbl_${cardKey}`, 'GlamourActionLabel');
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
      const cmd =
        typeof cur?.gbModId === 'number' && cur.gbModId > 0
          ? ({ cmd: 'flag_mod', sliceSha256: curHash, reason: 'nsfw', gbModId: cur.gbModId } as const)
          : ({ cmd: 'flag_mod', sliceSha256: curHash, reason: 'nsfw' } as const);
      if (this.ctx.sendOrWarn(cmd, 'Reported as NSFW')) {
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
    const nameLbl = body.FindChildTraverse(`GlamourPeerName_${cardKey}`);
    if (isPanelValid(nameLbl)) nameLbl.text = peer.playerName;

    const heroLbl = body.FindChildTraverse(`GlamourPeerHero_${cardKey}`);
    if (isPanelValid(heroLbl)) {
      heroLbl.text = peer.heroSlug ? displayHeroName(peer.heroSlug, localHeroes) : 'Selecting hero...';
    }

    const modLbl = body.FindChildTraverse(`GlamourPeerMod_${cardKey}`);
    if (isPanelValid(modLbl)) modLbl.text = this.formatPeerModText(peer);

    const missedTag = body.FindChildTraverse(`GlamourPeerMissed_${cardKey}`);
    if (isPanelValid(missedTag)) {
      missedTag.style.visibility = this.isReloadableLatePeer(peer) ? 'visible' : 'collapse';
    }

    const badge = body.FindChildTraverse(`GlamourPeerStatus_${cardKey}`);
    if (isPanelValid(badge)) {
      const kind = this.peerStatusKind(peer.status);
      badge.text = friendlyPeerStatus(peer.status, peer);
      setFlag(badge, 'GlamourStatusLoaded', kind === 'loaded');
      setFlag(badge, 'GlamourStatusBlocked', kind === 'blocked');
      setFlag(badge, 'GlamourStatusWarn', kind === 'warn');
      setFlag(badge, 'GlamourStatusInfo', kind === 'info');
    }

    const needsTrust = !peer.trusted && peer.status === 'Blocked: Unverified Upload';
    const hint = body.FindChildTraverse(`GlamourPeerHint_${cardKey}`);
    if (isPanelValid(hint)) {
      hint.text = peer.status === 'Loaded (partial)' ? 'Some files didn’t fit.' : formatCustomModMeta(peer);
      hint.style.visibility = needsTrust || peer.status === 'Loaded (partial)' ? 'visible' : 'collapse';
    }

    const hasPendingAudio = this.canApproveAudio(peer);
    const audioRow = body.FindChildTraverse(`GlamourAudioRow_${cardKey}`);
    if (isPanelValid(audioRow)) {
      audioRow.style.visibility = hasPendingAudio ? 'visible' : 'collapse';
    }
    const audioLbl = body.FindChildTraverse(`GlamourLoadAudioLbl_${cardKey}`);
    if (isPanelValid(audioLbl)) {
      audioLbl.text = formatPendingAudioLabel(peer);
    }

    const trustBtn = body.FindChildTraverse(`GlamourTrust_${cardKey}`);
    setFlag(trustBtn, 'GlamourDisabled', isCrashBlocked(peer) && !this.blockedHash(peer));
    setFlag(trustBtn, 'GlamourActionTrusted', peer.trusted);
    setFlag(trustBtn, 'GlamourActionTrustPrompt', needsTrust);
    const trustLbl = body.FindChildTraverse(`GlamourTrustLbl_${cardKey}`);
    if (isPanelValid(trustLbl)) trustLbl.text = this.trustButtonLabel(peer);

    const hideBtn = body.FindChildTraverse(`GlamourHide_${cardKey}`);
    setFlag(hideBtn, 'GlamourActionActive', peer.hidden);
    const hideLbl = body.FindChildTraverse(`GlamourHideLbl_${cardKey}`);
    if (isPanelValid(hideLbl)) hideLbl.text = peer.hidden ? 'Show Skin' : 'Hide Skin';

    const muteBtn = body.FindChildTraverse(`GlamourMute_${cardKey}`);
    setFlag(muteBtn, 'GlamourActionActive', peer.muted);
    const muteLbl = body.FindChildTraverse(`GlamourMuteLbl_${cardKey}`);
    if (isPanelValid(muteLbl)) muteLbl.text = peer.muted ? 'Unmute SFX' : 'Mute SFX';

    const hash = peer.sliceSha256 ?? '';
    const alreadyFlagged = Boolean(hash && this.flaggedHashes.has(hash));
    const canFlag = Boolean(hash) && !alreadyFlagged;
    setFlag(body.FindChildTraverse(`GlamourFlag_${cardKey}`), 'GlamourDisabled', !canFlag);
    const flagLbl = body.FindChildTraverse(`GlamourFlagLbl_${cardKey}`);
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
