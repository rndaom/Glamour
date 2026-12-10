import { useEffect, useRef } from 'react';
import { HeartPulse, Play, Settings2, Shirt, type LucideIcon } from 'lucide-react';

export type ScreenId = 'play' | 'mods' | 'health' | 'settings';
export type StatusTone = 'live' | 'ready' | 'attention';

export const SCREENS: ReadonlyArray<{ id: ScreenId; label: string; icon: LucideIcon }> = [
  { id: 'play', label: 'Play', icon: Play },
  { id: 'mods', label: 'Mods', icon: Shirt },
  { id: 'health', label: 'Health', icon: HeartPulse },
  { id: 'settings', label: 'Settings', icon: Settings2 },
];

interface SidebarProps {
  screen: ScreenId;
  open: boolean;
  tone: StatusTone;
  statusText: string;
  onNavigate: (screen: ScreenId) => void;
  onOpenChange: (open: boolean) => void;
}

/**
 * A 64px rail that never reflows the stage. The 232px panel is a separate overlay that
 * slides over it with a transform, mirroring the rail's icons so it reads as one surface.
 */
export function Sidebar({ screen, open, tone, statusText, onNavigate, onOpenChange }: SidebarProps) {
  const panelRef = useRef<HTMLDivElement>(null);
  const markRef = useRef<HTMLButtonElement>(null);
  const wasOpen = useRef(open);

  useEffect(() => {
    if (open) {
      panelRef.current?.querySelector<HTMLButtonElement>('[aria-current="page"]')?.focus({ preventScroll: true });
    } else if (wasOpen.current && panelRef.current?.contains(document.activeElement)) {
      markRef.current?.focus({ preventScroll: true });
    }
    wasOpen.current = open;
  }, [open]);

  const go = (id: ScreenId) => {
    onNavigate(id);
    onOpenChange(false);
  };

  return (
    <>
      <nav className="rail" aria-label="Main">
        <button
          ref={markRef}
          type="button"
          className="rail-mark"
          data-sidebar-toggle=""
          aria-label="Open menu"
          aria-expanded={open}
          title="Open menu  ["
          onClick={() => onOpenChange(!open)}
        >
          <img src="/glamour-mark-32.png" srcSet="/glamour-mark-32.png 1x, /glamour-mark-64.png 2x" alt="" width={32} height={32} />
        </button>
        <div className="rail-nav">
          {SCREENS.map(({ id, label, icon: Icon }) => (
            <button
              key={id}
              type="button"
              className="rail-item"
              data-nav={id}
              aria-label={label}
              title={label}
              aria-current={screen === id ? 'page' : undefined}
              onClick={() => go(id)}
            >
              <Icon strokeWidth={1.75} />
            </button>
          ))}
        </div>
        <div className="rail-foot" title={statusText}>
          <span className="status-dot" data-tone={tone} role="img" aria-label={statusText} />
        </div>
      </nav>

      <div className="side-scrim" data-open={open ? '' : undefined} onClick={() => onOpenChange(false)} />

      <div
        ref={panelRef}
        className="side-panel"
        data-open={open ? '' : undefined}
        aria-hidden={!open}
        inert={!open}
      >
        <button type="button" className="rail-mark" aria-label="Close menu" onClick={() => onOpenChange(false)}>
          <img src="/glamour-mark-32.png" srcSet="/glamour-mark-32.png 1x, /glamour-mark-64.png 2x" alt="" width={32} height={32} />
          <span className="panel-label panel-wordmark">Glamour</span>
        </button>
        <div className="rail-nav">
          {SCREENS.map(({ id, label, icon: Icon }) => (
            <button
              key={id}
              type="button"
              className="rail-item"
              aria-current={screen === id ? 'page' : undefined}
              onClick={() => go(id)}
            >
              <Icon strokeWidth={1.75} />
              <span className="panel-label">{label}</span>
            </button>
          ))}
        </div>
        <div className="rail-foot">
          <span className="status-dot" data-tone={tone} />
          <span className="panel-label panel-status">{statusText}</span>
        </div>
      </div>
    </>
  );
}
