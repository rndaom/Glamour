import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  type RefObject,
} from 'react';
import { ChevronRight } from 'lucide-react';
import {
  copyText,
  getSteamDiscovery,
  setPeerOverride,
  setupSteamOneClick,
  unquarantineHash,
  type GlamourSettings,
  type LivePeerEntry,
  type LiveRuntimeStatus,
  type PeerOverrideRequest,
  type SetupResult,
  type SteamDiscovery,
  type WardrobeOverview,
} from '../lib/ipc';
import {
  audioStatusText,
  blockedPeerHash,
  customModActionLabel,
  customModMeta,
  isCrashBlocked,
  peerStatusText,
  pendingAudioActionLabel,
  plural,
  uploadStatus,
} from './copy';
import { HeroPortrait, useNotice } from './ui';

export type PlayPhase = 'setup' | 'idle' | 'launching' | 'live';

const EASE = 'cubic-bezier(0.22, 1, 0.36, 1)';
const MORPH_MS = 360;

interface SanctumViewProps {
  phase: PlayPhase;
  status: LiveRuntimeStatus | null;
  audioNote: string | null;
  appVersion?: string | null;
  wardrobe: WardrobeOverview | null;
  heroName: (slug: string) => string;
  isPreview: boolean;
  attention: number;
  updateAvailable: boolean;
  launchSlow: boolean;
  launchError: string | null;
  onPlay: () => void;
  onStopWaiting: () => void;
  onEndPreview: () => void;
  onOpenHealth: () => void;
  onOpenUpdates: () => void;
  onOpenSettings: () => void;
  onRescan: () => Promise<WardrobeOverview>;
  onStatusRefresh: () => Promise<LiveRuntimeStatus | null>;
  onSettingsChange: (settings: GlamourSettings) => void;
}

type SetupStep = 'ready' | 'working' | 'steam_running' | 'restarting';

function prefersReducedMotion(): boolean {
  return window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
}

