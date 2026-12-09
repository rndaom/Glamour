// Ambient type definitions for Valve Source 2 Panorama JS (Deadlock / Citadel).

export interface PanoramaStyle {
  visibility?: string;
  opacity?: string;
  width?: string;
  height?: string;
  marginTop?: string;
  marginBottom?: string;
  marginLeft?: string;
  marginRight?: string;
  padding?: string;
  border?: string;
  borderRadius?: string;
  backgroundColor?: string;
  color?: string;
  fontSize?: string;
  letterSpacing?: string;
  verticalAlign?: string;
  horizontalAlign?: string;
  flowChildren?: string;
  overflow?: string;
  ignoreParentFlow?: string;
  [prop: string]: string | undefined;
}

export interface PanoramaPanel {
  id: string;
  paneltype?: string;
  text?: string;
  visible?: boolean;
  hittest?: boolean;
  hittestchildren?: boolean;
  acceptsfocus?: boolean;
  acceptsinput?: boolean;
  heroid?: number;
  actuallayoutheight?: number;
  actualuiscale_y?: number;
  style: PanoramaStyle;
  IsValid?(): boolean;
  GetParent(): PanoramaPanel | null;
  GetChildCount(): number;
  GetChild(index: number): PanoramaPanel | null;
  FindChildTraverse(id: string): PanoramaPanel | null;
  FindChildrenWithClassTraverse?(className: string): PanoramaPanel[];
  BHasClass(className: string): boolean;
  AddClass(className: string): void;
  RemoveClass?(className: string): void;
  SetHasClass(className: string, hasClass: boolean): void;
  SetPanelEvent(eventName: string, handler: () => void): void;
  BLoadLayout(layoutPath: string, clearExisting: boolean, partial: boolean): boolean;
  RemoveAndDeleteChildren?(): void;
  DeleteAsync(delaySeconds: number): void;
  MoveChildBefore?(child: PanoramaPanel, target: PanoramaPanel): void;
  GetPositionWithinWindow?(): { x: number; y: number } | null;
  GetAttributeString?(name: string, defaultValue: string): string;
  SetAttributeString?(name: string, value: string): void;
  SetMaxChars?(maxChars: number): void;
  SetURL?(url: string): void;
  SetImage?(src: string): void;
  SetScaling?(mode: string): void;
  ScrollToTop?(): void;
  __SynclockStore?: Record<string, unknown>;
}

export interface PanoramaScheduleHandle {
  readonly __brand?: unique symbol;
}

export interface PanoramaDollar {
  GetContextPanel(): PanoramaPanel;
  CreatePanel(panelType: string, parent: PanoramaPanel, id: string): PanoramaPanel;
  Schedule(delaySeconds: number, callback: () => void): PanoramaScheduleHandle | number;
  CancelScheduled(handle: PanoramaScheduleHandle | number): void;
  DispatchEvent(eventName: string, ...args: unknown[]): void;
  RegisterEventHandler(eventName: string, panel: PanoramaPanel, handler: (...args: unknown[]) => void): void;
  RegisterForUnhandledEvent(eventName: string, handler: (...args: unknown[]) => void): number | void;
  UnregisterForUnhandledEvent?(eventName: string, handlerId: number): void;
  Msg(message: string): void;
  Warning?(message: string): void;
}

export interface SynclockRuntimeConfig {
  bridgeUrl?: string;
  port?: number;
  token?: string;
}

declare global {
  // Panorama injected global `$`
  // eslint-disable-next-line no-var
  var $: PanoramaDollar;
  // eslint-disable-next-line no-var
  var GameUI: { CustomUIConfig?(): Record<string, unknown> } | undefined;
  // eslint-disable-next-line no-var
  var SynclockConfig: SynclockRuntimeConfig | undefined;
}
