import { describe, expect, it } from 'vitest';
import {
  SynclockRosterWatcher,
  readTopBarRoster,
  rosterSignature,
} from '../src/synclock_roster';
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

  it('prefers live heroIdMap overrides from synclock-agent over static fallback', () => {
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
    const watcher = new SynclockRosterWatcher({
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
  });
});
