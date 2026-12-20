import { useCallback, useEffect, useMemo, useState } from 'react';
import { createPortal } from 'react-dom';
import { Plus, RotateCw, Search } from 'lucide-react';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import {
  importVpkFile,
  isTauriRuntime,
  pickAndImportVpk,
  selectGlobalPack,
  type GlobalPackCard,
  type HeroWardrobeEntry,
  type ImportVpkResult,
  type WardrobeOverview,
} from '../lib/ipc';
import { plural } from './copy';
import { HeroDrawer } from './HeroDrawer';
import { HeroPortrait, Segmented, Switch, useNotice } from './ui';

type Filter = 'modded' | 'all' | 'global';

const FILTERS: ReadonlyArray<{ value: Filter; label: string }> = [
  { value: 'modded', label: 'Modded' },
  { value: 'all', label: 'All' },
  { value: 'global', label: 'Global' },
];

interface WardrobeViewProps {
  wardrobe: WardrobeOverview | null;
  audioNote: string | null;
  onWardrobe: (overview: WardrobeOverview) => void;
  onRescan: () => Promise<WardrobeOverview>;
  active: boolean;
}

const isVpk = (name: string) => /\.vpk$/i.test(name);

function prettyFileName(fileName: string): string {
  return fileName
    .replace(/\.vpk$/i, '')
    .replace(/^pak\d+_/i, '')
    .replace(/_dir$/i, '')
    .replace(/[_-]+/g, ' ')
    .trim();
}

