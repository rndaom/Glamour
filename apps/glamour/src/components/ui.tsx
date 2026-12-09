import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { Check, ChevronRight } from 'lucide-react';
import { getHeroPortraitDataUrl } from '../lib/ipc';

export function Switch({
  checked,
  onChange,
  label,
  disabled,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  label: string;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      className="switch"
      disabled={disabled}
      onClick={() => onChange(!checked)}
    />
  );
}

export function SwitchRow({
  label,
  caption,
  checked,
  onChange,
  disabled,
}: {
  label: string;
  caption?: ReactNode;
  checked: boolean;
  onChange: (next: boolean) => void;
  disabled?: boolean;
}) {
  return (
    <div className="setting-row">
      <div>
        <div className="setting-label">{label}</div>
        {caption ? <div className="setting-caption">{caption}</div> : null}
      </div>
      <Switch checked={checked} onChange={onChange} label={label} disabled={disabled} />
    </div>
  );
}

export function Segmented<T extends string>({
  value,
  options,
  onChange,
  label,
}: {
  value: T;
  options: ReadonlyArray<{ value: T; label: string }>;
  onChange: (next: T) => void;
  label: string;
}) {
  return (
    <div className="segmented" role="radiogroup" aria-label={label}>
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          role="radio"
          aria-checked={o.value === value}
          className="choice"
          onClick={() => onChange(o.value)}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

export function Checkbox({
  checked,
  onChange,
  children,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      role="checkbox"
      aria-checked={checked}
      className="check-box"
      onClick={() => onChange(!checked)}
    >
      <span className="check-box-mark">{checked ? <Check strokeWidth={3} /> : null}</span>
      {children}
    </button>
  );
}

export function Disclosure({
  label,
  defaultOpen = false,
  onOpenChange,
  children,
  dataAttr,
}: {
  label: string;
  defaultOpen?: boolean;
  onOpenChange?: (open: boolean) => void;
  children: ReactNode;
  dataAttr?: string;
}) {
  const [open, setOpen] = useState(defaultOpen);
  return (
    <div>
      <button
        type="button"
        className="disclosure-toggle"
        aria-expanded={open}
        data-disclosure={dataAttr}
        onClick={() => {
          const next = !open;
          setOpen(next);
          onOpenChange?.(next);
        }}
      >
        <ChevronRight strokeWidth={1.75} />
        {label}
      </button>
      {open ? <div className="disclosure-body">{children}</div> : null}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Hero portraits: lazy, cached, with a flat bone-on-ink monogram fallback.
// ---------------------------------------------------------------------------

const portraitCache = new Map<string, Promise<string | null>>();

function loadPortrait(slug: string): Promise<string | null> {
  let pending = portraitCache.get(slug);
  if (!pending) {
    pending = getHeroPortraitDataUrl(slug)
      .then((url) => {
        // Only real raster portraits are shown. Vector placeholders (the browser
        // preview's ornate frames) fall back to the flat monogram instead.
        if (!url || url.startsWith('data:image/svg')) return null;
        return url;
      })
      .catch(() => null);
    portraitCache.set(slug, pending);
  }
  return pending;
}

function initials(name: string): string {
  const parts = name.split(/\s+/).filter(Boolean);
  if (parts.length >= 2) return (parts[0][0] + parts[1][0]).toUpperCase();
  return name.slice(0, 2).toUpperCase();
}

export function HeroPortrait({ slug, name }: { slug: string; name: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const [url, setUrl] = useState<string | null>(null);
  const [loaded, setLoaded] = useState(false);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    let cancelled = false;
    const start = () => {
      void loadPortrait(slug).then((u) => {
        if (!cancelled) setUrl(u);
      });
    };
    if (typeof IntersectionObserver === 'undefined') {
      start();
      return () => {
        cancelled = true;
      };
    }
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) {
          io.disconnect();
          start();
        }
      },
      { rootMargin: '200px' },
    );
    io.observe(el);
    return () => {
      cancelled = true;
      io.disconnect();
    };
  }, [slug]);

  return (
    <div className="portrait" ref={ref}>
      {url ? (
        <img
          src={url}
          alt=""
          decoding="async"
          data-loaded={loaded ? '' : undefined}
          onLoad={() => setLoaded(true)}
          onError={() => setUrl(null)}
        />
      ) : (
        <span className="monogram" aria-hidden="true">
          {initials(name)}
        </span>
      )}
    </div>
  );
}

/** A short-lived quiet line, e.g. "Copied." */
export function useNotice(timeoutMs = 4500) {
  const [notice, setNotice] = useState<string | null>(null);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const show = useCallback(
    (text: string) => {
      window.clearTimeout(timer.current);
      setNotice(text);
      timer.current = window.setTimeout(() => setNotice(null), timeoutMs);
    },
    [timeoutMs],
  );
  return [notice, show] as const;
}