export function SanctumView(props: SanctumViewProps) {
  const { phase } = props;
  const pillRef = useRef<HTMLButtonElement>(null);
  const chipRef = useRef<HTMLDivElement>(null);
  const magnetRef = useRef<HTMLDivElement>(null);
  const prevPhase = useRef(phase);
  const [returning, setReturning] = useState(false);
  const [announce, setAnnounce] = useState('');

  const [setupStep, setSetupStep] = useState<SetupStep>('ready');
  const [setupNote, setSetupNote] = useState<{ text: string; to?: 'health' | 'settings' } | null>(null);
  const [setupResult, setSetupResult] = useState<SetupResult | null>(null);
  const [discovery, setDiscovery] = useState<SteamDiscovery | null>(null);
  const [accountIds, setAccountIds] = useState<string[]>([]);
  const [notice, showNotice] = useNotice();

  // ---------------------------------------------------------------------
  // Beat B: FLIP the pill into the live chip (and back when the match ends).
  // ---------------------------------------------------------------------
  useLayoutEffect(() => {
    const prev = prevPhase.current;
    prevPhase.current = phase;
    if (prev === phase) return;
    const entering = phase === 'live' && prev !== 'live';
    const leaving = prev === 'live' && phase !== 'live';
    if (!entering && !leaving) return;

    const pill = pillRef.current;
    const chip = chipRef.current;
    if (!pill || !chip) return;

    let focusTimer: number | undefined;
    if (entering) {
      setAnnounce('Deadlock is live');
      focusTimer = window.setTimeout(() => chip.focus({ preventScroll: true }), 500);
    } else {
      setAnnounce('');
      setReturning(true);
    }
    const doneTimer = window.setTimeout(() => setReturning(false), 520);

    if (!prefersReducedMotion()) {
      const source = entering ? pill : chip;
      const target = entering ? chip : pill;
      const first = source.getBoundingClientRect();
      const last = target.getBoundingClientRect();
      if (last.width > 0 && last.height > 0) {
        const dx = first.left - last.left;
        const dy = first.top - last.top;
        const sx = first.width / last.width;
        const sy = first.height / last.height;
        const timing: KeyframeAnimationOptions = { duration: MORPH_MS, easing: EASE };
        target.animate(
          [
            { transform: `translate(${dx}px, ${dy}px) scale(${sx}, ${sy})` },
            { transform: 'translate(0px, 0px) scale(1, 1)' },
          ],
          timing,
        );
        if (entering) {
          chip.querySelector('.chip-emerald')?.animate([{ opacity: 1 }, { opacity: 0 }], timing);
          chip
            .querySelector('.chip-content')
            ?.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 200, delay: 160, easing: EASE, fill: 'backwards' });
        } else {
          pill.querySelector('.pill-fill')?.animate([{ opacity: 0.2 }, { opacity: 1 }], timing);
        }
      }
    }
    return () => {
      window.clearTimeout(focusTimer);
      window.clearTimeout(doneTimer);
    };
  }, [phase]);

  // Leave the setup flow cleanly once Glamour is configured.
  useEffect(() => {
    if (phase !== 'setup') {
      setSetupStep('ready');
      setSetupNote(null);
    }
  }, [phase]);

  // ---------------------------------------------------------------------
  // The pill: magnetic hover, press, and its actions.
  // ---------------------------------------------------------------------
  const magnetActive = phase === 'idle' || phase === 'setup';

  const onMagnetMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const el = magnetRef.current;
    if (!el || !magnetActive || e.pointerType !== 'mouse' || prefersReducedMotion()) return;
    const r = el.getBoundingClientRect();
    const x = Math.max(-8, Math.min(8, (e.clientX - (r.left + r.width / 2)) * 0.12));
    const y = Math.max(-6, Math.min(6, (e.clientY - (r.top + r.height / 2)) * 0.2));
    el.style.transform = `translate(${x.toFixed(1)}px, ${y.toFixed(1)}px)`;
  };
  const onMagnetLeave = () => {
    if (magnetRef.current) magnetRef.current.style.transform = '';
  };
  useEffect(() => {
    if (!magnetActive) onMagnetLeave();
  }, [magnetActive]);

  const press = () => {
    const pill = pillRef.current;
    if (!pill || prefersReducedMotion()) return;
    const { width: w, height: h } = pill.getBoundingClientRect();
    pill.animate(
      [
        { transform: 'none' },
        { transform: `translate(${(w * 0.02).toFixed(2)}px, ${(h * 0.02).toFixed(2)}px) scale(0.96)`, offset: 0.5 },
        { transform: 'none' },
      ],
      { duration: 160, easing: EASE },
    );
  };

  const runSetup = async (autoRestartSteam: boolean) => {
    setSetupStep(autoRestartSteam ? 'restarting' : 'working');
    setSetupNote(null);
    try {
      let disc = discovery;
      if (!disc || disc.accounts.length === 0) {
        disc = await getSteamDiscovery().catch(() => null);
        if (disc) setDiscovery(disc);
      }
      let ids = accountIds;
      if (ids.length === 0 && disc) {
        const stale = disc.accounts
          .filter((a) => a.launcherNeedsUpdate)
          .map((a) => a.accountId);
        const recent = disc.accounts.find((a) => a.mostRecent) ?? disc.accounts[0];
        ids = Array.from(new Set([...(recent ? [recent.accountId] : []), ...stale]));
        setAccountIds(ids);
      }
      const res = await setupSteamOneClick({ accountIds: ids, autoRestartSteam });
      setSetupResult(res);
      if (res.status === 'installed') {
        setSetupStep('ready');
        showNotice(res.steamRestarted ? 'All set. Steam is back up.' : 'All set.');
        await props.onStatusRefresh();
      } else if (res.status === 'steam_running') {
        setSetupStep('steam_running');
      } else if (res.status === 'steam_not_found') {
        setSetupStep('ready');
        setSetupNote({ text: 'Glamour could not find Steam. Install Steam and Deadlock, then try again.' });
      } else {
        setSetupStep('ready');
        setSetupNote({
          text: res.message || 'Setup did not finish. Health shows what went wrong.',
          to: 'health',
        });
      }
    } catch (err) {
      const detail = err instanceof Error ? err.message : typeof err === 'string' ? err : '';
      setSetupStep('ready');
      setSetupNote({
        text: detail || 'Setup did not finish. Health shows what went wrong.',
        to: 'health',
      });
    }
  };

  const onPillClick = () => {
    if (pillBusy) return;
    press();
    if (phase === 'setup') {
      void runSetup(setupStep === 'steam_running');
      return;
    }
    props.onPlay();
  };

  const copyLaunchOption = async () => {
    const text = setupResult?.manualLaunchOptions || discovery?.recommendedLaunchOptions;
    if (!text) return;
    try {
      await copyText(text);
      showNotice('Copied. In Steam, paste it into Deadlock\u2019s launch options.');
    } catch {
      showNotice('Could not copy to clipboard.');
    }
  };

  const setupMode = phase === 'setup';
  const labels = setupMode
    ? ['Set up with Steam', 'Adding Glamour to Steam', 'Restart Steam & finish']
    : ['Play Deadlock', 'Starting Deadlock'];
  const activeLabel = setupMode
    ? setupStep === 'working' || setupStep === 'restarting'
      ? 1
      : setupStep === 'steam_running'
        ? 2
        : 0
    : phase === 'launching'
      ? 1
      : 0;
  const pillBusy =
    phase === 'launching' || phase === 'live' || setupStep === 'working' || setupStep === 'restarting';

  return (
    <section
      className="sanctum"
      data-phase={phase}
      data-returning={returning ? '' : undefined}
      aria-label="Play"
    >
      <div className="idle-stack" inert={phase === 'live'}>
        <div className="idle-mark idle-fade">
          <div className="idle-mark-body">
            <img
              src="/glamour-mark-132.png"
              srcSet="/glamour-mark-132.png 1x, /glamour-mark-264.png 2x"
              alt=""
              width={132}
              height={132}
            />
            <span className="idle-glint" aria-hidden="true" />
          </div>
        </div>
        <h1 className="idle-wordmark idle-fade">Glamour</h1>
        <div
          ref={magnetRef}
          className="pill-magnet"
          onPointerMove={onMagnetMove}
          onPointerLeave={onMagnetLeave}
        >
          <button
            ref={pillRef}
            type="button"
            className="play-pill"
            data-play-button=""
            aria-disabled={pillBusy}
            aria-label={labels[activeLabel]}
            onClick={onPillClick}
          >
            <span className="pill-fill" />
            <span className="pill-labels" aria-hidden="true">
              {labels.map((label, i) => (
                <span key={label} className="pill-label" data-active={i === activeLabel ? '' : undefined}>
                  {label}
                </span>
              ))}
            </span>
          </button>
        </div>
        <div className="idle-fade whisper-slot">
          <Whisper
            {...props}
            setupStep={setupStep}
            setupNote={setupNote}
            notice={notice}
            discovery={discovery}
            accountIds={accountIds}
            onAccountIds={setAccountIds}
            onCopyLaunchOption={copyLaunchOption}
          />
        </div>
      </div>

      <div className="live-layer" inert={phase !== 'live'}>
        <LiveBlock {...props} chipRef={chipRef} />
      </div>

      <div className="sr-only" aria-live="polite">
        {announce}
      </div>
    </section>
  );
}

