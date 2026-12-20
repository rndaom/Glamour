import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { GhostlyAtmosphere, type GhostlyAtmosphereVariant } from './components/GhostlyAtmosphere';
import { Sidebar, SCREENS, type ScreenId, type StatusTone } from './components/Sidebar';
import { SanctumView, type PlayPhase } from './components/SanctumView';
import { WardrobeView } from './components/WardrobeView';
import { HealthView } from './components/HealthView';
import { SettingsView } from './components/SettingsView';
import { attentionCount, heroNameFromSlug, isCrashBlocked, isLive, liveAudioRestartNote, plural } from './components/copy';
import {
  checkForUpdates,
  getAppInfo,
  getLiveStatus,
  getWardrobeOverview,
  isTauriRuntime,
  launchDeadlock,
  runHealthCheck,
  stepAsideForGame,
  type AppInfo,
  type GlamourSettings,
  type HealthCheckReport,
  type LiveRuntimeStatus,
  type UpdateCheckResult,
  type WardrobeOverview,
} from './lib/ipc';

const PREVIEW_LAUNCH_MS = 900;
const LAUNCH_SLOW_MS = 90_000;

function initialScreen(): ScreenId {
  const raw = new URLSearchParams(window.location.search).get('screen');
  return SCREENS.some((s) => s.id === raw) ? (raw as ScreenId) : 'play';
}

function isTypingTarget(el: EventTarget | null): boolean {
  if (!(el instanceof HTMLElement)) return false;
  return el.isContentEditable || el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT';
}

function detectInitialSoftwareRenderer(tauri: boolean): boolean {
  if (!tauri || typeof navigator === 'undefined') return false;
  const ua = navigator.userAgent;
  return /Linux/i.test(ua) && /AppleWebKit/i.test(ua) && !/Chrome|Chromium|Edg/i.test(ua);
}

/** Frame budget for looping animations when WebKitGTK composites in software. */
const STEPPED_FRAME_MS = 50;

/**
 * Software-composited WebKitGTK repaints on every display refresh while any animation runs, which
 * pins a core on 240 Hz and 480 Hz monitors. Looping CSS animations are held and advanced on a
 * fixed budget here instead, so the page still moves but only repaints a few times a second.
 * One-shot animations and transitions are left to run natively.
 */
function useSteppedLoopingAnimations(enabled: boolean, suspended: boolean) {
  const steppedRef = useRef(new WeakSet<Animation>());

  useEffect(() => {
    if (!enabled || suspended) return;
    let last = performance.now();
    const timer = window.setInterval(() => {
      const now = performance.now();
      const dt = Math.min(now - last, 250);
      last = now;
      for (const anim of document.getAnimations()) {
        if (anim.effect?.getTiming().iterations !== Infinity) continue;
        if (anim.playState === 'running') {
          anim.pause();
          steppedRef.current.add(anim);
        }
        if (!steppedRef.current.has(anim)) continue;
        // A stylesheet pause (hidden mist layers) no longer reaches an animation the ticker has paused.
        const effect = anim.effect as KeyframeEffect;
        if (effect.target && getComputedStyle(effect.target, effect.pseudoElement).animationPlayState.includes('paused')) continue;
        anim.currentTime = Number(anim.currentTime ?? 0) + dt * anim.playbackRate;
      }
    }, STEPPED_FRAME_MS);
    return () => window.clearInterval(timer);
  }, [enabled, suspended]);

  useEffect(() => {
    if (!enabled) return;
    const stepped = steppedRef.current;
    return () => {
      for (const anim of document.getAnimations()) {
        if (stepped.has(anim)) anim.play();
      }
    };
  }, [enabled]);
}

/** In browser preview, Deadlock "opens" into the hideout so the whole flow can be tried. */
function buildPreviewSession(base: LiveRuntimeStatus): LiveRuntimeStatus {
  return {
    ...base,
    state: 'in_hideout',
    agentRunning: true,
    localHeroSlug: null,
    activePeers: [],
    syncProgress: null,
    updatedAtEpochS: Math.floor(Date.now() / 1000),
  };
}

