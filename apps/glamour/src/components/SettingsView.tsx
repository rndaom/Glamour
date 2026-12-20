import { useEffect, useRef, useState, type RefObject } from 'react';
import { Check, Copy, Download, FolderOpen } from 'lucide-react';
import {
  addTrustedPeer,
  checkForUpdates,
  clearPeerCache,
  copyText,
  getSteamDiscovery,
  openExternalUrl,
  openFolder,
  removeTrustedPeer,
  setupSteamOneClick,
  uninstallOneClick,
  unquarantineHash,
  updateSettings,
  type AppInfo,
  type GlamourSettings,
  type GlamourSettingsPatch,
  type LiveRuntimeStatus,
  type OpenFolderTarget,
  type SteamDiscovery,
  type UpdateCheckResult,
  type WardrobeOverview,
} from '../lib/ipc';
import { formatBytes, formatMegabytes } from './copy';
import { Checkbox, Disclosure, Segmented, SwitchRow, useNotice } from './ui';

type WardrobeUpdater =
  | WardrobeOverview
  | null
  | ((prev: WardrobeOverview | null) => WardrobeOverview | null);

interface SettingsViewProps {
  appInfo: AppInfo | null;
  wardrobe: WardrobeOverview | null;
  audioNote: string | null;
  update: UpdateCheckResult | null;
  anchor: string | null;
  onUpdate: (update: UpdateCheckResult) => void;
  onSettingsChange: (settings: GlamourSettings) => void;
  onWardrobe: (updater: WardrobeUpdater) => void;
  onWardrobeRefresh: () => void;
  onStatusRefresh: () => Promise<LiveRuntimeStatus | null>;
}

const CACHE_STEPS = [256, 512, 1024, 2048, 4096, 8192, 16384, 32768];
const FRIEND_CODE_RE = /^[0-9a-f]{64}$/;

type TrustPresetId = 'streamer' | 'balanced' | 'open';

const TRUST_PRESETS: ReadonlyArray<{
  id: TrustPresetId;
  label: string;
  desc: string;
  patch: GlamourSettingsPatch;
}> = [
  {
    id: 'streamer',
    label: 'Streamer Safe',
    desc: 'Verified SFW GameBanana mods only.',
    patch: {
      streamerSfwOnly: true,
      allowStrangerCustomSkins: false,
      allowStrangerCustomAudio: false,
    },
  },
  {
    id: 'balanced',
    label: 'Balanced',
    desc: 'GameBanana & friends auto-load; stranger custom mods wait for a click.',
    patch: {
      streamerSfwOnly: false,
      allowStrangerCustomSkins: false,
      allowStrangerCustomAudio: false,
    },
  },
  {
    id: 'open',
    label: 'Open',
    desc: 'Auto-load all safety-checked custom skins and audio.',
    patch: {
      streamerSfwOnly: false,
      allowStrangerCustomSkins: true,
      allowStrangerCustomAudio: true,
    },
  },
];

function isValidSyncServerUrl(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed || /\s/.test(trimmed)) return false;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === 'https:') return Boolean(parsed.hostname);
    if (parsed.protocol === 'http:') {
      return (
        parsed.hostname === '127.0.0.1' ||
        parsed.hostname === 'localhost' ||
        parsed.hostname === '[::1]' ||
        parsed.hostname === '::1'
      );
    }
    return false;
  } catch {
    return false;
  }
}

function nearestCacheStep(mb: number): number {
  let best = 0;
  CACHE_STEPS.forEach((v, i) => {
    if (Math.abs(v - mb) < Math.abs(CACHE_STEPS[best] - mb)) best = i;
  });
  return best;
}

