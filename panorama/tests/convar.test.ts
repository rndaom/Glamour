import { describe, expect, it } from 'vitest';
import { SoundGenDispatcher, formatSoundGenCommand } from '../src/convar';

describe('SoundGenDispatcher ConVar generation control', () => {
  it('formats and clamps citadel_fake_number_of_games_played to 0..3', () => {
    expect(formatSoundGenCommand(0)).toBe('citadel_fake_number_of_games_played 0');
    expect(formatSoundGenCommand(2)).toBe('citadel_fake_number_of_games_played 2');
    expect(formatSoundGenCommand(9)).toBe('citadel_fake_number_of_games_played 3');
    expect(formatSoundGenCommand(-4)).toBe('citadel_fake_number_of_games_played 0');
  });

  it('deduplicates generation updates and dispatches CitadelConCommand on changes', () => {
    const calls: Array<[string, unknown[]]> = [];
    const dispatcher = new SoundGenDispatcher((ev, ...args) => calls.push([ev, args]));

    // Initial gen 0 matches Deadlock default -> no spam.
    expect(dispatcher.sync(0)).toBe(false);
    expect(calls).toHaveLength(0);

    // Bump 0 -> 1 dispatches immediately.
    expect(dispatcher.sync(1)).toBe(true);
    expect(calls).toEqual([['CitadelConCommand', ['citadel_fake_number_of_games_played 1']]]);

    // Same gen 1 -> deduplicated.
    expect(dispatcher.sync(1)).toBe(false);
    expect(calls).toHaveLength(1);

    // Bump 1 -> 2 -> 0 dispatches each transition.
    expect(dispatcher.sync(2)).toBe(true);
    expect(dispatcher.sync(0)).toBe(true);
    expect(calls).toEqual([
      ['CitadelConCommand', ['citadel_fake_number_of_games_played 1']],
      ['CitadelConCommand', ['citadel_fake_number_of_games_played 2']],
      ['CitadelConCommand', ['citadel_fake_number_of_games_played 0']],
    ]);

    // Force dispatches even when generation is unchanged.
    expect(dispatcher.sync(0, { force: true })).toBe(true);
    expect(calls).toHaveLength(4);
  });

  it('dispatches disconnect for Reconnect to Load', () => {
    const calls: Array<[string, unknown[]]> = [];
    const dispatcher = new SoundGenDispatcher((ev, ...args) => calls.push([ev, args]));
    expect(dispatcher.triggerDisconnect()).toBe(true);
    expect(calls).toEqual([['CitadelConCommand', ['disconnect']]]);
  });
});
