// Safe Deadlock Panorama ConVar & engine command dispatcher.
// Drives citadel_fake_number_of_games_played for live mid-match SFX generation switching
// and disconnect for optional Reconnect-to-Load recovery.

import { SOUND_GEN_CONVAR, SOUND_GEN_MAX, SOUND_GEN_MIN } from './protocol';

export type PanoramaDispatcher = (eventName: string, ...args: unknown[]) => void;

function defaultDispatch(eventName: string, ...args: unknown[]): void {
  if (typeof $ !== 'undefined' && typeof $.DispatchEvent === 'function') {
    $.DispatchEvent(eventName, ...args);
  }
}

export function formatSoundGenCommand(generation: number): string {
  const clamped = Math.max(SOUND_GEN_MIN, Math.min(SOUND_GEN_MAX, Math.round(generation)));
  return `${SOUND_GEN_CONVAR} ${clamped}`;
}

export class SoundGenDispatcher {
  private readonly dispatch: PanoramaDispatcher;
  private lastAppliedGen: number | null = null;

  constructor(dispatch: PanoramaDispatcher = defaultDispatch) {
    this.dispatch = dispatch;
  }

  /**
   * Synchronizes Deadlock's ConVar to match synclock-agent's active sound generation.
   * Returns true if a CitadelConCommand was dispatched.
   */
  sync(generation: number, options?: { force?: boolean }): boolean {
    if (typeof generation !== 'number' || !Number.isFinite(generation)) return false;
    const normalized = Math.max(SOUND_GEN_MIN, Math.min(SOUND_GEN_MAX, Math.round(generation)));
    const force = Boolean(options?.force);

    // Deadlock boots with citadel_fake_number_of_games_played == 0.
    // On first sync at gen 0, record state without spamming an unnecessary command.
    if (!force && this.lastAppliedGen === null && normalized === 0) {
      this.lastAppliedGen = 0;
      return false;
    }

    if (!force && this.lastAppliedGen === normalized) {
      return false;
    }

    this.lastAppliedGen = normalized;
    try {
      this.dispatch('CitadelConCommand', `${SOUND_GEN_CONVAR} ${normalized}`);
      return true;
    } catch {
      return false;
    }
  }

  /** Triggers an explicit disconnect so the player can use Deadlock's native Rejoin button. */
  triggerDisconnect(): boolean {
    try {
      this.dispatch('CitadelConCommand', 'disconnect');
      return true;
    } catch {
      return false;
    }
  }

  currentGeneration(): number | null {
    return this.lastAppliedGen;
  }

  reset(): void {
    this.lastAppliedGen = null;
  }
}
