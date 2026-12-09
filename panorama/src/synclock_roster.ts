// Reads the live match roster from Deadlock's Panorama TopBar using verified DOM selectors:
// #TopBar -> CitadelHudTopBarTeam -> CitadelHudTopBarPlayer (.LocalPlayer, #HeroBadge.heroid, .PlayerName).

import { resolveHeroSlug } from './heroes';
import type { PanoramaDollar, PanoramaPanel, PanoramaScheduleHandle } from './panorama';
import type { AgentCommand, RosterPlayerReport, RosterTeam } from './protocol';

export interface RosterSnapshot {
  localHeroSlug: string | null;
  players: RosterPlayerReport[];
}

export interface RosterWatcherOptions {
  api?: PanoramaDollar;
  rootPanel?: PanoramaPanel | null;
  pollIntervalSeconds?: number;
  onReport: (cmd: Extract<AgentCommand, { cmd: 'report_roster' }>) => void;
}

const DEFAULT_POLL_INTERVAL_S = 1.5;

function isPanelValid(p: PanoramaPanel | null | undefined): p is PanoramaPanel {
  return !!(p && (!p.IsValid || p.IsValid()));
}

function hasClass(p: PanoramaPanel | null | undefined, cls: string): boolean {
  try {
    return isPanelValid(p) && p.BHasClass(cls);
  } catch {
    return false;
  }
}

function textOf(p: PanoramaPanel | null | undefined): string {
  try {
    return isPanelValid(p) && typeof p.text === 'string'
      ? p.text.replace(/\s+/g, ' ').trim()
      : '';
  } catch {
    return '';
  }
}

function findChild(p: PanoramaPanel | null | undefined, id: string): PanoramaPanel | null {
  try {
    const found = isPanelValid(p) ? p.FindChildTraverse(id) : null;
    return isPanelValid(found) ? found : null;
  } catch {
    return null;
  }
}

function childrenOf(p: PanoramaPanel | null | undefined): PanoramaPanel[] {
  const out: PanoramaPanel[] = [];
  if (!isPanelValid(p)) return out;
  let count = 0;
  try {
    count = p.GetChildCount();
  } catch {
    return out;
  }
  for (let i = 0; i < count; i++) {
    try {
      const child = p.GetChild(i);
      if (isPanelValid(child)) out.push(child);
    } catch {
      // skip invalid child
    }
  }
  return out;
}

function findByType(
  root: PanoramaPanel | null | undefined,
  panelType: string,
  out: PanoramaPanel[] = [],
  depth = 0,
): PanoramaPanel[] {
  if (!isPanelValid(root) || depth > 12) return out;
  if (root.paneltype === panelType) {
    out.push(root);
    return out;
  }
  const kids = childrenOf(root);
  for (let i = 0; i < kids.length; i++) {
    findByType(kids[i], panelType, out, depth + 1);
  }
  return out;
}

function findByClass(p: PanoramaPanel | null | undefined, cls: string): PanoramaPanel[] {
  if (!isPanelValid(p)) return [];
  try {
    if (p.FindChildrenWithClassTraverse) {
      return p.FindChildrenWithClassTraverse(cls) || [];
    }
  } catch {
    // fall through to manual walk
  }
  const out: PanoramaPanel[] = [];
  const walk = (node: PanoramaPanel, depth: number): void => {
    if (depth > 10) return;
    if (hasClass(node, cls)) out.push(node);
    const kids = childrenOf(node);
    for (let i = 0; i < kids.length; i++) walk(kids[i], depth + 1);
  };
  walk(p, 0);
  return out;
}

export function findHudRootWithTopBar(startPanel: PanoramaPanel | null | undefined): PanoramaPanel | null {
  let cur: PanoramaPanel | null = startPanel ?? null;
  let last: PanoramaPanel | null = cur;
  let guard = 0;
  while (isPanelValid(cur) && guard++ < 40) {
    last = cur;
    if (findChild(cur, 'TopBar')) return cur;
    try {
      const parent = cur.GetParent();
      if (!isPanelValid(parent)) break;
      cur = parent;
    } catch {
      break;
    }
  }
  return last;
}

function readHeroIdFromPlayer(player: PanoramaPanel): number | null {
  const badge = findChild(player, 'HeroBadge');
  if (!badge) return null;
  try {
    const id = badge.heroid;
    return typeof id === 'number' && Number.isInteger(id) && id > 0 ? id : null;
  } catch {
    return null;
  }
}

function readPlayerName(player: PanoramaPanel): string {
  const byCls = findByClass(player, 'PlayerName')[0];
  const txt = textOf(byCls);
  if (txt) return txt;
  return textOf(findChild(player, 'PlayerName'));
}

function readHeroNameFallback(player: PanoramaPanel): string {
  const byCls = findByClass(player, 'HeroName')[0];
  const txt = textOf(byCls);
  if (txt) return txt;
  return textOf(findChild(player, 'HeroName'));
}

/**
 * Reads all players currently rendered in #TopBar -> CitadelHudTopBarTeam -> CitadelHudTopBarPlayer.
 */
