// Synclock Panorama runtime entry point.
// Bootstraps inside an unconflicted HudCore panel (hud_personal_best.vxml_c) with a
// single-instance lifecycle guard so hot reloads never leak timers or duplicate Escape buttons.

import { SoundGenDispatcher } from './convar';
import type { PanoramaPanel } from './panorama';
import { SynclockBridge } from './synclock_bridge';
import { SynclockRosterWatcher } from './synclock_roster';
import { SynclockEscapeUi } from './synclock_ui';

const RUNTIME_STORE_KEY = 'SynclockPanoramaRuntime';

interface StoredInstance {
  generation: number;
  cleanup: () => void;
}

function topPanelOf(p: PanoramaPanel | null): PanoramaPanel | null {
  let cur = p;
  let last = p;
  let guard = 0;
  while (cur && (!cur.IsValid || cur.IsValid()) && guard++ < 40) {
    last = cur;
    try {
      const parent = cur.GetParent();
      if (!parent || (parent.IsValid && !parent.IsValid())) break;
      cur = parent;
    } catch {
      break;
    }
  }
  return last;
}

function getRuntimeStore(rootPanel: PanoramaPanel | null): Record<string, unknown> {
  try {
    if (typeof GameUI !== 'undefined' && GameUI && typeof GameUI.CustomUIConfig === 'function') {
      return GameUI.CustomUIConfig();
    }
  } catch {
    // fallback below
  }
  try {
    const top = topPanelOf(rootPanel);
    if (top) {
      if (!top.__SynclockStore || typeof top.__SynclockStore !== 'object') {
        top.__SynclockStore = {};
      }
      return top.__SynclockStore as Record<string, unknown>;
    }
  } catch {
    // fallback below
  }
  const g = globalThis as Record<string, unknown>;
  if (!g.__SynclockStore || typeof g.__SynclockStore !== 'object') {
    g.__SynclockStore = {};
  }
  return g.__SynclockStore as Record<string, unknown>;
}

export function bootstrapSynclock(): {
  bridge: SynclockBridge;
  convar: SoundGenDispatcher;
  roster: SynclockRosterWatcher;
  ui: SynclockEscapeUi;
  cleanup: () => void;
} {
  const rootPanel = $.GetContextPanel();
  const store = getRuntimeStore(rootPanel);
  const prev = store[RUNTIME_STORE_KEY] as StoredInstance | undefined;
  if (prev && typeof prev.cleanup === 'function') {
    try {
      prev.cleanup();
    } catch {
      // ignore teardown errors from prior generation
    }
  }

  const generation = (prev?.generation ?? 0) + 1;
  const convar = new SoundGenDispatcher();
  const bridge = new SynclockBridge();
  const roster = new SynclockRosterWatcher({
    rootPanel,
    onReport: (cmd) => {
      bridge.sendCommand(cmd);
    },
  });
  const ui = new SynclockEscapeUi({
    rootPanel,
    bridge,
    convar,
  });

  let wasConnected = false;
  let forcedRosterDuringConnect = false;
  let lastInMatch = false;
  let lastMatchId: string | null = null;
  const matchRescanTimers: Array<ReturnType<typeof $.Schedule>> = [];

  const clearMatchRescanTimers = (): void => {
    while (matchRescanTimers.length > 0) {
      const handle = matchRescanTimers.pop();
      if (handle !== undefined) {
        try {
          $.CancelScheduled(handle);
        } catch {
          // ignore
        }
      }
    }
  };

  const triggerMatchRosterRescan = (): void => {
    clearMatchRescanTimers();
    roster.scanNow(true);
    for (const delay of [2.0, 5.0]) {
      try {
        matchRescanTimers.push(
          $.Schedule(delay, () => {
            roster.scanNow(true);
          }),
        );
      } catch {
        // ignore outside Panorama
      }
    }
  };

  const unsubSound = bridge.onSoundGen((gen) => {
    convar.sync(gen);
  });
  const unsubState = bridge.onState((snap) => {
    let resolvedFallback = false;
    if (snap.heroIdMap) {
      resolvedFallback = roster.setHeroIdMap(snap.heroIdMap);
    }
    const inMatch = snap.matchState.inMatch;
    const matchId = snap.matchState.matchId;
    const enteredMatch = inMatch && (!lastInMatch || (matchId !== null && matchId !== lastMatchId));
    lastInMatch = inMatch;
    lastMatchId = matchId;
    if (enteredMatch) {
      if (!wasConnected && snap.connected) {
        forcedRosterDuringConnect = true;
      }
      triggerMatchRosterRescan();
    } else {
      if (!inMatch) {
        clearMatchRescanTimers();
      }
      if (resolvedFallback) {
        roster.scanNow(false);
      }
    }
  });
  const unsubStatus = bridge.onStatus((status) => {
    if (status.connected && !wasConnected) {
      wasConnected = true;
      if (forcedRosterDuringConnect) {
        forcedRosterDuringConnect = false;
      } else {
        roster.scanNow(true);
      }
    } else if (!status.connected) {
      wasConnected = false;
      forcedRosterDuringConnect = false;
    }
  });

  bridge.start(topPanelOf(rootPanel) ?? rootPanel);
  roster.start();
  ui.start();
  try {
    $.Msg(`[Synclock] booted gen=${generation} bridge=${bridge.getStatus().bridgeUrl} port=${bridge.getStatus().port}`);
  } catch {
    // ignore in non-Panorama test env
  }

  const cleanup = (): void => {
    clearMatchRescanTimers();
    unsubSound();
    unsubState();
    unsubStatus();
    ui.stop();
    roster.stop();
    bridge.stop();
  };

  store[RUNTIME_STORE_KEY] = { generation, cleanup } satisfies StoredInstance;
  return { bridge, convar, roster, ui, cleanup };
}

if (typeof $ !== 'undefined' && typeof $.GetContextPanel === 'function') {
  bootstrapSynclock();
}
