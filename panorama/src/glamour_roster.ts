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
  fastPollIntervalSeconds?: number;
  onReport: (cmd: Extract<AgentCommand, { cmd: 'report_roster' }>) => void;
}

const DEFAULT_POLL_INTERVAL_S = 1.5;
const DEFAULT_FAST_POLL_INTERVAL_S = 0.25;

const ROSTER_TRIGGER_GLOBAL_CLASSES: ReadonlySet<string> = new Set([
  'ShowEscapeMenu',
  'InHideout',
  'connectedToHideout',
  'GameStateWaitingForPlayersToJoin',
  'GameStateHeroSelection',
  'GameStateMatchIntro',
  'GameStatePreGameWait',
  'GameStateGameInProgress',
  'GameStatePostGame',
  'gScoreboardOpen',
]);

function isPanelValid(p: PanoramaPanel | null | undefined): p is PanoramaPanel {
  return !!(p && (!p.IsValid || p.IsValid()));
}

function isPanelVisible(p: PanoramaPanel | null | undefined): boolean {
  if (!isPanelValid(p)) return false;
  try {
    if (p.visible === false) return false;
    const vis = typeof p.style?.visibility === 'string' ? p.style.visibility.trim().toLowerCase() : '';
    if (vis === 'collapse' || vis === 'hidden') return false;
  } catch {
    return false;
  }
  return true;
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

  const teamPanels = findByType(topBar, 'CitadelHudTopBarTeam').filter((t) => isPanelVisible(t));
  let localTeamIndex = -1;
  const teamPlayerLists: PanoramaPanel[][] = [];

  for (let t = 0; t < teamPanels.length; t++) {
    const pList = findByType(teamPanels[t], 'CitadelHudTopBarPlayer').filter((p) => isPanelVisible(p));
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

export class GlamourRosterWatcher {
  private readonly api: PanoramaDollar;
  private readonly rootPanel: PanoramaPanel | null;
  private readonly pollIntervalSeconds: number;
  private readonly fastPollIntervalSeconds: number;
  private readonly onReport: (cmd: Extract<AgentCommand, { cmd: 'report_roster' }>) => void;

  private dynamicHeroIdMap: Record<string, string> | null = null;
  private lastSig: string | null = null;
  private lastRoster: RosterSnapshot = { localHeroSlug: null, players: [] };
  private hasReportedNonEmpty = false;
  private inMatch = false;
  private pollTimer: PanoramaScheduleHandle | number | null = null;
  private globalClassHandle: number | null = null;
  private running = false;

  constructor(options: RosterWatcherOptions) {
    this.api = options.api ?? $;
    this.rootPanel = options.rootPanel ?? this.safeContextPanel();
    this.pollIntervalSeconds = options.pollIntervalSeconds ?? DEFAULT_POLL_INTERVAL_S;
    this.fastPollIntervalSeconds =
      options.fastPollIntervalSeconds ?? Math.min(DEFAULT_FAST_POLL_INTERVAL_S, this.pollIntervalSeconds);
    this.onReport = options.onReport;
  }

  start(): void {
    if (this.running) return;
    this.running = true;

    try {
      const handle = this.api.RegisterForUnhandledEvent('GlobalClassChanged', (className: unknown) => {
        if (!this.running) return;
        const name = String(className ?? '');
        if (ROSTER_TRIGGER_GLOBAL_CLASSES.has(name)) {
          this.scanNow(false);
        }
      });
      if (typeof handle === 'number') {
        this.globalClassHandle = handle;
      }
    } catch {
      // tolerate environments without GlobalClassChanged
    }

    this.scanNow(false);
    this.scheduleNextPoll();
  }

  setInMatch(inMatch: boolean): void {
    const prev = this.inMatch;
    this.inMatch = inMatch;
    if (!this.running) return;
    if (inMatch && !prev) {
      const hudRoot = findHudRootWithTopBar(this.rootPanel);
      const snap = readTopBarRoster(hudRoot, this.dynamicHeroIdMap);
      if (snap.localHeroSlug === null) {
        this.lastRoster = snap;
        this.cancelPollTimer();
        this.scheduleNextPoll();
      }
    }
  }

  stop(): void {
    this.running = false;
    if (this.globalClassHandle !== null) {
      try {
        this.api.UnregisterForUnhandledEvent?.('GlobalClassChanged', this.globalClassHandle);
      } catch {
        // ignore
      }
      this.globalClassHandle = null;
    }
    if (this.pollTimer !== null) {
      try {
        this.api.CancelScheduled(this.pollTimer);
      } catch {
        // ignore
      }
      this.pollTimer = null;
    }
  }

  setHeroIdMap(map: Record<string, string> | null | undefined): boolean {
    const next = map && Object.keys(map).length > 0 ? map : null;
    this.dynamicHeroIdMap = next;
    if (!next) return false;
    return (
      (this.lastRoster.localHeroSlug !== null && /^hero_\d+$/.test(this.lastRoster.localHeroSlug)) ||
      this.lastRoster.players.some((p) => /^hero_\d+$/.test(p.heroSlug))
    );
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
    // Never spam an empty roster before TopBar has ever populated with players.
    if (snap.players.length === 0 && !this.hasReportedNonEmpty) {
      this.lastSig = sig;
      return false;
    }

    if (snap.players.length > 0) {
      this.hasReportedNonEmpty = true;
    }
    this.lastSig = sig;
    this.onReport({
      cmd: 'report_roster',
      localHeroSlug: snap.localHeroSlug,
      players: snap.players,
    });
    return true;
  }

  private cancelPollTimer(): void {
    if (this.pollTimer !== null) {
      try {
        this.api.CancelScheduled(this.pollTimer);
      } catch {
        // ignore
      }
      this.pollTimer = null;
    }
  }

  private scheduleNextPoll(): void {
    if (!this.running) return;
    const interval =
      this.inMatch && this.lastRoster.localHeroSlug === null
        ? this.fastPollIntervalSeconds
        : this.pollIntervalSeconds;
    this.pollTimer = this.api.Schedule(interval, () => {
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
