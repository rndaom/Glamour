import type { PanoramaDollar, PanoramaPanel, PanoramaStyle } from '../src/panorama';

export class MockPanel implements PanoramaPanel {
  id: string;
  paneltype: string;
  text = '';
  visible = true;
  hittest = true;
  hittestchildren = true;
  acceptsfocus = true;
  acceptsinput = false;
  heroid?: number;
  actuallayoutheight = 0;
  actualuiscale_y = 1;
  style: PanoramaStyle = {};

  parent: MockPanel | null = null;
  children: MockPanel[] = [];
  classes = new Set<string>();
  events = new Map<string, () => void>();
  attrs = new Map<string, string>();
  urls: string[] = [];
  imageSrc = '';
  imageScaling = '';
  maxChars?: number;
  scrollToTopCount = 0;
  valid = true;
  private onLoadLayout?: (host: MockPanel, layoutPath: string) => boolean;
  private onDeleteAsync?: (panel: MockPanel) => void;

  constructor(
    paneltype: string,
    id = '',
    onLoadLayout?: (host: MockPanel, layoutPath: string) => boolean,
    onDeleteAsync?: (panel: MockPanel) => void,
  ) {
    this.paneltype = paneltype;
    this.id = id;
    this.onLoadLayout = onLoadLayout;
    this.onDeleteAsync = onDeleteAsync;
  }

  IsValid(): boolean {
    return this.valid;
  }

  GetParent(): PanoramaPanel | null {
    return this.parent;
  }

  GetChildCount(): number {
    return this.children.length;
  }

  GetChild(index: number): PanoramaPanel | null {
    return this.children[index] ?? null;
  }

  appendChild(child: MockPanel): MockPanel {
    if (child.parent) {
      child.parent.children = child.parent.children.filter((c) => c !== child);
    }
    child.parent = this;
    this.children.push(child);
    return child;
  }

  FindChildTraverse(id: string): PanoramaPanel | null {
    for (const c of this.children) {
      if (!c.valid) continue;
      if (c.id === id) return c;
      const deep = c.FindChildTraverse(id);
      if (deep) return deep;
    }
    return null;
  }

