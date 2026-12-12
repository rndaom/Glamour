import { useCallback, useEffect, useRef, useState } from 'react';
import { Check, Copy, RefreshCw, ShieldCheck, TriangleAlert } from 'lucide-react';
import {
  copyText,
  getRecentLogs,
  runHealthCheck,
  runHealthRemediation,
  type HealthCheckItem,
  type HealthCheckReport,
  type LiveRuntimeStatus,
} from '../lib/ipc';
import { checkName, checkSentence, fixLabel } from './copy';
import { Disclosure, Switch, useNotice } from './ui';

interface HealthViewProps {
  report: HealthCheckReport | null;
  status?: LiveRuntimeStatus | null;
  appVersion?: string | null;
  onReport: (report: HealthCheckReport) => void;
  onStatusRefresh: () => Promise<LiveRuntimeStatus | null>;
  onWardrobeRefresh: () => void;
}

const ORDER: Record<string, number> = { fail: 0, warn: 1, pass: 2 };

export function HealthView({
  report,
  status,
  appVersion,
  onReport,
  onStatusRefresh,
  onWardrobeRefresh,
}: HealthViewProps) {
  const [running, setRunning] = useState(false);
  const [includeServer, setIncludeServer] = useState(false);
  const [fixing, setFixing] = useState<string | null>(null);
  const [steamPrompt, setSteamPrompt] = useState<string | null>(null);
  const [rowNote, setRowNote] = useState<{ id: string; text: string } | null>(null);
  const [logs, setLogs] = useState<string[] | null>(null);
  const [notice, showNotice] = useNotice();
  const reqIdRef = useRef(0);

  const run = useCallback(async () => {
    const reqId = ++reqIdRef.current;
    setRunning(true);
    try {
      const next = await runHealthCheck(includeServer);
      if (reqId === reqIdRef.current) {
        onReport(next);
        setSteamPrompt(null);
        setRowNote(null);
      }
    } catch {
      if (reqId === reqIdRef.current) {
        showNotice('The health check did not finish. Try again.');
      }
    } finally {
      if (reqId === reqIdRef.current) {
        setRunning(false);
      }
    }
  }, [includeServer, onReport, showNotice]);

  useEffect(() => {
    if (!report) void run();
    // Run once, on the first visit, only when App has no report yet.
  }, []);

  const loadLogs = useCallback(async () => {
    try {
      setLogs(await getRecentLogs(200));
    } catch {
      setLogs([]);
    }
  }, []);

  const fix = async (check: HealthCheckItem, autoRestartSteam = false) => {
    if (!check.fixAction || running || fixing !== null) return;
    const reqId = ++reqIdRef.current;
    setFixing(check.id);
    try {
      const res = await runHealthRemediation(check.fixAction, autoRestartSteam, includeServer);
      if (reqId === reqIdRef.current) {
        onReport(res.report);
      }
      if (res.needsSteamRestart) {
        setSteamPrompt(check.id);
      } else {
        setSteamPrompt(null);
        const updatedCheck = res.report.checks.find((item) => item.id === check.id);
        const stillNeedsAttention = Boolean(updatedCheck && updatedCheck.status !== 'pass');
        setRowNote({
          id: check.id,
          text: res.ok
            ? (stillNeedsAttention && res.message ? res.message : 'Fixed.')
            : (res.message || 'That did not work. Technical details below say why.'),
        });
        if (check.fixAction === 'clear_quarantine') {
          onWardrobeRefresh();
        }
        if (
          check.fixAction === 'setup_steam' ||
          check.fixAction === 'install_winfsp' ||
          check.fixAction === 'sync_bundle' ||
          check.fixAction === 'repair_gameinfo'
        ) {
          await onStatusRefresh();
        }
      }
    } catch (err) {
      const detail = err instanceof Error ? err.message : typeof err === 'string' ? err : '';
      setRowNote({
        id: check.id,
        text: detail ? `Could not finish: ${detail}` : 'That did not work. Technical details below say why.',
      });
    } finally {
      setFixing(null);
    }
  };

  const checks = report ? [...report.checks].sort((a, b) => ORDER[a.status] - ORDER[b.status]) : [];
  const liveDirectMode = Boolean(status?.agentRunning && status.mountMode === 'direct');
  const liveAgentVersion = status?.agentVersion?.trim() || 'unknown';
  const liveStaleAgent = Boolean(
    status?.agentRunning &&
      appVersion &&
      status.agentVersion !== null &&
      status.agentVersion.trim() !== appVersion,
  );
  const hasLiveRuntimeCheck = checks.some((c) => c.id === 'live_runtime' && c.status !== 'pass');
  const liveAlertCount = !hasLiveRuntimeCheck && (liveDirectMode || liveStaleAgent) ? 1 : 0;
  const problems = checks.filter((c) => c.status !== 'pass').length + liveAlertCount;
  const serverChecked = checks.some((c) => c.id === 'network_server' || c.id === 'sync_relay');
  const verdict = !report
    ? 'Checking\u2026'
    : problems === 0
      ? (serverChecked ? 'Health checks passed' : 'Local checks passed')
      : problems === 1
        ? '1 item needs attention'
        : `${problems} items need attention`;

  const liveBannerText =
    liveDirectMode && liveStaleAgent
      ? `Deadlock is running an older Glamour agent (v${liveAgentVersion} vs v${appVersion}) in static local-only mode. Update game files, install or repair WinFsp, and restart Deadlock.`
      : liveDirectMode
        ? 'Deadlock is running in static local-only mode. Other players\u2019 mods cannot load until WinFsp (or FUSE3) live mounting is active.'
        : liveStaleAgent
          ? `Deadlock is running an older Glamour agent (v${liveAgentVersion} vs v${appVersion}). Sync game files and restart Deadlock.`
          : null;

  return (
    <div className="screen" data-view="health">
      <div className="page">
        <section className="card verdict" data-tone={!report ? 'pending' : problems === 0 ? 'ready' : 'attention'}>
          <span className="verdict-emblem" aria-hidden="true">
            {!report ? (
              <RefreshCw strokeWidth={1.75} />
            ) : problems === 0 ? (
              <ShieldCheck strokeWidth={1.75} />
            ) : (
              <TriangleAlert strokeWidth={1.75} />
            )}
          </span>
          <div className="verdict-text">
            <h1 className="screen-title">{verdict}</h1>
            <p className="muted">
              {!report
                ? 'Checking Deadlock, Steam, and your mod setup\u2026'
                : problems === 0
                  ? (serverChecked
                      ? 'Glamour can reach the sync server.'
                      : 'Turn on “Include server check” and run again to check connectivity.')
                  : 'Each one below says what is wrong and how to fix it.'}
            </p>
          </div>
          <div className="verdict-actions">
            <button
              type="button"
              className="btn btn-primary"
              onClick={() => void run()}
              disabled={running || fixing !== null}
              data-run-health=""
            >
              <RefreshCw strokeWidth={1.75} />
              {running ? 'Checking' : 'Run health check'}
            </button>
            <span className="toggle-inline">
              <Switch
                checked={includeServer}
                disabled={running || fixing !== null}
                onChange={setIncludeServer}
                label="Include server check"
              />
              Include server check
            </span>
          </div>
        </section>
        {liveBannerText && !hasLiveRuntimeCheck ? (
          <p className="notice" style={{ marginTop: 14 }} role="status" data-live-runtime-warning="">
            {liveBannerText}
          </p>
        ) : null}
        {notice ? (
          <p className="notice" style={{ marginTop: 14 }} role="status">
            {notice}
          </p>
        ) : null}

        {report ? (
          <ul className="card check-list">
            {checks.map((c) => (
              <li key={c.id} className="check-row" data-status={c.status}>
                <span className="check-emblem" aria-hidden="true">
                  {c.status === 'pass' ? <Check strokeWidth={2.5} /> : <TriangleAlert strokeWidth={2} />}
                </span>
                <div className="check-text">
                  <div className="check-name">{checkName(c)}</div>
                  <div className="check-summary">{checkSentence(c)}</div>
                </div>
                {c.fixAction && (c.status !== 'pass' || c.fixAction === 'clear_quarantine') ? (
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={() => void fix(c)}
                    disabled={running || fixing !== null}
                  >
                    {fixing === c.id ? (c.fixAction === 'install_winfsp' ? 'Installing' : 'Fixing') : fixLabel(c)}
                  </button>
                ) : (
                  <span />
                )}
                {steamPrompt === c.id && c.status !== 'pass' ? (
                  <div className="check-fix-prompt">
                    Steam is open. Close it briefly so Glamour can finish?
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      onClick={() => void fix(c, true)}
                      disabled={running || fixing !== null}
                    >
                      Restart Steam &amp; finish
                    </button>
                  </div>
                ) : rowNote?.id === c.id ? (
                  <div className="check-fix-prompt">{rowNote.text}</div>
                ) : null}
              </li>
            ))}
          </ul>
        ) : null}

        <div className="card tech">
          <Disclosure
            label="Technical details & logs"
            dataAttr="tech"
            onOpenChange={(open) => {
              if (open) void loadLogs();
            }}
          >
            <div className="tech-actions">
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                disabled={!report}
                onClick={async () => {
                  if (!report) return;
                  try {
                    await copyText(report.redactedText);
                    showNotice('Diagnostic report copied.');
                  } catch {
                    showNotice('Could not copy diagnostic report.');
                  }
                }}
              >
                <Copy strokeWidth={1.75} />
                Copy diagnostic report
              </button>
              <button type="button" className="btn btn-ghost btn-sm" onClick={() => void loadLogs()}>
                <RefreshCw strokeWidth={1.75} />
                Refresh logs
              </button>
            </div>
            {report ? (
              <>
                <p className="mono-label">Checks</p>
                <pre className="mono mono-block">{report.redactedText}</pre>
              </>
            ) : null}
            <p className="mono-label">Recent log</p>
            <pre className="mono mono-block" data-logs="">
              {logs === null ? 'Loading\u2026' : logs.length === 0 ? 'No log lines yet.' : logs.join('\n')}
            </pre>
          </Disclosure>
        </div>
      </div>
    </div>
  );
}