export function readTopBarRoster(
  hudRoot: PanoramaPanel | null | undefined,
  dynamicHeroIdMap?: Record<string, string> | null,
): RosterSnapshot {
  if (!isPanelValid(hudRoot)) return { localHeroSlug: null, players: [] };
  const topBar = hudRoot.id === 'TopBar' ? hudRoot : findChild(hudRoot, 'TopBar');
  if (!isPanelValid(topBar)) return { localHeroSlug: null, players: [] };

  const teamPanels = findByType(topBar, 'CitadelHudTopBarTeam');
  let localTeamIndex = -1;
  const teamPlayerLists: PanoramaPanel[][] = [];

  for (let t = 0; t < teamPanels.length; t++) {
    const pList = findByType(teamPanels[t], 'CitadelHudTopBarPlayer');
    teamPlayerLists.push(pList);
    if (localTeamIndex < 0 && pList.some((p) => hasClass(p, 'LocalPlayer'))) {
      localTeamIndex = t;
    }
  }

  let localHeroSlug: string | null = null;
  const players: RosterPlayerReport[] = [];

  for (let t = 0; t < teamPlayerLists.length; t++) {
    const team: RosterTeam =
      localTeamIndex >= 0 ? (t === localTeamIndex ? 'ally' : 'enemy') : t === 0 ? 'ally' : 'enemy';

    for (const playerPanel of teamPlayerLists[t]) {
      const heroId = readHeroIdFromPlayer(playerPanel);
      const heroNameText = readHeroNameFallback(playerPanel);
      const heroSlug = resolveHeroSlug(heroId, heroNameText, dynamicHeroIdMap);
      if (!heroSlug) continue;

      const isLocal = hasClass(playerPanel, 'LocalPlayer');
      const playerName = readPlayerName(playerPanel);
      const entry: RosterPlayerReport = {
        heroSlug,
        playerName,
        isLocal,
        team,
      };
      if (heroId !== null) entry.heroId = heroId;
      players.push(entry);

      if (isLocal) {
        localHeroSlug = heroSlug;
      }
    }
  }

  return { localHeroSlug, players };
}

/** Deterministic signature used to avoid redundant report_roster messages. */
export function rosterSignature(snapshot: RosterSnapshot): string {
  const rows = snapshot.players
    .map((p) => `${p.team}:${p.isLocal ? '1' : '0'}:${p.heroSlug}:${p.playerName}`)
    .sort();
  return `${snapshot.localHeroSlug ?? ''}|${rows.join(',')}`;
}

export class SynclockRosterWatcher {
  private readonly api: PanoramaDollar;
  private readonly rootPanel: PanoramaPanel | null;
  private readonly pollIntervalSeconds: number;
  private readonly onReport: (cmd: Extract<AgentCommand, { cmd: 'report_roster' }>) => void;

  private dynamicHeroIdMap: Record<string, string> | null = null;
  private lastSig: string | null = null;
  private lastRoster: RosterSnapshot = { localHeroSlug: null, players: [] };
  private pollTimer: PanoramaScheduleHandle | number | null = null;
  private running = false;

  constructor(options: RosterWatcherOptions) {
    this.api = options.api ?? $;
    this.rootPanel = options.rootPanel ?? this.safeContextPanel();
    this.pollIntervalSeconds = options.pollIntervalSeconds ?? DEFAULT_POLL_INTERVAL_S;
    this.onReport = options.onReport;
  }

  start(): void {
    if (this.running) return;
    this.running = true;

    try {
      this.api.RegisterForUnhandledEvent('GlobalClassChanged', (className: unknown) => {
        if (!this.running) return;
        const name = String(className ?? '');
        if (
          name === 'ShowEscapeMenu' ||
          name === 'InHideout' ||
          name === 'connectedToHideout' ||
          name === 'GameStatePostGame' ||
          name === 'gScoreboardOpen'
        ) {
          this.scanNow(false);
        }
      });
    } catch {
      // tolerate environments without GlobalClassChanged
    }

    this.scanNow(false);
    this.scheduleNextPoll();
  }

  stop(): void {
    this.running = false;
    if (this.pollTimer !== null) {
      try {
        this.api.CancelScheduled(this.pollTimer);
      } catch {
        // ignore
      }
      this.pollTimer = null;
    }
  }

  setHeroIdMap(map: Record<string, string> | null | undefined): void {
    this.dynamicHeroIdMap = map && Object.keys(map).length > 0 ? map : null;
  }

  getLastRoster(): RosterSnapshot {
    return this.lastRoster;
  }

  scanNow(forceReport = false): boolean {
    const hudRoot = findHudRootWithTopBar(this.rootPanel);
    const snap = readTopBarRoster(hudRoot, this.dynamicHeroIdMap);
    const sig = rosterSignature(snap);

    const changed = this.lastSig !== sig;
    this.lastRoster = snap;

    if (!forceReport && !changed) {
      return false;
    }
    // Skip emitting an initial empty roster before entering a match.
    if (!forceReport && this.lastSig === null && snap.players.length === 0) {
      this.lastSig = sig;
      return false;
    }

    this.lastSig = sig;
    this.onReport({
      cmd: 'report_roster',
      localHeroSlug: snap.localHeroSlug,
      players: snap.players,
    });
    return true;
  }

  private scheduleNextPoll(): void {
    if (!this.running) return;
    this.pollTimer = this.api.Schedule(this.pollIntervalSeconds, () => {
      this.pollTimer = null;
      if (!this.running) return;
      this.scanNow(false);
      this.scheduleNextPoll();
    });
  }

  private safeContextPanel(): PanoramaPanel | null {
    try {
      return this.api.GetContextPanel();
    } catch {
      return null;
    }
  }
}