export function WardrobeView({ wardrobe, audioNote, onWardrobe, onRescan, active }: WardrobeViewProps) {
  const [filter, setFilter] = useState<Filter>('modded');
  const [query, setQuery] = useState('');
  const [openSlug, setOpenSlug] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  const [busy, setBusy] = useState(false);
  const [importing, setImporting] = useState(false);
  const [notice, showNotice] = useNotice(5000);
  const closeDrawer = useCallback(() => setOpenSlug(null), []);

  const afterImport = useCallback(
    (results: ImportVpkResult[], failedCount = 0) => {
      const last = results[results.length - 1];
      if (!last) return;
      onWardrobe(last.overview);
      const addedMsg =
        results.length === 1
          ? `Added ${prettyFileName(last.fileName)}`
          : `Added ${results.length} mods`;
      showNotice(
        failedCount > 0
          ? `${addedMsg} (${plural(failedCount, 'file')} could not be added).`
          : `${addedMsg}.`,
      );
    },
    [onWardrobe, showNotice],
  );

  const importPaths = useCallback(
    async (paths: string[]) => {
      const vpks = paths.filter(isVpk);
      if (vpks.length === 0) {
        showNotice('Only .vpk files can be added.');
        return;
      }
      setImporting(true);
      try {
        const results: ImportVpkResult[] = [];
        const failedNames: string[] = [];
        for (const p of vpks) {
          try {
            results.push(await importVpkFile(p));
          } catch {
            failedNames.push(prettyFileName(p.split(/[/\\]/).pop() ?? p));
          }
        }
        if (results.length > 0) {
          afterImport(results, failedNames.length);
        } else if (failedNames.length === 1) {
          showNotice(`${failedNames[0]} could not be added.`);
        } else if (failedNames.length > 1) {
          showNotice(`${failedNames.length} files could not be added.`);
        }
      } finally {
        setImporting(false);
      }
    },
    [afterImport, showNotice],
  );

  // Drop .vpk files anywhere on the window while Mods is open.
  useEffect(() => {
    if (!active) return;
    if (isTauriRuntime()) {
      let unlisten: (() => void) | undefined;
      let cancelled = false;
      void getCurrentWebview()
        .onDragDropEvent((event) => {
          const p = event.payload;
          if (p.type === 'enter') setDragging(p.paths.some(isVpk));
          else if (p.type === 'leave') setDragging(false);
          else if (p.type === 'drop') {
            setDragging(false);
            void importPaths(p.paths);
          }
        })
        .then((fn) => {
          if (cancelled) fn();
          else unlisten = fn;
        })
        .catch(() => undefined);
      return () => {
        cancelled = true;
        unlisten?.();
      };
    }

    let depth = 0;
    const hasFiles = (e: DragEvent) => Array.from(e.dataTransfer?.types ?? []).includes('Files');
    const onEnter = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      depth += 1;
      setDragging(true);
    };
    const onOver = (e: DragEvent) => {
      if (hasFiles(e)) e.preventDefault();
    };
    const onLeave = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      depth = Math.max(0, depth - 1);
      if (depth === 0) setDragging(false);
    };
    const onDrop = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      depth = 0;
      setDragging(false);
      // The browser preview has no file paths; the preview store only needs the name.
      void importPaths(Array.from(e.dataTransfer?.files ?? []).map((f) => f.name));
    };
    window.addEventListener('dragenter', onEnter);
    window.addEventListener('dragover', onOver);
    window.addEventListener('dragleave', onLeave);
    window.addEventListener('drop', onDrop);
    return () => {
      window.removeEventListener('dragenter', onEnter);
      window.removeEventListener('dragover', onOver);
      window.removeEventListener('dragleave', onLeave);
      window.removeEventListener('drop', onDrop);
    };
  }, [active, importPaths]);

  const addMod = async () => {
    if (importing) return;
    setImporting(true);
    try {
      const res = await pickAndImportVpk();
      if (res) afterImport([res]);
    } catch {
      showNotice('That file could not be added.');
    } finally {
      setImporting(false);
    }
  };

  const rescan = async () => {
    setBusy(true);
    try {
      const next = await onRescan();
      showNotice(`Found ${plural(next.stats.totalMods, 'mod')}.`);
    } catch {
      showNotice('Rescan did not finish. Try again.');
    } finally {
      setBusy(false);
    }
  };

  const q = query.trim().toLowerCase();
  const heroes = useMemo(() => {
    const list = wardrobe?.heroes ?? [];
    return list.filter(
      (h) => (filter === 'all' || h.hasMods) && (!q || h.displayName.toLowerCase().includes(q)),
    );
  }, [wardrobe, filter, q]);
  const packs = useMemo(
    () => (wardrobe?.globalPacks ?? []).filter((p) => !q || p.name.toLowerCase().includes(q)),
    [wardrobe, q],
  );

  const openHero = wardrobe?.heroes.find((h) => h.slug === openSlug) ?? null;

  return (
    <div className="screen" data-view="mods">
      <div className="page page-wide">
        <div className="mods-bar">
          <h1 className="screen-title">Mods</h1>
          <label className="field mods-search">
            <Search strokeWidth={1.75} />
            <input
              type="search"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder={filter === 'global' ? 'Search packs' : 'Search heroes'}
              aria-label="Search"
            />
          </label>
          <Segmented value={filter} options={FILTERS} onChange={setFilter} label="Show" />
          <div className="mods-actions">
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => void addMod()}
              disabled={importing}
              data-add-mod=""
            >
              <Plus strokeWidth={1.75} />
              {importing ? 'Adding' : 'Add mod'}
            </button>
            <button type="button" className="btn btn-secondary btn-sm" onClick={() => void rescan()} disabled={busy}>
              <RotateCw strokeWidth={1.75} />
              {busy ? 'Rescanning' : 'Rescan'}
            </button>
          </div>
        </div>

        {notice ? (
          <p className="notice" style={{ marginTop: 14 }} role="status">
            {notice}
          </p>
        ) : null}

        {audioNote && !openHero ? <p className="setting-caption" role="status">{audioNote}</p> : null}

        {!wardrobe ? null : filter === 'global' ? (
          <PackList packs={packs} onWardrobe={onWardrobe} searching={Boolean(q)} />
        ) : heroes.length === 0 ? (
          <p className="empty-note">
            {q
              ? `No heroes match \u201c${query.trim()}\u201d.`
              : 'No mods yet. Drop a .vpk file here, or use Add mod.'}
          </p>
        ) : (
          <ul className="hero-grid">
            {heroes.map((h, i) => (
              <li key={h.slug} style={{ '--i': i } as React.CSSProperties}>
                <HeroTile hero={h} onOpen={() => setOpenSlug(h.slug)} />
              </li>
            ))}
          </ul>
        )}
      </div>

      <HeroDrawer hero={openHero} audioNote={audioNote} onClose={closeDrawer} onWardrobe={onWardrobe} />

      {dragging
        ? createPortal(
            <div className="dropzone" aria-hidden="true">
              <div className="dropzone-inner">
                <img src="/glamour-mark-48.png" srcSet="/glamour-mark-48.png 1x, /glamour-mark-96.png 2x" alt="" width={48} height={48} />
                <div className="dropzone-title">Drop to add to your mods</div>
                <div className="muted" style={{ marginTop: 8 }}>
                  Glamour sorts each .vpk to its hero.
                </div>
              </div>
            </div>,
            document.body,
          )
        : null}
    </div>
  );
}

