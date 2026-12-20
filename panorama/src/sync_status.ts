// Both menus receive the same status strings from the live session.
interface PeerMod {
  status: string;
  sliceSha256?: string | null;
  audioStatus?: string | null;
  audioLayerHash?: string | null;
}

const CRASH_BLOCK = 'Blocked: Crash Quarantine';

export function audioRestartNote(pending?: boolean): string | null {
  return pending === true ? 'Some sounds will switch after you restart Deadlock.' : null;
}

export function isCrashBlocked(peer: PeerMod): boolean {
  return peer.status === CRASH_BLOCK || peer.audioStatus === CRASH_BLOCK;
}

export function blockedPeerHash(peer: PeerMod, blocked?: readonly string[]): string | null {
  if (!blocked || !isCrashBlocked(peer)) return null;
  const primary = peer.sliceSha256?.trim().toLowerCase();
  const audio = peer.audioLayerHash?.trim().toLowerCase();
  if (peer.status === CRASH_BLOCK && primary && /^[a-f0-9]{64}$/.test(primary) && blocked.includes(primary)) {
    return primary;
  }
  if (peer.audioStatus === CRASH_BLOCK && audio && /^[a-f0-9]{64}$/.test(audio) && blocked.includes(audio)) {
    return audio;
  }
  return null;
}

export function modProblem(status: string): string | null {
  switch (status) {
    case 'Static Mode (Needs WinFsp)': return 'Needs WinFsp';
    case 'Blocked: Safety': return 'Failed safety check';
    case 'Blocked: Crash Quarantine': return 'Blocked after two crashes';
    case 'Blocked: Unsafe URL': return 'Untrusted download';
    case 'Blocked: Oversized': return 'Too large to share';
    case 'Blocked: Corrupt VPK': return 'Damaged mod';
    case 'Blocked: Hash Mismatch': return 'File did not match';
    case 'Blocked: Unsafe Archive': return 'Unsafe download';
    case 'Cached audio unavailable': return 'Saved audio unavailable';
    case 'Download error': return 'Download error';
    default: return null;
  }
}

export function uploadFailure(
  label: string | null | undefined,
  heroName: (slug: string) => string,
): { summary: string; details: string; retry: boolean } | null {
  const prefix = 'Sync failed for ';
  if (!label?.startsWith(prefix)) return null;
  let retry = false;
  const errors = label.slice(prefix.length).split(', ').map((item) => {
    const [slug, reason] = item.split(' — ');
    const hero = heroName(slug);
    switch (reason) {
      case 'Layer exceeds 160 MiB.': return `${hero} · Too large to share`;
      case 'Blocked by the server.': return `${hero} · Server blocked upload`;
      case 'Upload rate limited. Retry later.': return `${hero} · Too many uploads. Try later.`;
      default:
        retry = true;
        return `${hero} · Upload failed`;
    }
  });
  return {
    summary: errors.length > 1 ? `${errors[0]} (+${errors.length - 1})` : errors[0],
    details: errors.join('\n'),
    retry,
  };
}
