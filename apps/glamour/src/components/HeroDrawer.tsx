import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Check, X } from 'lucide-react';
import {
  selectHeroSlot,
  setHeroSharing,
  type HeroWardrobeEntry,
  type ModSlot,
  type ModSlotCard,
  type WardrobeOverview,
} from '../lib/ipc';
import { localOnlyReason, plural } from './copy';
import { HeroPortrait, SwitchRow, usePortraitUrl } from './ui';

interface HeroDrawerProps {
  hero: HeroWardrobeEntry | null;
  audioNote: string | null;
  onClose: () => void;
  onWardrobe: (overview: WardrobeOverview) => void;
}

function modCaption(mod: ModSlotCard, slot: ModSlot): string | null {
  const reason = localOnlyReason(mod, slot);
  if (reason) return reason;
  if (mod.nsfw) return 'Marked as adult.';
  if (mod.packHeroCount > 1) return `Part of a pack for ${mod.packHeroCount} heroes.`;
  return null;
}

export function HeroDrawer({ hero, audioNote, onClose, onWardrobe }: HeroDrawerProps) {
  const open = hero !== null;
  // Keep the last hero rendered while the sheet slides away.
  const [shown, setShown] = useState<HeroWardrobeEntry | null>(hero);
  const [busy, setBusy] = useState(false);
  const closeRef = useRef<HTMLButtonElement>(null);
  const returnFocus = useRef<HTMLElement | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    if (hero) setShown(hero);
  }, [hero]);

  useEffect(() => {
    if (open) {
      returnFocus.current = document.activeElement as HTMLElement | null;
      const id = window.setTimeout(() => closeRef.current?.focus({ preventScroll: true }), 60);
      const onKey = (e: KeyboardEvent) => {
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          onCloseRef.current();
        }
      };
      window.addEventListener('keydown', onKey, true);
      return () => {
        window.clearTimeout(id);
        window.removeEventListener('keydown', onKey, true);
      };
    }
    returnFocus.current?.focus({ preventScroll: true });
    returnFocus.current = null;
    return undefined;
  }, [open]);

  const pick = async (slot: ModSlot, modId: string | null) => {
    if (!shown || busy) return;
    setBusy(true);
    try {
      onWardrobe(await selectHeroSlot(shown.slug, slot, modId));
    } catch {
      // Selection stays as it was.
    } finally {
      setBusy(false);
    }
  };

  const share = async (shareMine?: boolean, seeOthers?: boolean) => {
    if (!shown || busy) return;
    setBusy(true);
    try {
      onWardrobe(await setHeroSharing(shown.slug, shareMine, seeOthers));
    } catch {
      // Toggle stays as it was.
    } finally {
      setBusy(false);
    }
  };

  const h = shown;
  const modCount = h ? new Set([...h.skins, ...h.audios].map((m) => m.id)).size : 0;

  return createPortal(
    <>
      <div className="drawer-scrim" data-open={open ? '' : undefined} onClick={onClose} />
      <aside
        className="drawer"
        data-open={open ? '' : undefined}
        aria-hidden={!open}
        inert={!open}
        aria-label={h ? `${h.displayName} mods` : 'Hero mods'}
        data-hero-drawer=""
      >
        {h ? (
          <>
            <header className="drawer-banner">
              <DrawerBackdrop slug={h.slug} />
              <HeroPortrait key={h.slug} slug={h.slug} name={h.displayName} eager className="portrait-banner" />
              <div className="drawer-banner-text">
                <h2 className="drawer-title">{h.displayName}</h2>
                <span className="count-pill">{modCount > 0 ? plural(modCount, 'mod') : 'No mods yet'}</span>
              </div>
              <button ref={closeRef} type="button" className="drawer-close" aria-label="Close" onClick={onClose}>
                <X strokeWidth={1.75} />
              </button>
            </header>

            <div className="drawer-body">
              <OptionGroup
                slot="skin"
                empty={`No skins for ${h.displayName} yet. Add a .vpk from the Mods page.`}
                mods={h.skins}
                activeId={h.activeSkinId}
                busy={busy}
                onPick={(id) => void pick('skin', id)}
              />
              <OptionGroup
                slot="audio"
                note={open ? audioNote : null}
                empty={`No audio mods for ${h.displayName} yet.`}
                mods={h.audios}
                activeId={h.activeAudioId}
                busy={busy}
                onPick={(id) => void pick('audio', id)}
              />

              <section className="card drawer-card">
                <h3 className="card-title">Sharing</h3>
                <SwitchRow
                  label="Show mine to others"
                  caption={`Other Glamour players see your ${h.displayName} the way you do.`}
                  checked={h.shareMine}
                  disabled={busy}
                  onChange={(v) => void share(v, undefined)}
                />
                <SwitchRow
                  label={'See others\u2019 mods'}
                  caption={`See the ${h.displayName} mods other players picked.`}
                  checked={h.seeOthers}
                  disabled={busy}
                  onChange={(v) => void share(undefined, v)}
                />
              </section>
            </div>
          </>
        ) : null}
      </aside>
    </>,
    document.body,
  );
}

function DrawerBackdrop({ slug }: { slug: string }) {
  const [url] = usePortraitUrl(slug);
  return (
    <div className="drawer-backdrop" aria-hidden="true">
      {url ? <img src={url} alt="" decoding="async" /> : null}
    </div>
  );
}

function OptionGroup({
  slot,
  note,
  empty,
  mods,
  activeId,
  busy,
  onPick,
}: {
  slot: ModSlot;
  note?: string | null;
  empty: string;
  mods: ModSlotCard[];
  activeId: string | null;
  busy: boolean;
  onPick: (id: string | null) => void;
}) {
  const title = slot === 'skin' ? 'Skin' : 'Audio';
  return (
    <section className="card drawer-card">
      <h3 className="card-title">{title}</h3>
      {note ? <p className="setting-caption" role="status">{note}</p> : null}
      {mods.length === 0 ? (
        <p className="small faint" style={{ margin: 0 }}>
          {empty}
        </p>
      ) : (
        <ul className="option-list" role="radiogroup" aria-label={title}>
          <li>
            <Option
              name="Default"
              caption={null}
              selected={activeId === null}
              disabled={busy}
              onSelect={() => onPick(null)}
            />
          </li>
          {mods.map((m) => (
            <li key={m.id}>
              <Option
                name={m.name}
                caption={modCaption(m, slot)}
                selected={activeId === m.id}
                disabled={busy || m.corrupt}
                onSelect={() => onPick(m.id)}
              />
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function Option({
  name,
  caption,
  selected,
  disabled,
  onSelect,
}: {
  name: string;
  caption: string | null;
  selected: boolean;
  disabled?: boolean;
  onSelect: () => void;
}) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={selected}
      className="option"
      disabled={disabled}
      onClick={onSelect}
    >
      <span className="option-text">
        <span className="option-name">{name}</span>
        {caption ? <span className="option-caption">{caption}</span> : null}
      </span>
      <span className="option-tick" aria-hidden="true">
        {selected ? <Check strokeWidth={3} /> : null}
      </span>
    </button>
  );
}