function HeroTile({ hero, onOpen }: { hero: HeroWardrobeEntry; onOpen: () => void }) {
  const skinOn = Boolean(hero.activeSkinId);
  const audioOn = Boolean(hero.activeAudioId);
  const count = new Set([...hero.skins, ...hero.audios].map((m) => m.id)).size;
  return (
    <button
      type="button"
      className="hero-tile"
      data-hero={hero.slug}
      data-unmodded={hero.hasMods ? undefined : ''}
      data-equipped={skinOn || audioOn ? '' : undefined}
      onClick={onOpen}
    >
      <HeroPortrait slug={hero.slug} name={hero.displayName} />
      <span className="hero-tile-shade" aria-hidden="true" />
      <span className="hero-tile-meta">
        <span className="hero-tile-name">{hero.displayName}</span>
        <span className="hero-tile-chips">
          {skinOn ? <span className="chip" data-on="">Skin</span> : null}
          {audioOn ? <span className="chip" data-on="">Audio</span> : null}
          {(skinOn || audioOn) && !hero.shareMine ? <span className="chip-quiet">Not shared</span> : null}
          {!skinOn && !audioOn ? (
            <span className="chip-quiet">{count > 0 ? plural(count, 'mod') : 'No mods'}</span>
          ) : null}
        </span>
      </span>
    </button>
  );
}

function PackList({
  packs,
  onWardrobe,
  searching,
}: {
  packs: GlobalPackCard[];
  onWardrobe: (overview: WardrobeOverview) => void;
  searching: boolean;
}) {
  const [busyPackId, setBusyPackId] = useState<string | null>(null);
  if (packs.length === 0) {
    return (
      <p className="empty-note">
        {searching
          ? 'No packs match that search.'
          : 'No global packs yet. Packs are single files that dress several heroes at once.'}
      </p>
    );
  }
  const toggle = async (pack: GlobalPackCard, on: boolean) => {
    if (busyPackId !== null) return;
    setBusyPackId(pack.packId);
    try {
      onWardrobe(await selectGlobalPack(pack.packId, on));
    } catch {
      // Switch stays as it was.
    } finally {
      setBusyPackId(null);
    }
  };
  return (
    <ul className="pack-list">
      {packs.map((p) => {
        const parts: string[] = [];
        if (p.visualHeroCount > 0) parts.push(`skins for ${plural(p.visualHeroCount, 'hero', 'heroes')}`);
        if (p.audioHeroCount > 0) parts.push(`audio for ${plural(p.audioHeroCount, 'hero', 'heroes')}`);
        if (p.globalAudioActive !== undefined) {
          parts.push(p.globalAudioActive ? 'global sounds on' : 'global sounds off');
        }
        const what = parts.join(', ');
        const on = p.activeHeroCount > 0 || p.globalAudioActive === true;
        const state = on
          ? p.activeHeroCount === p.heroCount
            ? 'On for every hero in it.'
            : `On for ${p.activeHeroCount} of ${p.heroCount}.`
          : 'Off.';
        return (
          <li key={p.packId} className="card pack-card" data-on={on ? '' : undefined}>
            <div>
              <div className="setting-label">{p.name}</div>
              <div className="setting-caption">
                {what.charAt(0).toUpperCase() + what.slice(1)}. {state}
                {p.safetyOk ? '' : ` ${plural(p.unsafeHeroCount, 'hero', 'heroes')} stay local only.`}
              </div>
            </div>
            <Switch
              checked={on}
              disabled={busyPackId !== null}
              onChange={(v) => void toggle(p, v)}
              label={p.name}
            />
          </li>
        );
      })}
    </ul>
  );
}