  FindChildrenWithClassTraverse(className: string): PanoramaPanel[] {
    const out: MockPanel[] = [];
    const walk = (node: MockPanel): void => {
      for (const c of node.children) {
        if (!c.valid) continue;
        if (c.classes.has(className)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }

  BHasClass(className: string): boolean {
    return this.classes.has(className);
  }

  AddClass(className: string): void {
    this.classes.add(className);
  }

  RemoveClass(className: string): void {
    this.classes.delete(className);
  }

  SetHasClass(className: string, hasClass: boolean): void {
    if (hasClass) this.classes.add(className);
    else this.classes.delete(className);
  }

  SetPanelEvent(eventName: string, handler: () => void): void {
    this.events.set(eventName, handler);
  }

  trigger(eventName: string): void {
    const fn = this.events.get(eventName);
    if (fn) fn();
  }

  BLoadLayout(layoutPath: string): boolean {
    if (this.onLoadLayout) return this.onLoadLayout(this, layoutPath);
    return true;
  }

  RemoveAndDeleteChildren(): void {
    for (const c of this.children) {
      c.valid = false;
      c.parent = null;
    }
    this.children = [];
  }

  destroyNow(): void {
    const invalidateTree = (node: MockPanel): void => {
      node.valid = false;
      for (const child of node.children) {
        invalidateTree(child);
      }
      node.children = [];
    };
    invalidateTree(this);
    if (this.parent) {
      this.parent.children = this.parent.children.filter((c) => c !== this);
      this.parent = null;
    }
  }

  DeleteAsync(): void {
    if (this.onDeleteAsync) {
      this.onDeleteAsync(this);
      return;
    }
    this.destroyNow();
  }

  MoveChildBefore(child: PanoramaPanel, target: PanoramaPanel): void {
    const c = child as MockPanel;
    const t = target as MockPanel;
    const ci = this.children.indexOf(c);
    const ti = this.children.indexOf(t);
    if (ci < 0 || ti < 0 || ci === ti) return;
    this.children.splice(ci, 1);
    const newTi = this.children.indexOf(t);
    this.children.splice(newTi, 0, c);
  }

  GetAttributeString(name: string, defaultValue: string): string {
    return this.attrs.has(name) ? (this.attrs.get(name) as string) : defaultValue;
  }

  SetAttributeString(name: string, value: string): void {
    this.attrs.set(name, value);
  }

  SetMaxChars(maxChars: number): void {
    this.maxChars = maxChars;
  }

  SetURL(url: string): void {
    this.urls.push(url);
  }

  SetImage(src: string): void {
    this.imageSrc = src;
  }

  SetScaling(mode: string): void {
    this.imageScaling = mode;
  }

  ScrollToTop(): void {
    this.scrollToTopCount += 1;
  }
}

export interface ScheduledJob {
  id: number;
  delay: number;
  cb: () => void;
  cancelled: boolean;
}

export interface MockPanoramaEnvOptions {
  deferDeleteAsync?: boolean;
}

export interface MockPanoramaEnv {
  api: PanoramaDollar;
  hudRoot: MockPanel;
  contextPanel: MockPanel;
  escapeMenu: MockPanel;
  subOptions: MockPanel;
  settingsRow: MockPanel;
  topBar: MockPanel;
  dispatched: Array<{ eventName: string; args: unknown[] }>;
  scheduled: ScheduledJob[];
  emitHtmlTitle: (panel: PanoramaPanel, title: string) => void;
  emitGlobalClass: (className: string) => void;
  unhandledHandlerCount: (eventName: string) => number;
  flushScheduled: () => void;
  flushDeferredDeletes: () => void;
}

export function populateSynclockDrawerLayout(
  host: MockPanel,
  onDeleteAsync?: (panel: MockPanel) => void,
): boolean {
  const mk = (type: string, id: string, parent: MockPanel): MockPanel =>
    parent.appendChild(new MockPanel(type, id, undefined, onDeleteAsync));

  const overlay = mk('Panel', '', host);
  mk('Panel', 'SynclockBackdrop', overlay);
  const drawer = mk('Panel', 'SynclockDrawer', overlay);
  const inner = mk('Panel', 'SynclockInner', drawer);
  const head = mk('Panel', 'SynclockHead', inner);
  mk('Label', 'SynclockTitle', head).text = 'SYNCLOCK';
  mk('Button', 'SynclockClose', head);
  const off = mk('Panel', 'SynclockOfflineBanner', inner);
  mk('Panel', 'SynclockOfflineGem', off);
  mk('Label', 'SynclockOfflineText', off).text =
    'Agent offline — launch via Steam Launch Options';
  const retry = mk('Button', 'SynclockRetryBtn', off);
  mk('Label', 'SynclockRetryLabel', retry).text = 'Retry';
  mk('Panel', 'SynclockTabs', inner);
  mk('Panel', 'SynclockBodies', inner);
  const foot = mk('Panel', 'SynclockFoot', inner);
  mk('Panel', 'SynclockStatusGem', foot);
  mk('Label', 'SynclockStatusText', foot).text = 'Agent offline';
  mk('Label', 'SynclockGenLabel', foot);
  return true;
}

export function createMockPanoramaEnv(options: MockPanoramaEnvOptions = {}): MockPanoramaEnv {
  const deferredDeletes: MockPanel[] = [];
  const onDeleteAsync = options.deferDeleteAsync
    ? (panel: MockPanel): void => {
        if (!deferredDeletes.includes(panel)) {
          deferredDeletes.push(panel);
        }
      }
    : undefined;

  const onLoadLayout = (host: MockPanel, layoutPath: string): boolean => {
    if (layoutPath.includes('synclock_drawer.xml')) {
      return populateSynclockDrawerLayout(host, onDeleteAsync);
    }
    return true;
  };

  const hudRoot = new MockPanel('CitadelHud', 'Hud', onLoadLayout, onDeleteAsync);
  const hudCore = hudRoot.appendChild(new MockPanel('Panel', 'HudCore', onLoadLayout, onDeleteAsync));
  const contextPanel = hudCore.appendChild(
    new MockPanel('CitadelHudPersonalBest', 'PersonalBest', onLoadLayout, onDeleteAsync),
  );
  const topBar = hudCore.appendChild(
    new MockPanel('CitadelHudTopBar', 'TopBar', onLoadLayout, onDeleteAsync),
  );

  const escapeMenu = hudRoot.appendChild(
    new MockPanel('CitadelHudEscapeMenu', 'EscapeMenu', onLoadLayout, onDeleteAsync),
  );
  const subOptions = escapeMenu.appendChild(
    new MockPanel('Panel', 'SubOptions', onLoadLayout, onDeleteAsync),
  );
  const feedbackRow = subOptions.appendChild(
    new MockPanel('Panel', '', onLoadLayout, onDeleteAsync),
  );
  feedbackRow.AddClass('FeedbackRow');
  const settingsRow = subOptions.appendChild(
    new MockPanel('Panel', '', onLoadLayout, onDeleteAsync),
  );
  settingsRow.AddClass('SettingsRow');
  subOptions.appendChild(new MockPanel('Button', 'quit', onLoadLayout, onDeleteAsync));

  const dispatched: Array<{ eventName: string; args: unknown[] }> = [];
  const scheduled: ScheduledJob[] = [];
  let nextScheduleId = 1;
  let nextUnhandledId = 1;
  const htmlTitleHandlers = new Map<PanoramaPanel, Array<(...args: unknown[]) => void>>();
  const unhandledHandlers = new Map<
    string,
    Array<{ id: number; handler: (...args: unknown[]) => void }>
  >();

  const api: PanoramaDollar = {
    GetContextPanel: () => contextPanel,
    CreatePanel: (panelType, parent, id) => {
      const p = new MockPanel(panelType, id, onLoadLayout, onDeleteAsync);
      (parent as MockPanel).appendChild(p);
      return p;
    },
    Schedule: (delaySeconds, callback) => {
      const job: ScheduledJob = {
        id: nextScheduleId++,
        delay: delaySeconds,
        cb: callback,
        cancelled: false,
      };
      scheduled.push(job);
      return job.id;
    },
    CancelScheduled: (handle) => {
      const id = Number(handle);
      for (const job of scheduled) {
        if (job.id === id) job.cancelled = true;
      }
    },
    DispatchEvent: (eventName, ...args) => {
      dispatched.push({ eventName, args });
    },
    RegisterEventHandler: (eventName, panel, handler) => {
      if (eventName === 'HTMLTitle') {
        const list = htmlTitleHandlers.get(panel) ?? [];
        list.push(handler);
        htmlTitleHandlers.set(panel, list);
      }
    },
    RegisterForUnhandledEvent: (eventName, handler) => {
      const id = nextUnhandledId++;
      const list = unhandledHandlers.get(eventName) ?? [];
      list.push({ id, handler });
      unhandledHandlers.set(eventName, list);
      return id;
    },
    UnregisterForUnhandledEvent: (eventName, handlerId) => {
      const list = unhandledHandlers.get(eventName);
      if (!list) return;
      unhandledHandlers.set(
        eventName,
        list.filter((entry) => entry.id !== handlerId),
      );
    },
    Msg: () => {},
  };

  return {
    api,
    hudRoot,
    contextPanel,
    escapeMenu,
    subOptions,
    settingsRow,
    topBar,
    dispatched,
    scheduled,
    emitHtmlTitle: (panel, title) => {
      const list = htmlTitleHandlers.get(panel) ?? [];
      for (const fn of list) fn(panel, title);
    },
    emitGlobalClass: (className) => {
      const list = unhandledHandlers.get('GlobalClassChanged') ?? [];
      for (const entry of list.slice()) entry.handler(className);
    },
    unhandledHandlerCount: (eventName) => (unhandledHandlers.get(eventName) ?? []).length,
    flushScheduled: () => {
      const pending = scheduled.splice(0, scheduled.length);
      for (const job of pending) {
        if (!job.cancelled) job.cb();
      }
    },
    flushDeferredDeletes: () => {
      const pending = deferredDeletes.splice(0, deferredDeletes.length);
      for (const panel of pending) {
        panel.destroyNow();
      }
    },
  };
}