// ---------------------------------------------------------------------------
// The one quiet line under the button.
// ---------------------------------------------------------------------------

function Whisper(
  props: SanctumViewProps & {
    setupStep: SetupStep;
    setupNote: { text: string; to?: 'health' | 'settings' } | null;
    notice: string | null;
    discovery: SteamDiscovery | null;
    accountIds: string[];
    onAccountIds: (ids: string[]) => void;
    onCopyLaunchOption: () => void;
  },
) {
  const { phase } = props;
  let key = 'empty';
  let body: ReactNode = null;
  let delay = 0;

  if (phase === 'launching') {
    if (props.launchSlow) {
      key = 'slow';
      body = (
        <>
          Still waiting. If Deadlock did not open, start it from Steam.{' '}
          <button type="button" className="link" onClick={props.onStopWaiting}>
            Stop waiting
          </button>
        </>
      );
    } else {
      key = 'waiting';
      delay = 500;
      body = 'Waiting for Deadlock to open.';
    }
  } else if (phase === 'setup') {
    if (props.setupStep === 'steam_running') {
      const accounts = props.discovery?.accounts ?? [];
      key = 'steam-running';
      body = (
        <div className="steam-prompt" data-steam-prompt="">
          <p>Steam is open right now. Close Steam briefly so Glamour can add itself?</p>
          {accounts.length > 1 ? (
            <div className="choice-row" role="group" aria-label="Steam accounts">
              <span className="small faint">For</span>
              {accounts.map((a) => {
                const on = props.accountIds.includes(a.accountId);
                return (
                  <button
                    key={a.accountId}
                    type="button"
                    className="choice"
                    aria-pressed={on}
                    onClick={() =>
                      props.onAccountIds(
                        on
                          ? props.accountIds.filter((id) => id !== a.accountId)
                          : [...props.accountIds, a.accountId],
                      )
                    }
                  >
                    {a.personaName}
                  </button>
                );
              })}
            </div>
          ) : null}
          <div className="steam-prompt-actions">
            <button type="button" className="btn btn-ghost btn-sm" onClick={props.onCopyLaunchOption}>
              Copy launch option instead
            </button>
          </div>
          {props.notice ? <p className="notice">{props.notice}</p> : null}
        </div>
      );
    } else if (props.setupStep === 'restarting') {
      key = 'restarting';
      body = 'Restarting Steam. This takes a few seconds.';
    } else if (props.setupNote) {
      const note = props.setupNote;
      key = `note-${note.text}`;
      body = note.to ? (
        <button
          type="button"
          className="whisper-action"
          onClick={note.to === 'health' ? props.onOpenHealth : props.onOpenSettings}
        >
          {note.text}
        </button>
      ) : (
        note.text
      );
    } else if (props.setupStep === 'ready') {
      key = 'setup-hint';
      body = 'One click adds Glamour to Deadlock in Steam.';
    }
  } else if (phase === 'idle') {
    if (props.launchError) {
      key = 'launch-error';
      body = props.launchError;
    } else if (props.notice) {
      key = `notice-${props.notice}`;
      body = props.notice;
    } else if (props.attention > 0) {
      key = 'attention';
      body = (
        <button type="button" className="whisper-action" onClick={props.onOpenHealth} data-whisper="attention">
          <span className="status-dot" data-tone="attention" />
          {props.attention === 1 ? '1 thing needs a look' : `${props.attention} things need a look`}
        </button>
      );
    } else if (props.updateAvailable) {
      key = 'update';
      body = (
        <button type="button" className="whisper-action" onClick={props.onOpenUpdates} data-whisper="update">
          An update is ready
        </button>
      );
    }
  }

  return (
    <div className="whisper" key={key} style={{ animationDelay: `${delay}ms` }} role="status">
      <div style={{ textAlign: 'center' }}>{body}</div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Live session: the active hero card on the left, the match roster on the right.
// ---------------------------------------------------------------------------

const PEER_PREVIEW = 3;

type PeerTone = 'live' | 'pending' | 'info' | 'muted' | 'attention';

function peerTone(peer: LivePeerEntry, hidden: boolean): PeerTone {
  if (hidden || peer.status === 'Hidden') return 'muted';
  if (peer.status === 'Loaded (partial)' || peer.missedWindow || peer.audioStatus?.startsWith('Blocked:')) return 'attention';
  if (peer.status === 'Loaded') return 'live';
  if (peer.status === 'Downloading' || peer.status === 'Verifying' || peer.status === 'Waiting') return 'pending';
  if (peer.status === 'Blocked: Unverified Upload') return 'info';
  if (peer.status.startsWith('Blocked') || peer.status === 'Static Mode (Needs WinFsp)') return 'attention';
  return 'muted';
}

function LiveBlock(props: SanctumViewProps & { chipRef: RefObject<HTMLDivElement | null> }) {
  const { status, wardrobe, heroName, chipRef } = props;
  const [peersOpen, setPeersOpen] = useState(false);
  const [pendingPeers, setPendingPeers] = useState<Record<string, PeerOverrideRequest>>({});
  const [retrying, setRetrying] = useState(false);
  const [notice, showNotice] = useNotice();
  const settings = wardrobe?.settings;
  const upload = uploadStatus(status?.syncProgress ?? null, heroName);
  const retryUpload = async () => {
    if (retrying || !upload?.retry) return;
    setRetrying(true);
    try {
      await props.onRescan();
      await props.onStatusRefresh();
    } catch {
      showNotice('Could not retry the upload.');
    } finally {
      setRetrying(false);
    }
  };

  const slug = status?.localHeroSlug ?? null;
  const title = slug ? heroName(slug) : status?.state === 'in_hideout' ? 'In hideout' : 'Deadlock is open';
  const isDirectMode = Boolean(status?.agentRunning && status.mountMode === 'direct');
  const liveAgentVersion = status?.agentVersion?.trim() || 'unknown';
  const isStaleAgent = Boolean(
    status?.agentRunning &&
      props.appVersion &&
      status.agentVersion !== null &&
      status.agentVersion.trim() !== props.appVersion,
  );
  const liveChipTone = isDirectMode || isStaleAgent ? 'attention' : 'live';
  const liveChipLabel = isDirectMode ? 'Local only' : isStaleAgent ? 'Restart needed' : 'Live';
  const liveWarningText =
    isDirectMode && isStaleAgent
      ? `Running older agent v${liveAgentVersion} in static local-only mode. Open Health to fix.`
      : isDirectMode
        ? 'Only your mods can load. Open Health to install or repair WinFsp.'
        : isStaleAgent
          ? `Running older agent v${liveAgentVersion} (app is v${props.appVersion}). Open Health and restart Deadlock.`
          : null;
  const hero = slug ? wardrobe?.heroes.find((h) => h.slug === slug) : undefined;
  const skin = hero?.skins.find((m) => m.id === hero.activeSkinId)?.name ?? null;
  const audio = hero?.audios.find((m) => m.id === hero.activeAudioId)?.name ?? null;
  const dressedHeroes = (wardrobe?.heroes ?? []).filter((h) => h.activeSkinId || h.activeAudioId);

  const hiddenSet = new Set(settings?.hiddenPeers ?? []);
  const mutedSet = new Set(settings?.mutedPeers ?? []);
  const trustedSet = new Set(settings?.trustedPeers ?? []);
  const peers = status?.activePeers ?? [];
  const resolvePeerHidden = (p: LivePeerEntry) =>
    pendingPeers[p.peerId]?.hidden ?? (p.hidden || hiddenSet.has(p.peerId));
  const resolvePeerMuted = (p: LivePeerEntry) =>
    pendingPeers[p.peerId]?.muted ?? (p.muted || mutedSet.has(p.peerId));
  const resolvePeerTrusted = (p: LivePeerEntry) =>
    pendingPeers[p.peerId]?.trusted ?? (p.trusted || trustedSet.has(p.peerId));
  const synced = peers.filter((p) => p.status === 'Loaded' && !resolvePeerHidden(p)).length;
  const onWay = peers.filter(
    (p) => (p.status === 'Downloading' || p.status === 'Verifying') && !resolvePeerHidden(p),
  ).length;

  let peerLine: string | null = null;
  if (peers.length > 0) {
    peerLine =
      synced > 0
        ? `${plural(synced, 'player')} synced${onWay > 0 ? `, ${onWay} on the way` : ''}`
        : `${plural(peers.length, 'player')} in this match`;
  }
  const shownPeers = peersOpen ? peers : peers.slice(0, PEER_PREVIEW);

  const overridePeer = async (peerId: string, override: PeerOverrideRequest, hash?: string) => {
    setPendingPeers((cur) => ({ ...cur, [peerId]: { ...cur[peerId], ...override } }));
    try {
      const next = hash
        ? await unquarantineHash(hash, settings?.quarantinedHashes ?? [])
        : await setPeerOverride(peerId, override);
      props.onSettingsChange(next);
      const updated = await props.onStatusRefresh();
      if (hash && updated?.activePeers.some((p) => blockedPeerHash(p, [hash]))) {
        showNotice('The mod is still blocked in this match.');
      }
    } catch {
      if (hash) showNotice('Could not allow this mod. Try again.');
    } finally {
      setPendingPeers((cur) => {
        const copy = { ...cur };
        delete copy[peerId];
        return copy;
      });
    }
  };

  return (
    <div className="live-block" data-live-block="">
      <article className="card live-hero">
        <div className="live-hero-art">
          {slug ? (
            <HeroPortrait key={slug} slug={slug} name={title} eager className="portrait-hero" />
          ) : (
            <div className="live-hero-crest">
              <img
                src="/glamour-mark-96.png"
                srcSet="/glamour-mark-96.png 1x, /glamour-mark-192.png 2x"
                alt=""
                width={96}
                height={96}
              />
            </div>
          )}
          <div ref={chipRef} className="live-chip" tabIndex={-1} data-live-chip="">
            <span className="chip-emerald" />
            <span className="chip-content">
              <span className="status-dot" data-tone={liveChipTone} />
              {liveChipLabel}
            </span>
          </div>
          <h1 className="hero-name">{title}</h1>
        </div>
        <div className="live-hero-body">
          {slug ? (
            <div className="loadout-grid">
              <div className="loadout-pill" data-on={skin ? '' : undefined}>
                <span className="loadout-kind">Skin</span>
                <span className="loadout-value">{skin ?? 'Default'}</span>
              </div>
              <div className="loadout-pill" data-on={audio ? '' : undefined}>
                <span className="loadout-kind">Audio</span>
                <span className="loadout-value">{audio ?? 'Default'}</span>
              </div>
            </div>
          ) : (
            <p className="loadout">
              {dressedHeroes.length > 0
                ? `Your mods for ${plural(dressedHeroes.length, 'hero', 'heroes')} are ready.`
                : 'No mods picked yet.'}
            </p>
          )}
          {props.audioNote ? <p className="setting-caption" role="status">{props.audioNote}</p> : null}
          {upload ? (
            <div className="peer-note" role="status" title={upload.details}>
              {retrying ? 'Retrying upload…' : upload.summary}
              {upload.retry && !retrying ? (
                <button type="button" className="btn btn-ghost btn-sm" onClick={() => void retryUpload()}>
                  Retry sync
                </button>
              ) : null}
            </div>
          ) : null}
          {notice ? <p className="notice" role="status">{notice}</p> : null}
          {liveWarningText ? (
            <button
              type="button"
              className="whisper-action"
              style={{ marginTop: 10, textAlign: 'left' }}
              onClick={props.onOpenHealth}
              data-live-warning=""
            >
              <span className="status-dot" data-tone="attention" />
              {liveWarningText}
            </button>
          ) : null}
          {props.isPreview ? (
            <button type="button" className="link preview-end" onClick={props.onEndPreview} data-end-preview="">
              End preview session
            </button>
          ) : null}
        </div>
      </article>

      <section className="card live-match" aria-label="In this match">
        <header className="card-head">
          <h2 className="card-title">In this match</h2>
          {peerLine ? <span className="count-pill">{peerLine}</span> : null}
        </header>
        {peers.length > 0 ? (
          <>
            <ul className="peer-list">
              {shownPeers.map((peer) => {
                const isHidden = resolvePeerHidden(peer);
                const isMuted = resolvePeerMuted(peer);
                const isTrusted = resolvePeerTrusted(peer);
                const isBusy = Boolean(pendingPeers[peer.peerId]);
                const hash = blockedPeerHash(peer, settings?.quarantinedHashes);
                return (
                  <PeerRow
                    key={`${peer.peerId}:${peer.heroSlug}`}
                    peer={peer}
                    heroName={peer.heroSlug ? heroName(peer.heroSlug) : 'Picking hero'}
                    hidden={isHidden}
                    muted={isMuted}
                    trusted={isTrusted}
                    busy={isBusy}
                    onHide={(on) => void overridePeer(peer.peerId, { hidden: on })}
                    onMute={(on) => void overridePeer(peer.peerId, { muted: on })}
                    onAllow={(on) => void overridePeer(peer.peerId, { trusted: on })}
                    onUnblock={hash ? () => void overridePeer(peer.peerId, {}, hash) : undefined}
                  />
                );
              })}
            </ul>
            {peers.length > PEER_PREVIEW ? (
              <button
                type="button"
                className="peer-toggle"
                aria-expanded={peersOpen}
                onClick={() => setPeersOpen((o) => !o)}
                data-peers-toggle=""
              >
                {peersOpen ? 'Show fewer' : `Show all ${peers.length} players`}
                <ChevronRight strokeWidth={1.75} />
              </button>
            ) : null}
          </>
        ) : (
          <div className="peer-empty">
            <p className="peer-note">
              {status?.state === 'in_match'
                ? 'No other Glamour players in this match.'
                : 'Matches sync on their own. Players with Glamour show up here.'}
            </p>
            {dressedHeroes.length > 0 ? (
              <>
                <div className="mini-label">Your loadout</div>
                <ul className="loadout-strip">
                  {dressedHeroes.slice(0, 6).map((h) => (
                    <li key={h.slug}>
                      <HeroPortrait slug={h.slug} name={h.displayName} eager className="portrait-mini" />
                      <span>{h.displayName}</span>
                    </li>
                  ))}
                </ul>
              </>
            ) : null}
          </div>
        )}
      </section>
    </div>
  );
}

function PeerRow({
  peer,
  heroName,
  hidden,
  muted,
  trusted,
  busy,
  onHide,
  onMute,
  onAllow,
  onUnblock,
}: {
  peer: LivePeerEntry;
  heroName: string;
  hidden: boolean;
  muted: boolean;
  trusted: boolean;
  busy: boolean;
  onHide: (on: boolean) => void;
  onMute: (on: boolean) => void;
  onAllow: (on: boolean) => void;
  onUnblock?: () => void;
}) {
  const hasMod = (peer.status !== 'Vanilla fallback' || peer.missedWindow) && peer.modName && peer.modName !== 'Vanilla';
  const tone = peerTone(peer, hidden);
  const audio = !hidden && audioStatusText(peer);
  const needsTrust = !hidden && !trusted && peer.status === 'Blocked: Unverified Upload';
  const hasPendingAudio = !hidden && !muted && !trusted && peer.audioPendingApproval
    && (peer.status === 'Loaded' || peer.status === 'Loaded (partial)' || peer.missedWindow || peer.audioLayerName);
  const allowLabel = trusted
    ? 'Allowed'
    : needsTrust
      ? customModActionLabel(peer)
      : 'Allow';
  return (
    <li className="peer-row" data-tone={tone}>
      <HeroPortrait slug={peer.heroSlug} name={heroName} eager className="portrait-thumb" />
      <div className="peer-text">
        <div className="peer-name">{peer.playerName}</div>
        <div className="peer-detail">
          {heroName}
          {hasMod ? ` \u00b7 ${peer.modName}` : ''}
        </div>
        {!hidden && peer.status === 'Loaded (partial)' ? (
          <div className="peer-reason">Some files didn’t fit.</div>
        ) : null}
        {audio ? <div className="peer-reason">Audio · {audio}</div> : null}
        {needsTrust ? (
          <div className="peer-meta">{customModMeta(peer)}</div>
        ) : null}
        {hasPendingAudio ? (
          <div className="peer-audio-prompt">
            <button
              type="button"
              className="peer-audio-btn"
              disabled={busy}
              onClick={() => onAllow(true)}
            >
              {pendingAudioActionLabel(peer)}
            </button>
          </div>
        ) : null}
      </div>
      <span className="state-pill" data-tone={tone}>
        <span className="status-dot" />
        {peerStatusText(peer, hidden)}
        {muted ? ', muted' : ''}
      </span>
      <div className="peer-actions">
        <button
          type="button"
          className="btn btn-ghost btn-sm"
          disabled={busy}
          onClick={() => onHide(!hidden)}
          aria-pressed={hidden}
        >
          {hidden ? 'Show' : 'Hide'}
        </button>
        <button
          type="button"
          className="btn btn-ghost btn-sm"
          disabled={busy}
          onClick={() => onMute(!muted)}
          aria-pressed={muted}
        >
          {muted ? 'Unmute' : 'Mute'}
        </button>
        {isCrashBlocked(peer) ? (
          <button type="button" className="btn btn-primary btn-sm" disabled={busy || !onUnblock} onClick={onUnblock}>
            {onUnblock ? 'Allow again' : 'Blocked'}
          </button>
        ) : (
          <button
            type="button"
            className={needsTrust ? 'btn btn-primary btn-sm' : 'btn btn-ghost btn-sm'}
            disabled={busy}
            onClick={() => onAllow(!trusted)}
            aria-pressed={!needsTrust && trusted}
          >
            {allowLabel}
          </button>
        )}
      </div>
    </li>
  );
}
