import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react';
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
  disabled,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  children: ReactNode;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="checkbox"
      aria-checked={checked}
      className="check-box"
      disabled={disabled}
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
  count,
  countTone,
}: {
  label: string;
  count?: number;
  countTone?: 'attention';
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
        {count !== undefined ? (
          <span className="disclosure-count" data-tone={countTone}>
            {count}
          </span>
        ) : null}
      </button>
      {open ? <div className="disclosure-body">{children}</div> : null}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Hero portraits: lazy, cached, with a sculpted obsidian-jade crest fallback.
// ---------------------------------------------------------------------------

const portraitCache = new Map<string, Promise<string | null>>();
const resolvedPortraitCache = new Map<string, string>();

function loadPortrait(slug: string): Promise<string | null> {
  const cached = resolvedPortraitCache.get(slug);
  if (cached) return Promise.resolve(cached);
  let pending = portraitCache.get(slug);
  if (!pending) {
    pending = getHeroPortraitDataUrl(slug)
      .then((url) => {
        // Only real raster portraits are shown. Vector placeholders (the browser
        // preview's ornate frames) fall back to the flat monogram instead.
        if (!url || url.startsWith('data:image/svg')) {
          portraitCache.delete(slug);
          return null;
        }
        resolvedPortraitCache.set(slug, url);
        return url;
      })
      .catch(() => {
        portraitCache.delete(slug);
        return null;
      });
    portraitCache.set(slug, pending);
  }
  return pending;
}

function initials(name: string): string {
  const parts = name.split(/\s+/).filter(Boolean);
  if (parts.length >= 2) return (parts[0][0] + parts[1][0]).toUpperCase();
  return name.slice(0, 2).toUpperCase();
}

/** The hero's raster portrait URL once loaded (null while loading or when there is none). */
export function usePortraitUrl(slug: string | null, lazyRef?: RefObject<HTMLElement | null>) {
  const [url, setUrl] = useState<string | null>(() => (slug ? resolvedPortraitCache.get(slug) ?? null : null));

  useEffect(() => {
    if (!slug) {
      setUrl(null);
      return;
    }
    const cached = resolvedPortraitCache.get(slug);
    if (cached) {
      setUrl(cached);
      return;
    }
    setUrl(null);
    let cancelled = false;
    const start = () => {
      void loadPortrait(slug).then((u) => {
        if (!cancelled) setUrl(u);
      });
    };
    const el = lazyRef?.current;
    if (!el || typeof IntersectionObserver === 'undefined') {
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
      { rootMargin: '320px' },
    );
    io.observe(el);
    return () => {
      cancelled = true;
      io.disconnect();
    };
  }, [slug, lazyRef]);

  return [url, setUrl] as const;
}

export function HeroPortrait({
  slug,
  name,
  className,
  eager = false,
}: {
  slug: string;
  name: string;
  className?: string;
  eager?: boolean;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  const [url, setUrl] = usePortraitUrl(slug, eager ? undefined : ref);
  const [loadedUrl, setLoadedUrl] = useState<string | null>(null);
  const loaded = Boolean(url) && loadedUrl === url;

  useLayoutEffect(() => {
    if (!url) return;
    const img = imgRef.current;
    if (img && img.complete && img.naturalWidth > 0) {
      setLoadedUrl(url);
    }
  }, [url]);

  return (
    <div className={className ? `portrait ${className}` : 'portrait'} ref={ref} data-has-art={url ? '' : undefined}>
      {!loaded ? (
        <span className="crest" aria-hidden="true">
          <span className="monogram">{initials(name)}</span>
        </span>
      ) : null}
      {url ? (
        <img
          ref={imgRef}
          src={url}
          alt=""
          decoding="async"
          data-loaded={loaded ? '' : undefined}
          onLoad={() => setLoadedUrl(url)}
          onError={() => {
            resolvedPortraitCache.delete(slug);
            portraitCache.delete(slug);
            setUrl(null);
          }}
        />
      ) : null}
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