function summarizeNotes(notes: string): string {
  const flat = notes.replace(/[#*_`>]/g, '').replace(/\s+/g, ' ').trim();
  return flat.length > 280 ? `${flat.slice(0, 277).trimEnd()}\u2026` : flat;
}

export function SettingsView(props: SettingsViewProps) {
  const { appInfo, wardrobe, update, anchor } = props;
  const settings = wardrobe?.settings ?? null;
  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const patchQueueRef = useRef<Promise<void>>(Promise.resolve());
  const updatesRef = useRef<HTMLElement>(null);
  const [notice, showNotice] = useNotice();

  const patch = (p: GlamourSettingsPatch): Promise<boolean> => {
    const run = async (): Promise<boolean> => {
      const base = settingsRef.current;
      if (!base) return false;
      const optimistic: GlamourSettings = { ...base, ...p };
      if (p.allowStrangerCustomSkins !== undefined || p.allowStrangerCustomAudio !== undefined) {
        const nextSkins =
          p.allowStrangerCustomSkins ?? base.allowStrangerCustomSkins ?? base.allowStrangerUploads;
        const nextAudio =
          p.allowStrangerCustomAudio ?? base.allowStrangerCustomAudio ?? base.allowStrangerUploads;
        optimistic.allowStrangerCustomSkins = nextSkins;
        optimistic.allowStrangerCustomAudio = nextAudio;
        optimistic.allowStrangerUploads = nextSkins && nextAudio;
      }
      settingsRef.current = optimistic;
      props.onSettingsChange(optimistic);
      try {
        const saved = await updateSettings(p);
        settingsRef.current = saved;
        props.onSettingsChange(saved);
        return true;
      } catch (err) {
        settingsRef.current = base;
        props.onSettingsChange(base);
        const detail = err instanceof Error ? err.message : typeof err === 'string' ? err : '';
        showNotice(detail || 'That setting did not save. Try again.');
        return false;
      }
    };
    const next = patchQueueRef.current.then(run, run);
    patchQueueRef.current = next.then(
      () => undefined,
      () => undefined,
    );
    return next;
  };

  useEffect(() => {
    if (anchor === 'updates') {
      updatesRef.current?.scrollIntoView({ block: 'start' });
    }
  }, [anchor]);

  const allowStrangerSkins = settings
    ? (settings.allowStrangerCustomSkins ?? settings.allowStrangerUploads)
    : false;
  const allowStrangerAudio = settings
    ? (settings.allowStrangerCustomAudio ?? settings.allowStrangerUploads)
    : false;
  const activePreset: TrustPresetId | null = !settings
    ? null
    : settings.streamerSfwOnly && !allowStrangerSkins && !allowStrangerAudio
      ? 'streamer'
      : !settings.streamerSfwOnly && !allowStrangerSkins && !allowStrangerAudio
        ? 'balanced'
        : !settings.streamerSfwOnly && allowStrangerSkins && allowStrangerAudio
          ? 'open'
          : null;

  return (
    <div className="screen" data-view="settings">
      <div className="page">
        <div className="page-head">
          <h1 className="screen-title">Settings</h1>
          {notice ? (
            <p className="notice" role="status">
              {notice}
            </p>
          ) : null}
        </div>

        <div className="bento">
          <div className="bento-col">
            {settings ? (
              <>
                <section className="card settings-card">
                  <h2 className="card-title">Safety and privacy</h2>
                  <div className="preset-grid" role="radiogroup" aria-label="Trust preset">
                    {TRUST_PRESETS.map((preset) => {
                      const active = activePreset === preset.id;
                      return (
                        <button
                          key={preset.id}
                          type="button"
                          role="radio"
                          aria-checked={active}
                          className="preset-card"
                          onClick={() => void patch(preset.patch)}
                        >
                          <span className="preset-head">
                            <span className="preset-name">{preset.label}</span>
                            <span className="preset-dot" aria-hidden="true" />
                          </span>
                          <span className="preset-desc">{preset.desc}</span>
                        </button>
                      );
                    })}
                  </div>
                  <SwitchRow
                    label="Enable Glamour"
                    caption="Turn off to see everyone in their default look."
                    checked={settings.enabled}
                    onChange={(v) => void patch({ enabled: v })}
                  />
                  <SwitchRow
                    label="Hide adult mods"
                    caption="Mods marked as adult stay hidden, on you and on other players."
                    checked={settings.hideNsfw}
                    onChange={(v) => void patch({ hideNsfw: v })}
                  />
                  <SwitchRow
                    label="Auto-load custom skins from strangers"
                    caption="Load safety-checked custom skins without waiting for a click."
                    checked={allowStrangerSkins}
                    onChange={(v) =>
                      void patch(
                        v && settings.streamerSfwOnly
                          ? { streamerSfwOnly: false, allowStrangerCustomSkins: true }
                          : { allowStrangerCustomSkins: v },
                      )
                    }
                  />
                  <SwitchRow
                    label="Auto-load custom audio from strangers"
                    caption={
                      <>
                        Load safety-checked custom sound packs without waiting for a click.
                        {props.audioNote ? <div role="status">{props.audioNote}</div> : null}
                      </>
                    }
                    checked={allowStrangerAudio}
                    onChange={(v) =>
                      void patch(
                        v && settings.streamerSfwOnly
                          ? { streamerSfwOnly: false, allowStrangerCustomAudio: true }
                          : { allowStrangerCustomAudio: v },
                      )
                    }
                  />
                </section>

                <MatchSection
                  settings={settings}
                  wardrobe={wardrobe}
                  onPatch={patch}
                  onWardrobe={props.onWardrobe}
                  onNotice={showNotice}
                />
              </>
            ) : null}
          </div>

          <div className="bento-col">
            <UpdatesSection
              sectionRef={updatesRef}
              appInfo={appInfo}
              update={update}
              autoCheck={anchor === 'updates'}
              onUpdate={props.onUpdate}
              onNotice={showNotice}
            />

            <section className="card settings-card">
              <h2 className="card-title">Trust and Steam</h2>
              {settings ? (
                <PeopleSection
                  appInfo={appInfo}
                  settings={settings}
                  onSettingsChange={props.onSettingsChange}
                  onWardrobeRefresh={props.onWardrobeRefresh}
                  onStatusRefresh={props.onStatusRefresh}
                  onNotice={showNotice}
                />
              ) : null}
              <div className="card-divider" />
              <Disclosure label="Advanced and uninstall" dataAttr="advanced">
                <AdvancedSection
                  appInfo={appInfo}
                  settings={settings}
                  onPatch={patch}
                  onNotice={showNotice}
                  onWardrobeRefresh={props.onWardrobeRefresh}
                  onStatusRefresh={props.onStatusRefresh}
                />
              </Disclosure>
            </section>
          </div>
        </div>
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------

function MatchSection({
  settings,
  wardrobe,
  onPatch,
  onWardrobe,
  onNotice,
}: {
  settings: GlamourSettings;
  wardrobe: WardrobeOverview | null;
  onPatch: (p: GlamourSettingsPatch) => Promise<boolean>;
  onWardrobe: (updater: WardrobeUpdater) => void;
  onNotice: (text: string) => void;
}) {
  const [wait, setWait] = useState(settings.maxDownloadWaitMs);
  const [cacheIdx, setCacheIdx] = useState(nearestCacheStep(settings.cacheCapMb));
  const [clearing, setClearing] = useState(false);
  const commitTimer = useRef<number | undefined>(undefined);
  const pendingPatchRef = useRef<GlamourSettingsPatch>({});
  const onPatchRef = useRef(onPatch);
  onPatchRef.current = onPatch;

  useEffect(() => setWait(settings.maxDownloadWaitMs), [settings.maxDownloadWaitMs]);
  useEffect(() => setCacheIdx(nearestCacheStep(settings.cacheCapMb)), [settings.cacheCapMb]);
  useEffect(
    () => () => {
      window.clearTimeout(commitTimer.current);
      const pending = pendingPatchRef.current;
      if (Object.keys(pending).length > 0) {
        pendingPatchRef.current = {};
        void onPatchRef.current(pending);
      }
    },
    [],
  );

  const commitSoon = (p: GlamourSettingsPatch) => {
    pendingPatchRef.current = { ...pendingPatchRef.current, ...p };
    window.clearTimeout(commitTimer.current);
    commitTimer.current = window.setTimeout(() => {
      const pending = pendingPatchRef.current;
      pendingPatchRef.current = {};
      if (Object.keys(pending).length > 0) {
        void onPatchRef.current(pending);
      }
    }, 350);
  };

  const clear = async () => {
    if (clearing) return;
    setClearing(true);
    try {
      const res = await clearPeerCache();
      onWardrobe((prev) => (prev ? { ...prev, stats: res.stats } : prev));
      onNotice(res.freedBytes > 0 ? `Cleared ${formatBytes(res.freedBytes)}.` : 'The cache was already empty.');
    } catch {
      onNotice('The cache could not be cleared. Close Deadlock and try again.');
    } finally {
      setClearing(false);
    }
  };

  const waitPct = ((wait - 1000) / 9000) * 100;
  const cachePct = (cacheIdx / (CACHE_STEPS.length - 1)) * 100;
  const used = wardrobe?.stats.cacheBytes ?? 0;
  const capBytes = CACHE_STEPS[cacheIdx] * 1024 * 1024;
  const usedPct = Math.min(100, (used / capBytes) * 100);

  return (
    <section className="card settings-card">
      <h2 className="card-title">Match behavior</h2>

      <div className="settings-block settings-block-row">
        <div>
          <div className="setting-label">When another player has no mod</div>
          <div className="setting-caption">
            What you see on someone playing a hero you have modded, when they have no mod of their own.
          </div>
        </div>
        <Segmented
          label="When another player has no mod"
          value={settings.vanillaWhenPeerUnmodded ? 'default' : 'mine'}
          options={[
            { value: 'mine', label: 'Show mine' },
            { value: 'default', label: 'Show default' },
          ]}
          onChange={(v) => void onPatch({ vanillaWhenPeerUnmodded: v === 'default' })}
        />
      </div>

      <div className="settings-block">
        <div className="setting-label">Pre-match wait</div>
        <div className="setting-caption">How long to wait for other players&rsquo; mods before the match starts.</div>
        <div className="range-row">
          <input
            type="range"
            className="range"
            min={1000}
            max={10000}
            step={500}
            value={wait}
            aria-label="Pre-match wait"
            style={{ ['--pct' as string]: `${waitPct}%` }}
            onChange={(e) => {
              const v = Number(e.target.value);
              setWait(v);
              commitSoon({ maxDownloadWaitMs: v });
            }}
          />
          <span className="range-value">{(wait / 1000).toFixed(1)} s</span>
        </div>
      </div>

      <div className="settings-block">
        <div className="settings-block-row">
          <div>
            <div className="setting-label">Cache limit</div>
            <div className="setting-caption">
              Space kept for other players&rsquo; mods. Using {formatBytes(used)}.
            </div>
          </div>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={() => void clear()}
            disabled={used === 0 || clearing}
          >
            {clearing ? 'Clearing' : 'Clear cache'}
          </button>
        </div>
        <div className="range-row">
          <input
            type="range"
            className="range"
            min={0}
            max={CACHE_STEPS.length - 1}
            step={1}
            value={cacheIdx}
            aria-label="Cache limit"
            aria-valuetext={formatMegabytes(CACHE_STEPS[cacheIdx])}
            style={{ ['--pct' as string]: `${cachePct}%` }}
            onChange={(e) => {
              const i = Number(e.target.value);
              setCacheIdx(i);
              commitSoon({ cacheCapMb: CACHE_STEPS[i] });
            }}
          />
          <span className="range-value">{formatMegabytes(CACHE_STEPS[cacheIdx])}</span>
        </div>
        <div className="usage-row">
          <div className="usage-bar" role="img" aria-label={`Using ${formatBytes(used)} of ${formatMegabytes(CACHE_STEPS[cacheIdx])}`}>
            <span style={{ transform: `scaleX(${(usedPct / 100).toFixed(4)})` }} />
          </div>
          <span className="usage-text">{Math.round(usedPct)}% used</span>
        </div>
      </div>
    </section>
  );
}

// ---------------------------------------------------------------------------

function PeopleSection({
  appInfo,
  settings,
  onSettingsChange,
  onWardrobeRefresh,
  onStatusRefresh,
  onNotice,
}: {
  appInfo: AppInfo | null;
  settings: GlamourSettings;
  onSettingsChange: (s: GlamourSettings) => void;
  onWardrobeRefresh: () => void;
  onStatusRefresh: () => Promise<LiveRuntimeStatus | null>;
  onNotice: (text: string) => void;
}) {
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [copiedCode, setCopiedCode] = useState(false);
  const [friendCode, setFriendCode] = useState('');
  const [friendName, setFriendName] = useState('');
  const [friendError, setFriendError] = useState<string | null>(null);
  const copyTimerRef = useRef<number | undefined>(undefined);
  const deviceId = appInfo?.deviceId?.trim() || null;
  const trusted = settings.trustedPeers;
  const trustedNames = settings.trustedPeerNames ?? {};
  const blocked = settings.quarantinedHashes.filter((hash) => /^[a-f0-9]{64}$/.test(hash));

  useEffect(() => () => window.clearTimeout(copyTimerRef.current), []);

  const copyFriendCode = async () => {
    if (!deviceId) return;
    try {
      await copyText(deviceId);
      setCopiedCode(true);
      window.clearTimeout(copyTimerRef.current);
      copyTimerRef.current = window.setTimeout(() => setCopiedCode(false), 2000);
      onNotice('Friend Code copied.');
    } catch {
      onNotice('Could not copy to clipboard.');
    }
  };

  const handleAddPeer = async () => {
    if (busyKey !== null) return;
    const normalized = friendCode.trim().toLowerCase();
    if (!FRIEND_CODE_RE.test(normalized)) {
      setFriendError('Enter a valid 64-character hex Friend Code.');
      return;
    }
    if (deviceId && normalized === deviceId.toLowerCase()) {
      setFriendError('That is your own Friend Code.');
      return;
    }
    setFriendError(null);
    setBusyKey('add-peer');
    try {
      const cleanName = friendName.trim();
      const updated = await addTrustedPeer(normalized, cleanName || undefined);
      onSettingsChange(updated);
      setFriendCode('');
      setFriendName('');
      onNotice(cleanName ? `Added ${cleanName} to trusted friends.` : 'Added trusted friend.');
      onWardrobeRefresh();
      await onStatusRefresh();
    } catch (err) {
      const detail = err instanceof Error ? err.message : typeof err === 'string' ? err : '';
      setFriendError(detail || 'Could not add trusted friend. Try again.');
    } finally {
      setBusyKey(null);
    }
  };

  const removePeer = async (id: string) => {
    if (busyKey !== null) return;
    setBusyKey(`peer:${id}`);
    try {
      onSettingsChange(await removeTrustedPeer(id));
      onWardrobeRefresh();
      await onStatusRefresh();
    } catch {
      onNotice('Could not remove trusted friend. Try again.');
    } finally {
      setBusyKey(null);
    }
  };

  const unblockHash = async (hash: string) => {
    if (busyKey !== null) return;
    setBusyKey(`hash:${hash}`);
    try {
      onSettingsChange(await unquarantineHash(hash, blocked));
      onWardrobeRefresh();
      await onStatusRefresh();
    } catch {
      onNotice('Could not unblock mod. Try again.');
    } finally {
      setBusyKey(null);
    }
  };

  return (
    <div className="trust">
      <div className="settings-block">
        <div className="setting-label">Your Friend Code</div>
        <div className="setting-caption">
          Share this before queueing so custom mods auto-load for friends.
        </div>
        {deviceId ? (
          <div className="friend-code-row">
            <code className="friend-code mono" title={deviceId}>
              {deviceId}
            </code>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => void copyFriendCode()}
            >
              {copiedCode ? <Check strokeWidth={1.75} /> : <Copy strokeWidth={1.75} />}
              {copiedCode ? 'Copied' : 'Copy'}
            </button>
          </div>
        ) : (
          <p className="small faint" style={{ margin: '8px 0 0' }}>
            Available once Glamour finishes starting.
          </p>
        )}
      </div>

      <div className="settings-block">
        <div className="setting-label">Add trusted friend</div>
        <div className="setting-caption">
          Paste a 64-character Friend Code so their custom skins and audio auto-load.
        </div>
        <form
          className="friend-form"
          noValidate
          onSubmit={(e) => {
            e.preventDefault();
            void handleAddPeer();
          }}
        >
          <label className="field">
            <input
              type="text"
              className={friendCode ? 'mono' : undefined}
              value={friendCode}
              placeholder="64-character Friend Code"
              aria-label="Friend code"
              aria-invalid={friendError ? true : undefined}
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => {
                setFriendCode(e.target.value);
                if (friendError) setFriendError(null);
              }}
            />
          </label>
          <div className="friend-form-row">
            <label className="field">
              <input
                type="text"
                value={friendName}
                placeholder="Name (optional)"
                aria-label="Friend name"
                maxLength={32}
                onChange={(e) => setFriendName(e.target.value)}
              />
            </label>
            <button
              type="submit"
              className="btn btn-secondary btn-sm"
              style={{ height: 40 }}
              disabled={busyKey !== null || !friendCode.trim()}
            >
              {busyKey === 'add-peer' ? 'Adding' : 'Add'}
            </button>
          </div>
          {friendError ? (
            <p className="field-error" role="alert">
              {friendError}
            </p>
          ) : null}
        </form>
      </div>

      {trusted.length > 0 ? (
        <div className="settings-block">
          <Disclosure label="Trusted friends" count={trusted.length} defaultOpen>
            <div className="setting-caption" style={{ marginTop: 0 }}>
              Their custom skins and audio always load for you.
            </div>
            <ul className="list-plain">
              {trusted.map((id) => {
                const nickname = trustedNames[id]?.trim();
                const shortId = id.replace(/^peer-/, '').slice(0, 8);
                return (
                  <li key={id}>
                    <span className="trusted-peer-label">
                      {nickname ? (
                        <>
                          <span>{nickname}</span>
                          <span className="small faint mono">{shortId}</span>
                        </>
                      ) : (
                        <span className="muted mono">{shortId}</span>
                      )}
                    </span>
                    <button
                      type="button"
                      className="btn btn-ghost btn-sm"
                      disabled={busyKey !== null}
                      onClick={() => void removePeer(id)}
                    >
                      Remove
                    </button>
                  </li>
                );
              })}
            </ul>
          </Disclosure>
        </div>
      ) : null}
      {blocked.length > 0 ? (
        <div className="settings-block">
          <Disclosure label="Blocked mods" count={blocked.length} countTone="attention">
            <div className="setting-caption" style={{ marginTop: 0 }}>
              Deadlock used these mods during two crashes in a row. Blocks expire after seven days.
            </div>
            <ul className="list-plain">
              {blocked.map((hash) => (
                <li key={hash}>
                  <span className="muted">Mod {hash.slice(0, 8)}</span>
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    disabled={busyKey !== null}
                    onClick={() => void unblockHash(hash)}
                  >
                    Allow again
                  </button>
                </li>
              ))}
            </ul>
          </Disclosure>
        </div>
      ) : null}
    </div>
  );
}

// ---------------------------------------------------------------------------

function UpdatesSection({
  sectionRef,
  appInfo,
  update,
  autoCheck,
  onUpdate,
  onNotice,
}: {
  sectionRef: RefObject<HTMLElement | null>;
  appInfo: AppInfo | null;
  update: UpdateCheckResult | null;
  autoCheck: boolean;
  onUpdate: (u: UpdateCheckResult) => void;
  onNotice: (text: string) => void;
}) {
  const [checking, setChecking] = useState(false);
  const [failed, setFailed] = useState(false);

  const check = async () => {
    setChecking(true);
    setFailed(false);
    try {
      onUpdate(await checkForUpdates());
    } catch {
      setFailed(true);
    } finally {
      setChecking(false);
    }
  };

  useEffect(() => {
    if (autoCheck && !update) void check();
    // Only on arrival from the Play screen's update note.
  }, [autoCheck]);

  const version = update?.currentVersion ?? appInfo?.version;
  const available = Boolean(update?.updateAvailable);
  let status = 'Check whether a newer Glamour is out.';
  if (checking) status = 'Checking\u2026';
  else if (failed) status = 'Could not reach the release page. Try again later.';
  else if (update && !available) status = 'You have the latest version.';

  return (
    <section
      className="card settings-card updates-card"
      id="updates"
      ref={sectionRef}
      data-section="updates"
    >
      <div className="card-head">
        <h2 className="card-title">Updates</h2>
        {version ? <span className="count-pill">Glamour {version}</span> : null}
      </div>
      <div className="update-row">
        <div className="setting-caption">{available ? 'A newer Glamour is out.' : status}</div>
        <button type="button" className="btn btn-secondary btn-sm" onClick={() => void check()} disabled={checking}>
          Check for updates
        </button>
      </div>
      {available && update ? (
        <div className="release-card">
          <div className="release-head">
            <span className="status-dot" data-tone="live" />
            <span className="setting-label">Glamour {update.latestVersion} is ready</span>
          </div>
          {update.releaseNotes ? <p className="release-notes">{summarizeNotes(update.releaseNotes)}</p> : null}
          <div className="inline-actions">
            <button
              type="button"
              className="btn btn-primary"
              onClick={() =>
                void openExternalUrl(update.recommendedAsset?.downloadUrl ?? update.releaseUrl).catch(() =>
                  onNotice('Could not open download link.'),
                )
              }
            >
              <Download strokeWidth={1.75} />
              Download update
            </button>
            {update.checksumsUrl ? (
              <button
                type="button"
                className="btn btn-ghost"
                onClick={() =>
                  void openExternalUrl(update.checksumsUrl!).catch(() => onNotice('Could not open checksums link.'))
                }
              >
                Verify checksums
              </button>
            ) : null}
          </div>
        </div>
      ) : null}
    </section>
  );
}

// ---------------------------------------------------------------------------

const FOLDERS: ReadonlyArray<{ target: OpenFolderTarget; label: string }> = [
  { target: 'library', label: 'Mod library' },
  { target: 'addons', label: 'Deadlock addons' },
  { target: 'logs', label: 'Logs' },
];

function AdvancedSection({
  appInfo,
  settings,
  onPatch,
  onNotice,
  onWardrobeRefresh,
  onStatusRefresh,
}: {
  appInfo: AppInfo | null;
  settings: GlamourSettings | null;
  onPatch: (p: GlamourSettingsPatch) => Promise<boolean>;
  onNotice: (text: string) => void;
  onWardrobeRefresh: () => void;
  onStatusRefresh: () => Promise<LiveRuntimeStatus | null>;
}) {
  const [discovery, setDiscovery] = useState<SteamDiscovery | null>(null);
  const [steamOpenFor, setSteamOpenFor] = useState<string | null>(null);
  const [server, setServer] = useState(settings?.serverUrl ?? '');
  const [keepLibrary, setKeepLibrary] = useState(true);
  const [confirmUninstall, setConfirmUninstall] = useState(false);
  const [uninstallSteamOpen, setUninstallSteamOpen] = useState(false);
  const [working, setWorking] = useState(false);

  useEffect(() => {
    setServer(settings?.serverUrl ?? '');
  }, [settings?.serverUrl]);

  useEffect(() => {
    void getSteamDiscovery()
      .then(setDiscovery)
      .catch(() => setDiscovery(null));
  }, []);

  const addAccount = async (accountId: string, autoRestartSteam: boolean) => {
    setWorking(true);
    try {
      const res = await setupSteamOneClick({ accountIds: [accountId], autoRestartSteam });
      if (res.status === 'steam_running') {
        setSteamOpenFor(accountId);
      } else {
        setSteamOpenFor(null);
        onNotice(
          res.status === 'installed'
            ? 'Updated.'
            : (res.message || 'That did not work. Health shows why.'),
        );
        setDiscovery(await getSteamDiscovery());
        await onStatusRefresh();
      }
    } catch (err) {
      const detail = err instanceof Error ? err.message : typeof err === 'string' ? err : '';
      onNotice(detail || 'That did not work. Health shows why.');
    } finally {
      setWorking(false);
    }
  };

  const uninstall = async (autoRestartSteam: boolean) => {
    setWorking(true);
    try {
      const res = await uninstallOneClick({
        accountIds: [],
        autoRestartSteam,
        removeRuntimeFiles: true,
        purgeUserData: !keepLibrary,
      });
      if (res.status === 'steam_running') {
        setUninstallSteamOpen(true);
      } else {
        setUninstallSteamOpen(false);
        setConfirmUninstall(false);
        onNotice(
          res.status === 'uninstalled'
            ? 'Glamour was removed from Steam.'
            : (res.message || 'Uninstall did not finish. Health shows why.'),
        );
        setDiscovery(await getSteamDiscovery().catch(() => null));
        onWardrobeRefresh();
        await onStatusRefresh();
      }
    } catch (err) {
      const detail = err instanceof Error ? err.message : typeof err === 'string' ? err : '';
      onNotice(detail || 'Uninstall did not finish. Health shows why.');
    } finally {
      setWorking(false);
    }
  };

  const serverValid = isValidSyncServerUrl(server);
  const serverChanged = settings ? server.trim() !== settings.serverUrl : false;

  return (
    <div>
      <div className="settings-block">
        <div className="setting-label">Steam accounts</div>
        <div className="setting-caption">Glamour starts with Deadlock for each account it is added to.</div>
        {discovery && discovery.accounts.length > 0 ? (
          <ul className="list-plain">
            {discovery.accounts.map((a) => (
              <li key={a.accountId} style={{ flexWrap: 'wrap' }}>
                <span>
                  <span>{a.personaName}</span>
                  <span className="small faint" style={{ marginLeft: 12 }}>
                    {a.launcherNeedsUpdate ? 'Needs update' : a.glamourConfigured ? 'Added' : 'Not added'}
                  </span>
                </span>
                {a.glamourConfigured && !a.launcherNeedsUpdate ? null : steamOpenFor === a.accountId ? (
                  <span className="inline-actions small muted">
                    Steam is open.
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      disabled={working}
                      onClick={() => void addAccount(a.accountId, true)}
                    >
                      Restart Steam &amp; finish
                    </button>
                  </span>
                ) : (
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    disabled={working}
                    onClick={() => void addAccount(a.accountId, false)}
                  >
                    {a.launcherNeedsUpdate ? 'Update' : 'Add'}
                  </button>
                )}
              </li>
            ))}
          </ul>
        ) : (
          <p className="small faint">No Steam accounts found on this computer.</p>
        )}
        {discovery?.recommendedLaunchOptions ? (
          <button
            type="button"
            className="btn btn-ghost btn-sm"
            style={{ marginTop: 4 }}
            onClick={async () => {
              try {
                await copyText(discovery.recommendedLaunchOptions);
                onNotice('Copied. In Steam, paste it into Deadlock\u2019s launch options.');
              } catch {
                onNotice('Could not copy to clipboard.');
              }
            }}
          >
            <Copy strokeWidth={1.75} />
            Copy launch option
          </button>
        ) : null}
      </div>

      <div className="settings-block">
        <div className="setting-label">Folders</div>
        <div className="inline-actions" style={{ marginTop: 10 }}>
          {FOLDERS.map((f) => (
            <button
              key={f.target}
              type="button"
              className="btn btn-ghost btn-sm"
              onClick={() => void openFolder(f.target).catch(() => onNotice('That folder could not be opened.'))}
            >
              <FolderOpen strokeWidth={1.75} />
              {f.label}
            </button>
          ))}
        </div>
      </div>

      <div className="settings-block">
        <div className="setting-label">Sync server</div>
        <div className="setting-caption">Leave this as it is unless you run your own server.</div>
        <form
          className="server-form"
          onSubmit={(e) => {
            e.preventDefault();
            if (!serverValid) return;
            void onPatch({ serverUrl: server.trim() }).then((ok) => {
              if (ok) onNotice('Server saved.');
            });
          }}
        >
          <label className="field">
            <input
              type="url"
              value={server}
              onChange={(e) => setServer(e.target.value)}
              aria-label="Sync server address"
              spellCheck={false}
            />
          </label>
          <button type="submit" className="btn btn-secondary btn-sm" style={{ height: 40 }} disabled={!serverValid || !serverChanged}>
            Save
          </button>
        </form>
      </div>

      <div className="settings-block">
        <div className="setting-label">Code signing</div>
        <div className="setting-caption">
          Read how Glamour releases are signed.{' '}
          {appInfo?.signpathPolicyUrl ? (
            <button
              type="button"
              className="link"
              onClick={() =>
                void openExternalUrl(appInfo.signpathPolicyUrl).catch(() =>
                  onNotice('Could not open code signing policy.'),
                )
              }
            >
              Code signing policy
            </button>
          ) : null}
        </div>
      </div>

      <div className="settings-block">
        <div className="setting-label">Uninstall</div>
        <div className="setting-caption">Removes Glamour from Deadlock&rsquo;s launch options and puts the game back the way it was.</div>
        <div style={{ marginTop: 14 }}>
          <Checkbox checked={keepLibrary} disabled={working} onChange={setKeepLibrary}>
            Keep my mod library
          </Checkbox>
        </div>
        <div className="inline-actions" style={{ marginTop: 16 }}>
          {uninstallSteamOpen ? (
            <>
              <span className="small muted">Steam is open. Close it briefly so Glamour can finish?</span>
              <button type="button" className="btn btn-secondary btn-sm" disabled={working} onClick={() => void uninstall(true)}>
                Restart Steam &amp; finish
              </button>
              <button
                type="button"
                className="btn btn-ghost btn-sm"
                disabled={working}
                onClick={() => {
                  setUninstallSteamOpen(false);
                  setConfirmUninstall(false);
                }}
              >
                Cancel
              </button>
            </>
          ) : confirmUninstall ? (
            <>
              <span className="small muted">
                {keepLibrary ? 'Your mods stay on this computer.' : 'Your mods and settings will be deleted too.'}
              </span>
              <button type="button" className="btn btn-secondary btn-sm" disabled={working} onClick={() => void uninstall(false)}>
                Uninstall
              </button>
              <button type="button" className="btn btn-ghost btn-sm" disabled={working} onClick={() => setConfirmUninstall(false)}>
                Cancel
              </button>
            </>
          ) : (
            <button type="button" className="btn btn-secondary btn-sm" disabled={working} onClick={() => setConfirmUninstall(true)}>
              Uninstall from Steam
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
