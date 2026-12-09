import { useCallback, useEffect, useState } from 'react';
import { Copy, RefreshCw } from 'lucide-react';
import {
  copyText,
  getRecentLogs,
  runHealthCheck,
  runHealthRemediation,
  type HealthCheckItem,
  type HealthCheckReport,
  type LiveRuntimeStatus,
} from '../lib/ipc';
import { FIX_LABEL, checkName, checkSentence } from './copy';
import { Disclosure, Switch, useNotice } from './ui';

interface HealthViewProps {
  report: HealthCheckReport | null;
  onReport: (report: HealthCheckReport) => void;
  onStatusRefresh: () => Promise<LiveRuntimeStatus | null>;
}

const ORDER: Record<string, number> = { fail: 0, warn: 1, pass: 2 };

export function HealthView({ report, onReport, onStatusRefresh }: HealthViewProps) {
  const [running, setRunning] = useState(false);
  const [includeServer, setIncludeServer] = useState(false);
  const [fixing, setFixing] = useState<string | null>(null);
  const [steamPrompt, setSteamPrompt] = useState<string | null>(null);
  const [rowNote, setRowNote] = useState<{ id: string; text: string } | null>(null);
  const [logs, setLogs] = useState<string[] | null>(null);
  const [notice, showNotice] = useNotice();

  const run = useCallback(async () => {
    setRunning(true);
    try {
      onReport(await runHealthCheck(includeServer));
      setRowNote(null);
    } catch {
      showNotice('The health check did not finish. Try again.');
    } finally {
      setRunning(false);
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
    if (!check.fixAction) return;
    setFixing(check.id);
    try {
      const res = await runHealthRemediation(check.fixAction, autoRestartSteam);
      onReport(res.report);
      if (res.needsSteamRestart) {
        setSteamPrompt(check.id);
      } else {
        setSteamPrompt(null);
        setRowNote({
          id: check.id,
          text: res.ok ? 'Fixed.' : 'That did not work. Technical details below say why.',
        });
        if (check.fixAction === 'setup_steam') await onStatusRefresh();
      }
    } catch {
      setRowNote({ id: check.id, text: 'That did not work. Technical details below say why.' });
    } finally {
      setFixing(null);
    }
  };

  const checks = report ? [...report.checks].sort((a, b) => ORDER[a.status] - ORDER[b.status]) : [];
  const problems = checks.filter((c) => c.status !== 'pass').length;
  const verdict = !report
    ? 'Checking\u2026'
    : problems === 0
      ? 'Everything looks ready'
      : problems === 1
        ? '1 item needs attention'
        : `${problems} items need attention`;

  return (
    <div className="screen" data-view="health">
      <div className="column">
        <h1 className="screen-title">{verdict}</h1>
        <p className="muted" style={{ margin: '10px 0 0' }}>
          {problems === 0
            ? 'Deadlock, Steam and your mods are set up the way Glamour needs.'
            : 'Each one below says what is wrong and how to fix it.'}
        </p>

        <div className="health-actions">
          <button type="button" className="btn btn-primary" onClick={() => void run()} disabled={running} data-run-health="">
            {running ? 'Checking' : 'Run health check'}
          </button>
          <span className="toggle-inline">
            <Switch checked={includeServer} onChange={setIncludeServer} label="Include server check" />
            Include server check
          </span>
        </div>
        {notice ? (
          <p className="notice" style={{ marginTop: 16 }} role="status">
            {notice}
          </p>
        ) : null}

        {report ? (
          <ul className="check-list">
            {checks.map((c) => (
              <li key={c.id} className="check-row" data-status={c.status}>
                <span className="status-dot" />
                <div>
                  <div className="check-name">{checkName(c)}</div>
                  <div className="check-summary">{checkSentence(c)}</div>
                </div>
                {c.fixAction && c.status !== 'pass' ? (
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={() => void fix(c)}
                    disabled={fixing !== null}
                  >
                    {fixing === c.id ? 'Fixing' : (FIX_LABEL[c.fixAction] ?? 'Fix')}
                  </button>
                ) : (
                  <span />
                )}
                {steamPrompt === c.id ? (
                  <div className="check-fix-prompt">
                    Steam is open. Close it briefly so Glamour can finish?
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      onClick={() => void fix(c, true)}
                      disabled={fixing !== null}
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

        <div className="tech">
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
                  await copyText(report.redactedText);
                  showNotice('Diagnostic report copied.');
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
