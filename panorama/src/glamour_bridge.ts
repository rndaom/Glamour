// Hidden 2x2 CitadelHTMLPanel bridge between Panorama JS and local glamour-agent.
// Because Deadlock strips $.AsyncWebRequest and CHTML::SetURL requires https://,
// this loads bridge-page/bridge.html over HTTPS and relays commands/state via URL hash + HTMLTitle.

import type { PanoramaDollar, PanoramaPanel, PanoramaScheduleHandle, GlamourRuntimeConfig } from './panorama';
import {
  AgentCommand,
  AgentToUiMessage,
  DEFAULT_AGENT_PORT,
  DEFAULT_BRIDGE_URL,
  StateSnapshot,
  createOfflineSnapshot,
  parseAgentMessage,
  serializeCommand,
} from './protocol';

export type BridgeTransport = 'ws' | 'http' | 'offline';

export interface BridgeStatus {
  connected: boolean;
  bridgeReady: boolean;
  transport: BridgeTransport;
  error: string;
  bridgeUrl: string;
  port: number;
}

export interface BridgeConfig {
  bridgeUrl: string;
  port: number;
  token: string;
}

export interface GlamourBridgeOptions {
  api?: PanoramaDollar;
  config?: Partial<BridgeConfig>;
  bootTimeoutSeconds?: number;
  reconnectCooldownSeconds?: number;
}

interface ChunkAssembly {
  total: number;
  received: number;
  parts: (string | undefined)[];
}

type OutboundEntry =
  | { kind: 'cmd'; seq: number; cmdJson: string; unblockHash?: string }
  | { kind: 'reconnect'; seq: number };

const CONFIG_ATTR = 'GlamourBridgeConfig';
const DEFAULT_BOOT_TIMEOUT_S = 6.0;
const MAX_INFLIGHT_CHUNKS = 8;

function retireHtmlPanel(panel: PanoramaPanel | null | undefined): void {
  if (!isPanelValid(panel)) return;
  try {
    panel.id = '';
    panel.visible = false;
    panel.hittest = false;
    panel.style.visibility = 'collapse';
  } catch {
    // ignore panel property errors during teardown
  }
  try {
    panel.DeleteAsync(0);
  } catch {
    // ignore teardown errors
  }
}

function isPanelValid(p: PanoramaPanel | null | undefined): p is PanoramaPanel {
  return !!(p && (!p.IsValid || p.IsValid()));
}

function topPanelOf(p: PanoramaPanel | null | undefined): PanoramaPanel | null {
  let cur: PanoramaPanel | null = p ?? null;
  let last: PanoramaPanel | null = cur;
  let guard = 0;
  while (isPanelValid(cur) && guard++ < 40) {
    last = cur;
    try {
      const parent = cur.GetParent();
      if (!isPanelValid(parent)) break;
      cur = parent;
    } catch {
      break;
    }
  }
  return last;
}

