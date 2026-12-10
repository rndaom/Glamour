import { useEffect, useRef, useState, type RefObject } from 'react';
import { Copy, Download, FolderOpen } from 'lucide-react';
import {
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
  type LiveRuntimeStatus,
  type OpenFolderTarget,
  type SteamDiscovery,
  type UpdateCheckResult,
  type WardrobeOverview,
} from '../lib/ipc';
import { formatBytes, formatMegabytes } from './copy';
import { Checkbox, Disclosure, Segmented, SwitchRow, useNotice } from './ui';

interface SettingsViewProps {
  appInfo: AppInfo | null;
  wardrobe: WardrobeOverview | null;
  update: UpdateCheckResult | null;
  anchor: string | null;
  onUpdate: (update: UpdateCheckResult) => void;
  onSettingsChange: (settings: GlamourSettings) => void;
  onWardrobe: (overview: WardrobeOverview) => void;
  onStatusRefresh: () => Promise<LiveRuntimeStatus | null>;
}

const CACHE_STEPS = [256, 512, 1024, 2048, 4096, 8192, 16384, 32768];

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
  const updatesRef = useRef<HTMLElement>(null);
  const [notice, showNotice] = useNotice();

  const patch = async (p: Partial<GlamourSettings>) => {
    if (!settings) return;
    props.onSettingsChange({ ...settings, ...p });
    try {
      props.onSettingsChange(await updateSettings(p));
    } catch {
      props.onSettingsChange(settings);
      showNotice('That setting did not save. Try again.');
    }
  };

  useEffect(() => {
    if (anchor === 'updates') {
      updatesRef.current?.scrollIntoView({ block: 'start' });
    }
  }, [anchor]);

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
                    label="Streamer mode"
                    caption="Only show mods that are safe to have on stream."
                    checked={settings.streamerSfwOnly}
                    onChange={(v) => void patch({ streamerSfwOnly: v })}
                  />
                  <SwitchRow
                    label="Auto-load custom uploads"
                    caption="Load mods that players uploaded themselves, even from people you do not know."
                    checked={settings.allowStrangerUploads}
                    onChange={(v) => void patch({ allowStrangerUploads: v })}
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
            />

            <section className="card settings-card">
              <h2 className="card-title">Trust and Steam</h2>
              {settings ? <PeopleSection settings={settings} onSettingsChange={props.onSettingsChange} /> : null}
              <div className="card-divider" />
              <Disclosure label="Advanced and uninstall" dataAttr="advanced">
                <AdvancedSection
                  appInfo={appInfo}
                  settings={settings}
                  onPatch={patch}
                  onNotice={showNotice}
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
  onPatch: (p: Partial<GlamourSettings>) => Promise<void>;
  onWardrobe: (overview: WardrobeOverview) => void;
  onNotice: (text: string) => void;
}) {
  const [wait, setWait] = useState(settings.maxDownloadWaitMs);
  const [cacheIdx, setCacheIdx] = useState(nearestCacheStep(settings.cacheCapMb));
  const commitTimer = useRef<number | undefined>(undefined);

  useEffect(() => setWait(settings.maxDownloadWaitMs), [settings.maxDownloadWaitMs]);
  useEffect(() => setCacheIdx(nearestCacheStep(settings.cacheCapMb)), [settings.cacheCapMb]);
  useEffect(() => () => window.clearTimeout(commitTimer.current), []);

  const commitSoon = (p: Partial<GlamourSettings>) => {
    window.clearTimeout(commitTimer.current);
    commitTimer.current = window.setTimeout(() => void onPatch(p), 350);
  };

  const clear = async () => {
    try {
      const res = await clearPeerCache();
      if (wardrobe) onWardrobe({ ...wardrobe, stats: res.stats });
      onNotice(res.freedBytes > 0 ? `Cleared ${formatBytes(res.freedBytes)}.` : 'The cache was already empty.');
    } catch {
      onNotice('The cache could not be cleared. Close Deadlock and try again.');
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
          <button type="button" className="btn btn-secondary btn-sm" onClick={() => void clear()} disabled={used === 0}>
            Clear cache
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
  settings,
  onSettingsChange,
}: {
  settings: GlamourSettings;
  onSettingsChange: (s: GlamourSettings) => void;
}) {
  const trusted = settings.trustedPeers;
  const blocked = settings.quarantinedHashes;

  return (
    <div className="trust">
      <div className="stat-grid">
        <div className="stat">
          <span className="stat-value">{trusted.length}</span>
          <span className="stat-label">{trusted.length === 1 ? 'Trusted player' : 'Trusted players'}</span>
        </div>
        <div className="stat" data-tone={blocked.length > 0 ? 'attention' : undefined}>
          <span className="stat-value">{blocked.length}</span>
          <span className="stat-label">{blocked.length === 1 ? 'Blocked mod' : 'Blocked mods'}</span>
        </div>
      </div>
      {trusted.length > 0 ? (
        <div className="settings-block">
          <Disclosure label="Manage trusted players">
            <div className="setting-caption" style={{ marginTop: 0 }}>
              Their custom uploads always load for you.
            </div>
            <ul className="list-plain">
              {trusted.map((id) => (
                <li key={id}>
                  <span className="muted">Player {id.replace(/^peer-/, '').slice(0, 6)}</span>
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    onClick={async () => onSettingsChange(await removeTrustedPeer(id))}
                  >
                    Remove
                  </button>
                </li>
              ))}
            </ul>
          </Disclosure>
        </div>
      ) : null}
      {blocked.length > 0 ? (
        <div className="settings-block">
          <Disclosure label="Review blocked mods">
            <div className="setting-caption" style={{ marginTop: 0 }}>
              Glamour stopped these from loading because they failed a safety check.
            </div>
            <ul className="list-plain">
              {blocked.map((hash) => (
                <li key={hash}>
                  <span className="muted">Mod {hash.slice(0, 8)}</span>
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    onClick={async () => onSettingsChange(await unquarantineHash(hash))}
                  >
                    Unblock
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
}: {
  sectionRef: RefObject<HTMLElement | null>;
  appInfo: AppInfo | null;
  update: UpdateCheckResult | null;
  autoCheck: boolean;
  onUpdate: (u: UpdateCheckResult) => void;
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
              onClick={() => void openExternalUrl(update.recommendedAsset?.downloadUrl ?? update.releaseUrl)}
            >
              <Download strokeWidth={1.75} />
              Download update
            </button>
            {update.checksumsUrl ? (
              <button type="button" className="btn btn-ghost" onClick={() => void openExternalUrl(update.checksumsUrl!)}>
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
  onStatusRefresh,
}: {
  appInfo: AppInfo | null;
  settings: GlamourSettings | null;
  onPatch: (p: Partial<GlamourSettings>) => Promise<void>;
  onNotice: (text: string) => void;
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
        await onStatusRefresh();
      }
    } catch (err) {
      const detail = err instanceof Error ? err.message : typeof err === 'string' ? err : '';
      onNotice(detail || 'Uninstall did not finish. Health shows why.');
    } finally {
      setWorking(false);
    }
  };

  const serverValid = /^https?:\/\/[^\s]+$/i.test(server.trim());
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
              await copyText(discovery.recommendedLaunchOptions);
              onNotice('Copied. In Steam, paste it into Deadlock\u2019s launch options.');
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
            void onPatch({ serverUrl: server.trim() }).then(() => onNotice('Server saved.'));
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
            <button type="button" className="link" onClick={() => void openExternalUrl(appInfo.signpathPolicyUrl)}>
              Code signing policy
            </button>
          ) : null}
        </div>
      </div>

      <div className="settings-block">
        <div className="setting-label">Uninstall</div>
        <div className="setting-caption">Removes Glamour from Deadlock&rsquo;s launch options and puts the game back the way it was.</div>
        <div style={{ marginTop: 14 }}>
          <Checkbox checked={keepLibrary} onChange={setKeepLibrary}>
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
            </>
          ) : confirmUninstall ? (
            <>
              <span className="small muted">
                {keepLibrary ? 'Your mods stay on this computer.' : 'Your mods and settings will be deleted too.'}
              </span>
              <button type="button" className="btn btn-secondary btn-sm" disabled={working} onClick={() => void uninstall(false)}>
                Uninstall
              </button>
              <button type="button" className="btn btn-ghost btn-sm" onClick={() => setConfirmUninstall(false)}>
                Cancel
              </button>
            </>
          ) : (
            <button type="button" className="btn btn-secondary btn-sm" onClick={() => setConfirmUninstall(true)}>
              Uninstall from Steam
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
