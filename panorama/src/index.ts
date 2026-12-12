// Glamour Panorama runtime entry point.
// Bootstraps inside an unconflicted HudCore panel (hud_personal_best.vxml_c) with a
// single-instance lifecycle guard so hot reloads never leak timers or duplicate Escape buttons.

import { SoundGenDispatcher } from './convar';
import type { PanoramaPanel } from './panorama';
import { GlamourBridge } from './glamour_bridge';
import { GlamourRosterWatcher } from './glamour_roster';
import { GlamourEscapeUi } from './glamour_ui';

const RUNTIME_STORE_KEY = 'GlamourPanoramaRuntime';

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
      if (!top.__GlamourStore || typeof top.__GlamourStore !== 'object') {
        top.__GlamourStore = {};
      }
      return top.__GlamourStore as Record<string, unknown>;
    }
  } catch {
    // fallback below
  }
  const g = globalThis as Record<string, unknown>;
  if (!g.__GlamourStore || typeof g.__GlamourStore !== 'object') {
    g.__GlamourStore = {};
  }
  return g.__GlamourStore as Record<string, unknown>;
}

export function bootstrapGlamour(): {
  bridge: GlamourBridge;
  convar: SoundGenDispatcher;
  roster: GlamourRosterWatcher;
  ui: GlamourEscapeUi;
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
  const bridge = new GlamourBridge();
  let waitingForMap = false;
  const roster = new GlamourRosterWatcher({
    rootPanel,
    onReport: (cmd) => {
      if (!waitingForMap) bridge.sendCommand(cmd);
    },
  });
  const ui = new GlamourEscapeUi({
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
    for (const delay of [0.3, 0.8, 2.0, 5.0]) {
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
    // The lobby opens before the hideout TopBar is replaced. Start forced
    // scans on the match map, including when its roster matches the last one.
    const map = snap.matchState.currentMap;
    waitingForMap = snap.matchState.inMatch && (map === 'dl_hideout' || map === '<empty>');
    const inMatch = snap.matchState.inMatch && !waitingForMap;
    const matchId = snap.matchState.matchId;
    const enteredMatch = inMatch && (!lastInMatch || (matchId !== null && matchId !== lastMatchId));
    lastInMatch = inMatch;
    lastMatchId = matchId;
    roster.setInMatch(inMatch);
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
    $.Msg(`[Glamour] booted gen=${generation} bridge=${bridge.getStatus().bridgeUrl} port=${bridge.getStatus().port}`);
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
  bootstrapGlamour();
}