export function isValidHttpsUrl(url: string): boolean {
  const trimmed = url.trim();
  const match = /^https:\/\/([^/\s#:?@]+)(?::(\d{1,5}))?(?:\/[^\s#]*)?$/i.exec(trimmed);
  if (!match) return false;
  const host = match[1];
  if (!host || host === '.' || host === '..') return false;
  if (match[2] !== undefined) {
    const port = Number(match[2]);
    if (!Number.isInteger(port) || port < 1 || port > 65535) return false;
  }
  return true;
}

export function isValidLoopbackPort(port: number): boolean {
  return Number.isInteger(port) && port >= 1024 && port <= 65535;
}

export function resolveBridgeConfig(
  explicit?: Partial<BridgeConfig>,
  hostPanel?: PanoramaPanel | null,
): BridgeConfig {
  let attrCfg: Partial<GlamourRuntimeConfig> = {};
  const top = topPanelOf(hostPanel);
  if (isPanelValid(top) && top.GetAttributeString) {
    try {
      const raw = top.GetAttributeString(CONFIG_ATTR, '');
      if (raw) {
        const parsed = JSON.parse(raw);
        if (parsed && typeof parsed === 'object') attrCfg = parsed;
      }
    } catch {
      // ignore invalid attribute JSON
    }
  }

  const globalCfg: Partial<GlamourRuntimeConfig> =
    typeof GlamourConfig !== 'undefined' && GlamourConfig && typeof GlamourConfig === 'object'
      ? GlamourConfig
      : {};

  const rawUrl =
    explicit?.bridgeUrl ?? globalCfg.bridgeUrl ?? attrCfg.bridgeUrl ?? DEFAULT_BRIDGE_URL;
  const rawPort = explicit?.port ?? globalCfg.port ?? attrCfg.port ?? DEFAULT_AGENT_PORT;
  const rawToken = explicit?.token ?? globalCfg.token ?? attrCfg.token ?? '';

  const bridgeUrl = typeof rawUrl === 'string' && rawUrl.trim() ? rawUrl.trim() : DEFAULT_BRIDGE_URL;
  const portNum = Number(rawPort);
  const port = isValidLoopbackPort(portNum) ? portNum : DEFAULT_AGENT_PORT;
  const token = typeof rawToken === 'string' ? rawToken : '';

  return { bridgeUrl, port, token };
}

export function buildBridgeUrl(
  cfg: BridgeConfig,
  extra?: { seq?: number; cmdJson?: string; op?: 'reconnect' },
): string {
  const parts = [`port=${encodeURIComponent(String(cfg.port))}`];
  if (cfg.token) {
    parts.push(`token=${encodeURIComponent(cfg.token)}`);
  }
  if (extra?.op) {
    parts.push(`op=${encodeURIComponent(extra.op)}`);
  }
  if (typeof extra?.seq === 'number' && extra.seq > 0) {
    parts.push(`seq=${extra.seq}`);
  }
  if (extra?.cmdJson) {
    parts.push(`cmd=${encodeURIComponent(extra.cmdJson)}`);
  }
  return `${cfg.bridgeUrl}#${parts.join('&')}`;
}

export class GlamourBridge {
  private readonly api: PanoramaDollar;
  private readonly explicitConfig?: Partial<BridgeConfig>;
  private readonly bootTimeoutSeconds: number;

  private config: BridgeConfig;
  private hostPanel: PanoramaPanel | null = null;
  private htmlPanel: PanoramaPanel | null = null;
  private bootTimer: PanoramaScheduleHandle | number | null = null;
  private outboundTimer: PanoramaScheduleHandle | number | null = null;

  private bridgeReady = false;
  private transport: BridgeTransport = 'offline';
  private lastError = '';
  private cmdSeq = 1;
  private lastCmdSeq = 0;
  private pendingOutbound: OutboundEntry[] = [];
  private chunks = new Map<number, ChunkAssembly>();

  private state: StateSnapshot = createOfflineSnapshot();
  private stateListeners: Array<(state: StateSnapshot) => void> = [];
  private statusListeners: Array<(status: BridgeStatus) => void> = [];
  private soundGenListeners: Array<(soundGen: number) => void> = [];
  private ackListeners: Array<(ack: { ok: boolean; seq?: number; error?: string; soundGen?: number }) => void> = [];

  constructor(options: GlamourBridgeOptions = {}) {
    this.api = options.api ?? $;
    this.explicitConfig = options.config;
    this.bootTimeoutSeconds = options.bootTimeoutSeconds ?? DEFAULT_BOOT_TIMEOUT_S;
    this.config = resolveBridgeConfig(options.config, null);
  }

  start(hostPanel?: PanoramaPanel | null): boolean {
    const parent = hostPanel ?? this.safeContextPanel();
    if (!isPanelValid(parent)) {
      this.setOffline('No valid Panorama host panel');
      return false;
    }
    this.hostPanel = parent;
    this.config = resolveBridgeConfig(this.explicitConfig, parent);

    if (!isValidHttpsUrl(this.config.bridgeUrl)) {
      this.setOffline('Bridge URL must use https://');
      return false;
    }

    this.mountHtmlPanel(parent);
    return true;
  }

  stop(): void {
    this.clearBootTimer();
    this.clearOutboundTimer();
    this.chunks.clear();
    this.pendingOutbound = [];
    retireHtmlPanel(this.htmlPanel);
    this.htmlPanel = null;
    this.bridgeReady = false;
    this.setOffline('');
  }

  reconnect(): void {
    if (!isPanelValid(this.hostPanel)) {
      this.start();
      return;
    }
    this.config = resolveBridgeConfig(this.explicitConfig, this.hostPanel);
    if (!isValidHttpsUrl(this.config.bridgeUrl)) {
      this.setOffline('Bridge URL must use https://');
      return;
    }

    if (isPanelValid(this.htmlPanel) && this.bridgeReady && typeof this.htmlPanel.SetURL === 'function') {
      const last = this.pendingOutbound[this.pendingOutbound.length - 1];
      if (last && last.kind === 'reconnect') {
        return;
      }
      if (this.enqueueOutbound({ kind: 'reconnect', seq: this.cmdSeq++ })) {
        return;
      }
    }
    this.mountHtmlPanel(this.hostPanel);
  }

  sendCommand(command: AgentCommand): boolean {
    let serialized: string;
    try {
      serialized = serializeCommand(command);
    } catch {
      return false;
    }

    const unblockHash = command.cmd === 'unquarantine_hash' ? command.hash.trim().toLowerCase() : undefined;
    if (unblockHash && !this.state.settings.quarantinedHashes?.includes(unblockHash)) return false;
    const seq = this.cmdSeq++;
    this.lastCmdSeq = seq;
    return this.enqueueOutbound({ kind: 'cmd', seq, cmdJson: serialized, unblockHash });
  }

  getLastCommandSeq(): number {
    return this.lastCmdSeq;
  }

  getState(): StateSnapshot {
    return this.state;
  }

  getStatus(): BridgeStatus {
    return {
      connected: this.state.connected && this.transport !== 'offline',
      bridgeReady: this.bridgeReady,
      transport: this.transport,
      error: this.lastError,
      bridgeUrl: this.config.bridgeUrl,
      port: this.config.port,
    };
  }

  onState(listener: (state: StateSnapshot) => void): () => void {
    this.stateListeners.push(listener);
    return () => {
      this.stateListeners = this.stateListeners.filter((l) => l !== listener);
    };
  }

  onStatus(listener: (status: BridgeStatus) => void): () => void {
    this.statusListeners.push(listener);
    return () => {
      this.statusListeners = this.statusListeners.filter((l) => l !== listener);
    };
  }

  onSoundGen(listener: (soundGen: number) => void): () => void {
    this.soundGenListeners.push(listener);
    return () => {
      this.soundGenListeners = this.soundGenListeners.filter((l) => l !== listener);
    };
  }

  onAck(
    listener: (ack: { ok: boolean; seq?: number; error?: string; soundGen?: number }) => void,
  ): () => void {
    this.ackListeners.push(listener);
    return () => {
      this.ackListeners = this.ackListeners.filter((l) => l !== listener);
    };
  }

  /** Exposed for unit tests and HTMLTitle handler wiring. */
  handleTitle(panel: PanoramaPanel | null, title: string): void {
    if (panel !== this.htmlPanel || typeof title !== 'string') return;

    if (title.startsWith('GLAMOUR_READY:')) {
      this.clearBootTimer();
      this.bridgeReady = true;
      try {
        this.api.Msg('[Glamour] bridge ready');
      } catch {
        // ignore
      }
      this.flushPendingOutbound();
      this.notifyStatus();
      return;
    }

    if (title.startsWith('GLAMOUR_STATUS:')) {
      this.clearBootTimer();
      this.bridgeReady = true;
      const idx = title.indexOf(':', 'GLAMOUR_STATUS:'.length);
      if (idx < 0) return;
      try {
        const parsed = JSON.parse(title.slice(idx + 1)) as {
          wsConnected?: boolean;
          transport?: string;
          error?: string;
        };
        const transport: BridgeTransport =
          parsed.transport === 'ws' || parsed.transport === 'http' ? parsed.transport : 'offline';
        this.transport = transport;
        this.lastError = typeof parsed.error === 'string' ? parsed.error : '';
        if (transport === 'offline') {
          this.chunks.clear();
          if (this.state.connected) {
            this.state = { ...this.state, connected: false };
            this.notifyState();
          }
        } else {
          this.flushPendingOutbound();
        }
        this.notifyStatus();
      } catch {
        // ignore malformed status frame
      }
      return;
    }

    if (title.startsWith('GLAMOUR:1:')) {
      const idx = title.indexOf(':', 'GLAMOUR:1:'.length);
      if (idx < 0) return;
      this.ingestAgentJson(title.slice(idx + 1));
      return;
    }

    if (title.startsWith('GLAMOUR:C:')) {
      this.ingestChunkTitle(title.slice('GLAMOUR:C:'.length));
    }
  }

  private ingestChunkTitle(body: string): void {
    // Format: <msgSeq>:<partIdx>/<partTotal>:<slice>
    const firstColon = body.indexOf(':');
    if (firstColon < 0) return;
    const secondColon = body.indexOf(':', firstColon + 1);
    if (secondColon < 0) return;

    const msgSeq = parseInt(body.slice(0, firstColon), 10);
    const meta = body.slice(firstColon + 1, secondColon);
    const slash = meta.indexOf('/');
    if (slash < 0) return;

    const partIdx = parseInt(meta.slice(0, slash), 10);
    const partTotal = parseInt(meta.slice(slash + 1), 10);
    const slice = body.slice(secondColon + 1);

    if (
      !Number.isInteger(msgSeq) ||
      !Number.isInteger(partIdx) ||
      !Number.isInteger(partTotal) ||
      partTotal <= 0 ||
      partTotal > 256 ||
      partIdx < 0 ||
      partIdx >= partTotal
    ) {
      return;
    }

    let entry = this.chunks.get(msgSeq);
    if (!entry || entry.total !== partTotal) {
      if (this.chunks.size >= MAX_INFLIGHT_CHUNKS) {
        const oldestKey = this.chunks.keys().next().value;
        if (oldestKey !== undefined) this.chunks.delete(oldestKey);
      }
      entry = { total: partTotal, received: 0, parts: new Array<string | undefined>(partTotal) };
      this.chunks.set(msgSeq, entry);
    }

    if (!this.bridgeReady) {
      this.clearBootTimer();
      this.bridgeReady = true;
      this.flushPendingOutbound();
      this.notifyStatus();
    }

    if (entry.parts[partIdx] === undefined) {
      entry.received += 1;
    }
    entry.parts[partIdx] = slice;

    if (entry.received >= entry.total) {
      this.chunks.delete(msgSeq);
      this.ingestAgentJson(entry.parts.join(''));
    }
  }

  private ingestAgentJson(rawJson: string): void {
    const msg: AgentToUiMessage | null = parseAgentMessage(rawJson);
    if (!msg) return;

    const becameReady = !this.bridgeReady;
    if (becameReady) {
      this.clearBootTimer();
      this.bridgeReady = true;
      this.flushPendingOutbound();
    }

    if (msg.type === 'state_snapshot') {
      const wasOffline = !this.state.connected;
      this.state = msg;
      if (msg.connected && this.transport === 'offline') {
        this.transport = 'http';
        this.lastError = '';
      }
      this.notifyState();
      this.notifySoundGen(msg.soundGen);
      if (becameReady || (wasOffline && msg.connected)) {
        this.notifyStatus();
      }
      return;
    }

    if (becameReady) {
      this.notifyStatus();
    }

    if (msg.type === 'sound_gen') {
      this.state = { ...this.state, soundGen: msg.soundGen };
      this.notifySoundGen(msg.soundGen);
      this.notifyState();
      return;
    }

    if (msg.type === 'cmd_ack') {
      if (typeof msg.soundGen === 'number') {
        this.state = { ...this.state, soundGen: msg.soundGen };
        this.notifySoundGen(msg.soundGen);
      }
      this.notifyAck({ ok: msg.ok, seq: msg.seq, error: msg.error, soundGen: msg.soundGen });
      return;
    }

    if (msg.type === 'error') {
      this.lastError = msg.message;
      this.notifyStatus();
    }
  }

  private notifyAck(ack: { ok: boolean; seq?: number; error?: string; soundGen?: number }): void {
    for (const listener of this.ackListeners) {
      try {
        listener(ack);
      } catch {
        // isolate listener errors
      }
    }
  }

  private mountHtmlPanel(parent: PanoramaPanel): void {
    this.clearBootTimer();
    this.clearOutboundTimer();
    this.chunks.clear();
    retireHtmlPanel(this.htmlPanel);
    this.htmlPanel = null;

    // Remove stale panel(s) from prior hot-reload if present.
    try {
      for (let i = 0; i < 8; i++) {
        const stale = parent.FindChildTraverse('GlamourBridgeHtml');
        if (!isPanelValid(stale)) break;
        retireHtmlPanel(stale);
      }
    } catch {
      // ignore
    }

    this.bridgeReady = false;
    this.transport = 'offline';

    try {
      const p = this.api.CreatePanel('CitadelHTMLPanel', parent, 'GlamourBridgeHtml');
      p.hittest = false;
      p.acceptsfocus = false;
      p.style.ignoreParentFlow = 'true';
      p.style.width = '2px';
      p.style.height = '2px';
      p.style.opacity = '0.01';
      this.htmlPanel = p;

      this.api.RegisterEventHandler('HTMLTitle', p, (target: unknown, title: unknown) => {
        this.handleTitle(target as PanoramaPanel, String(title ?? ''));
      });

      if (typeof p.SetURL === 'function') {
        p.SetURL(buildBridgeUrl(this.config));
      } else {
        this.setOffline('CitadelHTMLPanel.SetURL unavailable');
        return;
      }

      this.bootTimer = this.api.Schedule(this.bootTimeoutSeconds, () => {
        this.bootTimer = null;
        if (!this.bridgeReady) {
          try {
            this.api.Msg(`[Glamour] bridge boot timeout (${this.config.bridgeUrl})`);
          } catch {
            // ignore
          }
          this.setOffline('Bridge page unreachable');
        }
      });
    } catch (err) {
      this.htmlPanel = null;
      this.setOffline(String(err));
    }
  }

  private enqueueOutbound(entry: OutboundEntry): boolean {
    if (!isPanelValid(this.htmlPanel) || !this.bridgeReady) {
      // Queue commands while bridge is booting so initial report_roster / request_state are never lost.
      if (this.pendingOutbound.length >= 24) {
        this.pendingOutbound.shift();
      }
      this.pendingOutbound.push(entry);
      return false;
    }

    // Enforce the 50ms SetURL pacing queue for all steady-state commands and reconnects
    // so back-to-back hash updates are never coalesced by CEF.
    if (this.outboundTimer !== null || this.pendingOutbound.length > 0) {
      if (this.pendingOutbound.length >= 24) {
        this.pendingOutbound.shift();
      }
      this.pendingOutbound.push(entry);
      if (this.outboundTimer === null) {
        this.flushPendingOutbound();
      }
      return true;
    }

    const ok = this.writeOutboundToPanel(entry);
    if (ok) {
      this.scheduleOutboundDrain();
    }
    return ok;
  }

  private writeOutboundToPanel(entry: OutboundEntry): boolean {
    if (!isPanelValid(this.htmlPanel) || typeof this.htmlPanel.SetURL !== 'function') {
      return false;
    }
    const seq = entry.seq;
    if (entry.kind === 'cmd' && entry.unblockHash &&
        !this.state.settings.quarantinedHashes?.includes(entry.unblockHash)) {
      // A newer snapshot cleared the block while the command waited for its turn.
      this.notifyAck({ seq, ok: false, error: 'This mod is no longer blocked.' });
      return true;
    }
    try {
      const url =
        entry.kind === 'reconnect'
          ? buildBridgeUrl(this.config, { seq, op: 'reconnect' })
          : buildBridgeUrl(this.config, { seq, cmdJson: entry.cmdJson });
      this.htmlPanel.SetURL(url);
      return true;
    } catch (err) {
      this.lastError = String(err);
      this.notifyStatus();
      return false;
    }
  }

  private flushPendingOutbound(): void {
    if (!this.bridgeReady || !isPanelValid(this.htmlPanel)) return;
    if (this.outboundTimer !== null || this.pendingOutbound.length === 0) return;
    const next = this.pendingOutbound.shift();
    if (next && this.writeOutboundToPanel(next)) {
      this.scheduleOutboundDrain();
    }
  }

  private scheduleOutboundDrain(): void {
    if (this.outboundTimer !== null) return;
    try {
      this.outboundTimer = this.api.Schedule(0.05, () => {
        this.outboundTimer = null;
        if (this.pendingOutbound.length > 0) {
          this.flushPendingOutbound();
        }
      });
    } catch {
      this.outboundTimer = null;
    }
  }

  private clearOutboundTimer(): void {
    if (this.outboundTimer !== null) {
      try {
        this.api.CancelScheduled(this.outboundTimer);
      } catch {
        // ignore
      }
      this.outboundTimer = null;
    }
  }

  private setOffline(error: string): void {
    this.transport = 'offline';
    this.lastError = error;
    if (this.state.connected) {
      this.state = { ...this.state, connected: false };
      this.notifyState();
    }
    this.notifyStatus();
  }

  private clearBootTimer(): void {
    if (this.bootTimer !== null) {
      try {
        this.api.CancelScheduled(this.bootTimer);
      } catch {
        // ignore
      }
      this.bootTimer = null;
    }
  }

  private safeContextPanel(): PanoramaPanel | null {
    try {
      return this.api.GetContextPanel();
    } catch {
      return null;
    }
  }

  private notifyState(): void {
    const snap = this.state;
    for (const listener of this.stateListeners) {
      try {
        listener(snap);
      } catch {
        // isolate listener errors
      }
    }
  }

  private notifyStatus(): void {
    const st = this.getStatus();
    for (const listener of this.statusListeners) {
      try {
        listener(st);
      } catch {
        // isolate listener errors
      }
    }
  }

  private notifySoundGen(soundGen: number): void {
    for (const listener of this.soundGenListeners) {
      try {
        listener(soundGen);
      } catch {
        // isolate listener errors
      }
    }
  }
}
