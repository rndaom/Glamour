import { getLocalDeadlockFonts } from './ipc';

let loadPromise: Promise<void> | null = null;

/**
 * Loads Valve's locally installed Deadlock UI fonts from the user's Steam installation
 * via Tauri IPC and registers them into `document.fonts` at runtime.
 *
 * Never bundles or distributes Valve font files; silently no-ops in browser preview
 * or when Deadlock is not installed locally.
 */
export function loadLocalDeadlockFonts(): Promise<void> {
  if (loadPromise) {
    return loadPromise;
  }

  loadPromise = (async () => {
    if (
      typeof document === 'undefined' ||
      typeof FontFace === 'undefined' ||
      !('fonts' in document)
    ) {
      return;
    }

    let fonts;
    try {
      fonts = await getLocalDeadlockFonts();
    } catch {
      return;
    }

    if (!Array.isArray(fonts) || fonts.length === 0) {
      return;
    }

    await Promise.allSettled(
      fonts.map(async (font) => {
        const src = `url(data:${font.mime};base64,${font.dataBase64})`;
        const face = new FontFace(font.family, src, {
          weight: font.weight,
          style: font.style,
        });
        const loaded = await face.load();
        document.fonts.add(loaded);
      }),
    );
  })();

  return loadPromise;
}
