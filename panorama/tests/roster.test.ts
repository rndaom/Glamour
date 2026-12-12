import { describe, expect, it } from 'vitest';
import { portraitImageForHero } from '../src/heroes';
import {
  GlamourRosterWatcher,
  readTopBarRoster,
  rosterSignature,
} from '../src/glamour_roster';
import { MockPanel, createMockPanoramaEnv } from './mock_panorama';

function addTopBarPlayer(
  team: MockPanel,
  opts: { heroId?: number; heroName?: string; playerName: string; isLocal?: boolean },
): MockPanel {
  const player = team.appendChild(new MockPanel('CitadelHudTopBarPlayer'));
  if (opts.isLocal) player.AddClass('LocalPlayer');

  const badge = player.appendChild(new MockPanel('CitadelHeroImage', 'HeroBadge'));
  if (opts.heroId !== undefined) badge.heroid = opts.heroId;

  const pName = player.appendChild(new MockPanel('Label'));
  pName.AddClass('PlayerName');
  pName.text = opts.playerName;

  if (opts.heroName) {
    const hName = player.appendChild(new MockPanel('Label'));
    hName.AddClass('HeroName');
    hName.text = opts.heroName;
  }
  return player;
}

describe('roster reader and diffing', () => {
  it('reads CitadelHudTopBarTeam and CitadelHudTopBarPlayer selectors cleanly', () => {
    const env = createMockPanoramaEnv();
    const teamA = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));
    const teamB = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));

    addTopBarPlayer(teamA, { heroId: 6, playerName: 'LocalPlayerOne', isLocal: true });
    addTopBarPlayer(teamA, { heroId: 16, playerName: 'AllyCalico' });
    addTopBarPlayer(teamB, { heroId: 1, playerName: 'EnemyInfernus' });
    addTopBarPlayer(teamB, { heroName: 'Lady Geist', playerName: 'FallbackHeroName' });

    const roster = readTopBarRoster(env.hudRoot);
    expect(roster.localHeroSlug).toBe('atlas');
    expect(roster.players).toEqual([
      { heroSlug: 'atlas', heroId: 6, playerName: 'LocalPlayerOne', isLocal: true, team: 'ally' },
      { heroSlug: 'nano', heroId: 16, playerName: 'AllyCalico', isLocal: false, team: 'ally' },
      { heroSlug: 'inferno', heroId: 1, playerName: 'EnemyInfernus', isLocal: false, team: 'enemy' },
      { heroSlug: 'ghost', playerName: 'FallbackHeroName', isLocal: false, team: 'enemy' },
    ]);
  });

  it('prefers live heroIdMap overrides from glamour-agent over static fallback', () => {
    const env = createMockPanoramaEnv();
    const team = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));
    addTopBarPlayer(team, { heroId: 999, playerName: 'NewHeroTester', isLocal: true });

    const fallbackRoster = readTopBarRoster(env.hudRoot);
    expect(fallbackRoster.localHeroSlug).toBe('hero_999');

    const dynamicRoster = readTopBarRoster(env.hudRoot, { '999': 'hero_newblade' });
    expect(dynamicRoster.localHeroSlug).toBe('newblade');
  });

  it('reports only when the roster changes and re-reports on forced resync', () => {
    const env = createMockPanoramaEnv();
    const reports: Array<unknown> = [];
    const watcher = new GlamourRosterWatcher({
      api: env.api,
      rootPanel: env.contextPanel,
      onReport: (cmd) => reports.push(cmd),
    });

    // Empty TopBar on initial startup should not emit spam.
    watcher.start();
    expect(reports).toHaveLength(0);

    // Populate TopBar -> scan detects change and emits report_roster once.
    const team = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));
    addTopBarPlayer(team, { heroId: 6, playerName: 'PlayerA', isLocal: true });
    expect(watcher.scanNow()).toBe(true);
    expect(reports).toHaveLength(1);

    // Unchanged roster -> suppressed.
    expect(watcher.scanNow()).toBe(false);
    expect(reports).toHaveLength(1);

    // Adding a second player changes signature -> reported immediately.
    const sigBefore = rosterSignature(watcher.getLastRoster());
    addTopBarPlayer(team, { heroId: 13, playerName: 'PlayerB' });
    expect(watcher.scanNow()).toBe(true);
    expect(reports).toHaveLength(2);
    expect(rosterSignature(watcher.getLastRoster())).not.toBe(sigBefore);

    // Forced report (e.g., on bridge reconnect) always sends current roster.
    expect(watcher.scanNow(true)).toBe(true);
    expect(reports).toHaveLength(3);

    watcher.stop();
    expect(env.unhandledHandlerCount('GlobalClassChanged')).toBe(0);
  });

  it('skips hidden/collapsed TopBar slots, suppresses empty forced roster before TopBar populates, and falls back to generic portrait for unknown hero slugs', () => {
    const env = createMockPanoramaEnv();
    const reports: Array<unknown> = [];
    const watcher = new GlamourRosterWatcher({
      api: env.api,
      rootPanel: env.contextPanel,
      onReport: (cmd) => reports.push(cmd),
    });

    watcher.start();
    // Forced scan while TopBar has zero visible players must NOT spam empty report_roster.
    expect(watcher.scanNow(true)).toBe(false);
    expect(reports).toHaveLength(0);

    const team = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));
    addTopBarPlayer(team, { heroId: 6, playerName: 'VisibleAbrams', isLocal: true });
    const hiddenByFlag = addTopBarPlayer(team, { heroId: 16, playerName: 'HiddenSlot' });
    hiddenByFlag.visible = false;
    const collapsedSlot = addTopBarPlayer(team, { heroId: 1, playerName: 'CollapsedSlot' });
    collapsedSlot.style.visibility = 'collapse';
    addTopBarPlayer(team, { heroId: 13, playerName: '' });

    const roster = readTopBarRoster(env.hudRoot);
    expect(roster.players).toEqual([
      { heroSlug: 'atlas', heroId: 6, playerName: 'VisibleAbrams', isLocal: true, team: 'ally' },
      { heroSlug: 'haze', heroId: 13, playerName: '', isLocal: false, team: 'ally' },
    ]);

    expect(portraitImageForHero('hero_999')).toBe(
      's2r://panorama/images/heroes/generic_vertical_psd.vtex',
    );
    expect(portraitImageForHero('future_unmapped_hero')).toBe(
      's2r://panorama/images/heroes/generic_vertical_psd.vtex',
    );
    expect(portraitImageForHero('atlas')).toBe('s2r://panorama/images/heroes/bull_card_psd.vtex');
    expect(portraitImageForHero('nano')).toBe('s2r://panorama/images/heroes/nano_card_psd.vtex');

    watcher.stop();
  });

  it('scans on GameState changes and fast-polls until the local hero appears', () => {
    const env = createMockPanoramaEnv();
    const reports: Array<unknown> = [];
    const watcher = new GlamourRosterWatcher({
      api: env.api,
      rootPanel: env.contextPanel,
      pollIntervalSeconds: 1.5,
      fastPollIntervalSeconds: 0.25,
      onReport: (cmd) => reports.push(cmd),
    });

    watcher.start();
    // Idle in Hideout: uses standard 1.5s poll interval.
    const idleTimer = env.scheduled.find((j) => !j.cancelled);
    expect(idleTimer?.delay).toBe(1.5);

    // Entering match with empty TopBar switches immediately to 0.25s fast-poll.
    watcher.setInMatch(true);
    const activeFastTimers = env.scheduled.filter((j) => !j.cancelled);
    expect(activeFastTimers).toHaveLength(1);
    expect(activeFastTimers[0]?.delay).toBe(0.25);

    const team = env.topBar.appendChild(new MockPanel('CitadelHudTopBarTeam'));
    addTopBarPlayer(team, { heroId: 1, playerName: 'Teammate' });
    env.flushScheduled();
    expect(env.scheduled.find((j) => !j.cancelled)?.delay).toBe(0.25);
    reports.length = 0;

    // Populate the local slot and emit each Deadlock client.dll GameState* global class.
    addTopBarPlayer(team, { heroId: 6, playerName: 'FastPlayer', isLocal: true });
    env.emitGlobalClass('GameStateWaitingForPlayersToJoin');
    expect(reports).toHaveLength(1);

    addTopBarPlayer(team, { heroId: 16, playerName: 'AllyTwo' });
    env.emitGlobalClass('GameStateHeroSelection');
    expect(reports).toHaveLength(2);

    addTopBarPlayer(team, { heroId: 13, playerName: 'AllyThree' });
    env.emitGlobalClass('GameStateMatchIntro');
    expect(reports).toHaveLength(3);

    // Once TopBar has the local hero, the next poll returns to the standard interval.
    env.flushScheduled();
    const relaxedTimer = env.scheduled.find((j) => !j.cancelled);
    expect(relaxedTimer?.delay).toBe(1.5);

    // Match ends -> TopBar clears while in Hideout -> entering Match 2 with stale lastRoster
    // rescans immediately and switches straight back to 0.25s fast-poll.
    watcher.setInMatch(false);
    team.children.length = 0;
    watcher.setInMatch(true);
    const match2FastTimers = env.scheduled.filter((j) => !j.cancelled);
    expect(match2FastTimers).toHaveLength(1);
    expect(match2FastTimers[0]?.delay).toBe(0.25);

    watcher.stop();
  });
});
