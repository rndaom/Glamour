import { describe, expect, it } from 'vitest';
import { SoundGenDispatcher, formatSoundGenCommand } from '../src/convar';

describe('SoundGenDispatcher ConVar generation control', () => {
  it('formats and clamps citadel_fake_number_of_games_played to 0..3', () => {
    expect(formatSoundGenCommand(0)).toBe('citadel_fake_number_of_games_played 0');
    expect(formatSoundGenCommand(2)).toBe('citadel_fake_number_of_games_played 2');
    expect(formatSoundGenCommand(9)).toBe('citadel_fake_number_of_games_played 3');
    expect(formatSoundGenCommand(-4)).toBe('citadel_fake_number_of_games_played 0');
  });

  it('dispatches initial gen 0 on fresh HUD load, deduplicates unchanged updates, and retries after dispatch errors', () => {
    const calls: Array<[string, unknown[]]> = [];
    let failNext = true;
    const dispatcher = new SoundGenDispatcher((ev, ...args) => {
      if (failNext) {
        failNext = false;
        throw new Error('transient boot error');
      }
      calls.push([ev, args]);
    });

    // Transient boot dispatch failure must NOT cache lastAppliedGen=0.
    expect(dispatcher.sync(0)).toBe(false);
    expect(dispatcher.currentGeneration()).toBeNull();
    expect(calls).toHaveLength(0);

    // Retry gen 0 dispatches cleanly (prevents stale r3 desync on map reload after 3->0 wrap).
    expect(dispatcher.sync(0)).toBe(true);
    expect(dispatcher.currentGeneration()).toBe(0);
    expect(calls).toEqual([['CitadelConCommand', ['citadel_fake_number_of_games_played 0']]]);

    // Same gen 0 -> deduplicated.
    expect(dispatcher.sync(0)).toBe(false);
    expect(calls).toHaveLength(1);

    // Bump 0 -> 1 dispatches immediately.
    expect(dispatcher.sync(1)).toBe(true);
    expect(calls).toEqual([
      ['CitadelConCommand', ['citadel_fake_number_of_games_played 0']],
      ['CitadelConCommand', ['citadel_fake_number_of_games_played 1']],
    ]);

    // Same gen 1 -> deduplicated.
    expect(dispatcher.sync(1)).toBe(false);
    expect(calls).toHaveLength(2);

    // Bump 1 -> 2 -> 0 dispatches each transition.
    expect(dispatcher.sync(2)).toBe(true);
    expect(dispatcher.sync(0)).toBe(true);
    expect(calls).toEqual([
      ['CitadelConCommand', ['citadel_fake_number_of_games_played 0']],
      ['CitadelConCommand', ['citadel_fake_number_of_games_played 1']],
      ['CitadelConCommand', ['citadel_fake_number_of_games_played 2']],
      ['CitadelConCommand', ['citadel_fake_number_of_games_played 0']],
    ]);

    // Force dispatches even when generation is unchanged.
    expect(dispatcher.sync(0, { force: true })).toBe(true);
    expect(calls).toHaveLength(5);
  });

  it('dispatches disconnect for Reconnect to Load', () => {
    const calls: Array<[string, unknown[]]> = [];
    const dispatcher = new SoundGenDispatcher((ev, ...args) => calls.push([ev, args]));
    expect(dispatcher.triggerDisconnect()).toBe(true);
    expect(calls).toEqual([['CitadelConCommand', ['disconnect']]]);
  });
});