export default function App() {
  const tauri = isTauriRuntime();
  const [booted, setBooted] = useState(false);
  const [appInfo, setAppInfo] = useState<AppInfo | null>(null);
  const [status, setStatus] = useState<LiveRuntimeStatus | null>(null);
  const [previewSession, setPreviewSession] = useState<LiveRuntimeStatus | null>(null);
  const [wardrobe, setWardrobe] = useState<WardrobeOverview | null>(null);
  const [health, setHealth] = useState<HealthCheckReport | null>(null);
  const [update, setUpdate] = useState<UpdateCheckResult | null>(null);
  const [screen, setScreen] = useState<ScreenId>(initialScreen);
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [launching, setLaunching] = useState(false);
  const [launchSlow, setLaunchSlow] = useState(false);
  const [launchError, setLaunchError] = useState<string | null>(null);
  const launchedByAppRef = useRef(false);
  const statusSeqRef = useRef(0);
  const wardrobeSeqRef = useRef(0);
  const prevNativeVisibleRef = useRef(true);
  const stepAsideTimerRef = useRef<number | undefined>(undefined);
  const prevLiveRef = useRef(false);
  const prevLocalHeroRef = useRef<string | null>(null);
  const prevBlockedRef = useRef('');
  const [settingsAnchor, setSettingsAnchor] = useState<string | null>(null);
  const [documentHidden, setDocumentHidden] = useState(() => document.hidden);
  const [nativeVisible, setNativeVisible] = useState(true);
  const [softwareRenderer, setSoftwareRenderer] = useState(() => detectInitialSoftwareRenderer(tauri));
  const windowHidden = documentHidden || !nativeVisible;
  useSteppedLoopingAnimations(softwareRenderer, windowHidden);

  const refreshStatus = useCallback(async () => {
    const seq = ++statusSeqRef.current;
    try {
      const next = await getLiveStatus();
      if (seq === statusSeqRef.current) {
        setStatus(next);
      }
      return next;
    } catch {
      return null;
    }
  }, []);

  const refreshAfterSetup = useCallback(async () => {
    const next = await refreshStatus();
    void runHealthCheck(false)
      .then((r) => setHealth(r))
      .catch(() => undefined);
    return next;
  }, [refreshStatus]);

  const updateWardrobe = useCallback(
    (
      updater:
        | WardrobeOverview
        | null
        | ((prev: WardrobeOverview | null) => WardrobeOverview | null),
    ) => {
      wardrobeSeqRef.current += 1;
      setWardrobe(updater);
    },
    [],
  );

  const refreshWardrobe = useCallback(async (forceRescan = false) => {
    const seq = ++wardrobeSeqRef.current;
    const next = await getWardrobeOverview(forceRescan);
    if (seq === wardrobeSeqRef.current) {
      setWardrobe(next);
    }
    return next;
  }, []);

  // Boot: the shell waits for the runtime state so `live` can render directly, without beats.
  useEffect(() => {
    let alive = true;
    const bootStatusSeq = ++statusSeqRef.current;
    const bootWardrobeSeq = ++wardrobeSeqRef.current;
    void Promise.allSettled([getAppInfo(), getLiveStatus()])
      .then(([infoRes, liveRes]) => {
        if (!alive) return;
        if (infoRes.status === 'fulfilled') {
          const info = infoRes.value;
          setAppInfo(info);
          if (typeof info.softwareRenderer === 'boolean') {
            setSoftwareRenderer(info.softwareRenderer);
          }
        }
        if (liveRes.status === 'fulfilled' && bootStatusSeq === statusSeqRef.current) {
          setStatus(liveRes.value);
        }
      })
      .finally(() => {
        if (alive) setBooted(true);
      });
    void getWardrobeOverview(false)
      .then((w) => {
        if (alive && bootWardrobeSeq === wardrobeSeqRef.current) {
          setWardrobe(w);
        }
      })
      .catch(() => undefined);
    void runHealthCheck(false)
      .then((r) => alive && setHealth(r))
      .catch(() => undefined);
    void checkForUpdates()
      .then((u) => alive && setUpdate(u))
      .catch(() => undefined);
    return () => {
      alive = false;
      window.clearTimeout(stepAsideTimerRef.current);
    };
  }, []);

  useLayoutEffect(() => {
    if (softwareRenderer) {
      document.documentElement.dataset.softwareRenderer = '1';
    } else {
      delete document.documentElement.dataset.softwareRenderer;
    }
    return () => {
      delete document.documentElement.dataset.softwareRenderer;
    };
  }, [softwareRenderer]);

  useEffect(() => {
    const onVisibility = () => setDocumentHidden(document.hidden);
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, []);

  // Track native GTK/Tauri tray hide & show so WebKitGTK pauses animations while hidden.
  useEffect(() => {
    if (!tauri) return;
    let alive = true;
    let unlisten: (() => void) | null = null;
    void invoke<boolean>('is_window_visible')
      .then((visible) => {
        if (alive) {
          prevNativeVisibleRef.current = visible;
          setNativeVisible(visible);
        }
      })
      .catch(() => undefined);
    void listen<boolean>('glamour://window-visible', (event) => {
      if (!alive) return;
      const visible = Boolean(event.payload);
      const becameVisible = visible && !prevNativeVisibleRef.current;
      prevNativeVisibleRef.current = visible;
      setNativeVisible(visible);
      if (becameVisible) {
        void refreshStatus();
        void refreshWardrobe(false).catch(() => undefined);
      }
    })
      .then((fn) => {
        if (alive) {
          unlisten = fn;
        } else {
          fn();
        }
      })
      .catch(() => undefined);
    return () => {
      alive = false;
      unlisten?.();
    };
  }, [tauri, refreshStatus, refreshWardrobe]);

  // Live status polling (desktop only; the preview store is static).
  useEffect(() => {
    if (!tauri || windowHidden) return;
    const id = window.setInterval(() => void refreshStatus(), launching ? 1500 : 4000);
    return () => window.clearInterval(id);
  }, [tauri, windowHidden, launching, refreshStatus]);

  const effective = previewSession ?? status;
  const live = isLive(effective);
  const audioNote = liveAudioRestartNote(effective);

  useEffect(() => {
    if (live) {
      setLaunchError(null);
    } else {
      window.clearTimeout(stepAsideTimerRef.current);
      stepAsideTimerRef.current = undefined;
    }
    if (launching && live) {
      setLaunching(false);
      setLaunchSlow(false);
      if (tauri && launchedByAppRef.current) {
        launchedByAppRef.current = false;
        window.clearTimeout(stepAsideTimerRef.current);
        stepAsideTimerRef.current = window.setTimeout(() => {
          stepAsideTimerRef.current = undefined;
          void stepAsideForGame();
        }, 1200);
      }
    }
  }, [launching, live, tauri]);

  const blockedMods = effective?.activePeers.filter(isCrashBlocked)
    .map((p) => `${p.status}:${p.sliceSha256}:${p.audioStatus}:${p.audioLayerHash}`).sort().join(',') ?? '';
  useEffect(() => {
    const heroSlug = effective?.localHeroSlug ?? null;
    if (prevLiveRef.current !== live || prevLocalHeroRef.current !== heroSlug || prevBlockedRef.current !== blockedMods) {
      prevLiveRef.current = live;
      prevLocalHeroRef.current = heroSlug;
      prevBlockedRef.current = blockedMods;
      if (booted) {
        void refreshWardrobe(false).catch(() => undefined);
      }
    }
  }, [booted, live, effective?.localHeroSlug, blockedMods, refreshWardrobe]);

  useEffect(() => {
    if (!launching) return;
    const id = window.setTimeout(() => setLaunchSlow(true), LAUNCH_SLOW_MS);
    return () => window.clearTimeout(id);
  }, [launching]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return;
      if (e.key === '[' && !isTypingTarget(e.target)) {
        if (document.querySelector('[data-hero-drawer][data-open]')) return;
        e.preventDefault();
        setSidebarOpen((o) => !o);
      } else if (e.key === 'Escape') {
        setSidebarOpen(false);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const phase: PlayPhase = !effective
    ? 'idle'
    : effective.state === 'setup_needed'
      ? 'setup'
      : live
        ? 'live'
        : launching
          ? 'launching'
          : 'idle';

  const handlePlay = useCallback(async () => {
    if (launching || !status) return;
    setLaunchError(null);
    setLaunchSlow(false);
    setLaunching(true);
    launchedByAppRef.current = true;
    try {
      await launchDeadlock();
    } catch {
      launchedByAppRef.current = false;
      setLaunching(false);
      setLaunchError('Deadlock did not start. Try opening it from Steam.');
      return;
    }
    if (!tauri) {
      window.setTimeout(() => setPreviewSession(buildPreviewSession(status)), PREVIEW_LAUNCH_MS);
    }
  }, [launching, status, tauri]);

  const stopWaiting = useCallback(() => {
    launchedByAppRef.current = false;
    setLaunching(false);
    setLaunchSlow(false);
  }, []);

  // Preview only: end the simulated session (or the preview's in-match scenario) to try the reverse morph.
  const endPreview = useCallback(() => {
    if (previewSession) {
      setPreviewSession(null);
      return;
    }
    setStatus((s) =>
      s ? { ...s, state: 'ready', localHeroSlug: null, activePeers: [], activeMatchId: null, syncProgress: null } : s,
    );
  }, [previewSession]);

  const navigate = useCallback((next: ScreenId) => {
    setScreen(next);
    if (next !== 'settings') setSettingsAnchor(null);
  }, []);

  const openUpdates = useCallback(() => {
    setSettingsAnchor('updates');
    setScreen('settings');
  }, []);

  const applySettings = useCallback(
    (next: GlamourSettings) => {
      updateWardrobe((w) => (w ? { ...w, settings: next } : w));
    },
    [updateWardrobe],
  );

  const heroNames = useMemo(() => {
    const map = new Map<string, string>();
    for (const h of wardrobe?.heroes ?? []) map.set(h.slug, h.displayName);
    return (slug: string) => map.get(slug) ?? heroNameFromSlug(slug);
  }, [wardrobe]);

  const liveDirectMode = Boolean(effective?.agentRunning && effective.mountMode === 'direct');
  const liveStaleAgent = Boolean(
    effective?.agentRunning &&
      appInfo?.version &&
      effective.agentVersion !== null &&
      effective.agentVersion.trim() !== appInfo.version,
  );
  const hasLiveCheckWarn = Boolean(
    health?.checks.some((c) => c.id === 'live_runtime' && c.status !== 'pass'),
  );
  const attention =
    attentionCount(health?.checks) + (!hasLiveCheckWarn && (liveDirectMode || liveStaleAgent) ? 1 : 0);
  let tone: StatusTone = 'ready';
  let statusText = 'Ready to play';
  if (live) {
    if (liveDirectMode) {
      tone = 'attention';
      statusText = 'Local only (static mode)';
    } else if (liveStaleAgent) {
      tone = 'attention';
      statusText = 'Restart needed (older agent)';
    } else {
      tone = 'live';
      statusText = 'Deadlock is live';
    }
  } else if (phase === 'setup') {
    tone = 'attention';
    statusText = 'Needs a quick setup';
  } else if (attention > 0) {
    tone = 'attention';
    statusText = `${plural(attention, 'thing')} to look at`;
  }

  const variant: GhostlyAtmosphereVariant =
    screen !== 'play' ? 'subtle' : phase === 'live' ? 'live' : phase === 'launching' ? 'launching' : 'idle';

  return (
    <div
      className="app"
      data-screen={screen}
      data-runtime-state={effective?.state ?? 'loading'}
      data-phase={phase}
      data-window-hidden={windowHidden ? 'true' : undefined}
    >
      <GhostlyAtmosphere variant={variant} paused={windowHidden} />

      {booted ? (
        <>
          <main className="stage">
            {screen === 'play' ? (
              <SanctumView
                phase={phase}
                status={effective}
                audioNote={audioNote}
                appVersion={appInfo?.version ?? null}
                wardrobe={wardrobe}
                heroName={heroNames}
                isPreview={!tauri}
                attention={attention}
                updateAvailable={Boolean(update?.updateAvailable)}
                launchSlow={launchSlow}
                launchError={launchError}
                onPlay={handlePlay}
                onStopWaiting={stopWaiting}
                onEndPreview={endPreview}
                onOpenHealth={() => navigate('health')}
                onOpenUpdates={openUpdates}
                onOpenSettings={() => navigate('settings')}
                onRescan={() => refreshWardrobe(true)}
                onStatusRefresh={refreshAfterSetup}
                onSettingsChange={applySettings}
              />
            ) : null}
            {screen === 'mods' ? (
              <WardrobeView
                key="mods"
                wardrobe={wardrobe}
                audioNote={audioNote}
                onWardrobe={updateWardrobe}
                onRescan={() => refreshWardrobe(true)}
                active={screen === 'mods'}
              />
            ) : null}
            {screen === 'health' ? (
              <HealthView
                key="health"
                report={health}
                status={effective}
                appVersion={appInfo?.version ?? null}
                onReport={setHealth}
                onStatusRefresh={refreshStatus}
                onWardrobeRefresh={() => void refreshWardrobe(false).catch(() => undefined)}
              />
            ) : null}
            {screen === 'settings' ? (
              <SettingsView
                key="settings"
                appInfo={appInfo}
                wardrobe={wardrobe}
                audioNote={audioNote}
                update={update}
                anchor={settingsAnchor}
                onUpdate={setUpdate}
                onSettingsChange={applySettings}
                onWardrobe={updateWardrobe}
                onWardrobeRefresh={() => void refreshWardrobe(false).catch(() => undefined)}
                onStatusRefresh={refreshAfterSetup}
              />
            ) : null}
          </main>

          <Sidebar
            screen={screen}
            open={sidebarOpen}
            tone={tone}
            statusText={statusText}
            onNavigate={navigate}
            onOpenChange={setSidebarOpen}
          />
        </>
      ) : null}
    </div>
  );
}
