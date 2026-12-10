# Glamour art direction notes

> [!IMPORTANT]
> **Finalized direction (shipped app wins over anything below).** The brand mark is the layered spirit-ribbon `G` with the open eye: `apps/glamour/public/glamour-mark.png` (1024px, transparent, no baked aura) and `glamour-mark-128.png` for the rail, favicon and small sizes. It replaces `glamour-mark-alt.svg` and `glamour-mark.svg` in the app. The whole interface follows the mark's cel-shaded construction: flat planes with hard edges, no glows, hairlines instead of shadows. The canvas is ink `#0A0E11` (wells `#0C1114`, cards `#10161A`, raised controls `#151D22`, hover `#1B262C`, hairlines `#212D33`), text is cool bone `#F0F6F4`, and the greens come from the mark: emerald `#1EF29B` with `#62F9BD` and `#0CCB86` top and bottom cel lips for primary actions, pine `#0C2A21` with an `#0E9466` edge ring for selected states, mint `#8FFFD0` for focus. Inactive rail icons use `#5A9A85`; brass `#DFC07A` is for warnings and the hero being played; crimson `#E25D6A` is for errors only. `GhostlyAtmosphere` draws a spirit veil: three opaque stratus banks in depth tones that drift and swell, four-point mint sparks and rising motes, with no halo, rings, light shafts, blur or glow. The in-game drawer (`panorama/styles/glamour_drawer.css`) uses the same palette and rules. Exact values live in `apps/glamour/DESIGN.md`. Where the palette and type tables below disagree, these values win.

Governs the ghostly, flat redesign that replaces the embossed brass Art Deco dashboard. When this conflicts with older mockups, this wins. Assets:

- `apps/glamour/public/glamour-mark-alt.svg`: alternate brand mark, a spirit flame with one open eye. Glamour is about being seen in other people's matches, so the mark is a ghost that watches. It is a candidate next to `glamour-mark.svg`, not a replacement.
- `apps/glamour/src/components/GhostlyAtmosphere.tsx`: the backdrop. Variants are `idle`, `launching`, `live` and `subtle`.

## What went wrong with the rejected dashboard

| Rejected | Replace with |
| --- | --- |
| Bevels, emboss, metallic brass slabs on every panel | Flat fills only. Effects like glow, gradient and translucency belong to the smoke and nothing else. |
| Every system fact on screen (paths, states, booleans, versions) | One action and one status sentence. Facts go to Diagnostics. |
| Ornament spread evenly across the window | One focal point: the plume behind Play Deadlock. Everything else stays quiet. |
| Technical tone (`state=ready · steamConfigured=true`) | Plain sentences: "Deadlock is ready." |

## Palette

| Name | Hex | Allowed on |
| --- | --- | --- |
| Ink | `#0B0E0D` | Window background, cutouts in silhouettes |
| Bone | `#F1EFE9` | Text, the eye in the mark, the ember in `launching` |
| Emerald | `#34F09E` | Play Deadlock, live indicator, spirit smoke. Use it at full strength for one control per screen at most. |
| Jade | `#146B49` | Silhouettes (street, back ribbon), the inactive sidebar icon tint |
| Brass | `#D4AF63` | Kept from the old palette as a flat accent, once per screen at most (for example the equipped tick in Wardrobe). Never as a gradient, metal or border. |

Text is always Bone at 100%, 72% or 48% opacity. No emerald body text.

## Type

- Display: Barlow Condensed 600 (already bundled). Its condensed shapes are the closest licensed match to Deadlock's HUD lettering. Deadlock's own typefaces are Valve's and are not bundled unless licensed.
- Body and UI: Jost 400/500 (already bundled).
- Drop Cormorant, Cinzel and Instrument Sans: those serifs were the Art Deco voice. JetBrains Mono appears only inside Diagnostics.
- Scale: 13 / 15 / 20 / 32 / 56 px. The 56px size is used once, for the hero name in `live`.
- Sentence case everywhere. No tracked caps labels or eyebrow text above headings.

## Emptiness targets

Measure these against a 1280 by 800 screenshot. A region counts as empty when it has no text, control or border, and only the backdrop shows.

| Screen | Empty area | Visible text items | Visible controls |
| --- | --- | --- | --- |
| Sanctum `idle` | at least 65% | at most 3 (mark/wordmark, button label, one status line) | 1 primary and the collapsed sidebar rail |
| Sanctum `live` | at least 50% | at most 7 | at most 2 besides the rail |
| Wardrobe and Settings | at least 40% | as needed, in one column 640px wide or less | |

Info-hiding checklist, before anything ships on Sanctum:

- [ ] No file paths, Steam IDs, hashes, VPK sizes, ports or version strings. These go to Diagnostics or the About dialog.
- [ ] No raw booleans or enum names. Translate them into one sentence, or show nothing when everything is fine.
- [ ] Healthy states are silent. Only problems earn a line, and that line says what to do ("Set your Steam library in Settings").
- [ ] Peer lists collapse to a count ("4 players synced"). Names appear on hover or in an expanded view.
- [ ] No card grids, panel borders or dividers on Sanctum. Group by spacing only (32px minimum between groups).
- [ ] Remove one more element than feels comfortable, then check the screen still works.

## Layout and the sidebar

- The sidebar is collapsed by default: a 64px rail showing the mark (24px) and 4 icons, Jade at rest and Bone when active. There is no rail border; the rail only differs from the background by 2% Bone fill.
- Expanding to 232px is user-triggered (a click on the mark, or `[`). Animate the width with a `transform: translateX` panel slide over 240ms, not with a layout `width` transition. Labels fade in at 120ms. The panel overlays the content and never reflows it.
- Sanctum `idle` centres everything on the window, not on the content area, so the rail never knocks the button off-axis.
- `live` content is left-aligned in a column starting 96px from the rail. The right 30% belongs to the plume, so put no text there.

## The Play Deadlock transition

Launching has two beats: the click, and Deadlock finishing loading, which can take 30 seconds or more. Each beat lasts exactly 500ms and uses the same curve: `cubic-bezier(0.22, 1, 0.36, 1)`. Only `transform` and `opacity` animate. Morph the button with FLIP (measure the start and end rects, then animate a transform), never with `width`, `top` or `border-radius` transitions on layout.

### Beat A: click to `launching` (0 to 500ms)

| ms | Element | Change |
| --- | --- | --- |
| 0 | Button | Press: scale 0.96 over 80ms, then back to 1 |
| 0 | Atmosphere | `variant="launching"`: the plume surges 10% and lifts, the halo brightens, pigeons scatter |
| 80 to 240 | Button label | "Play Deadlock" crossfades to "Starting Deadlock" in place, with no width jump (the pill is sized for the longer label) |
| 120 to 500 | Ember | Bone ember fades up inside the front ribbon |
| 200 to 500 | Street | Sinks 6% and fades to 70% |
| 500 | Status line | Below the button: "Waiting for Deadlock to open." It is the only new text. |

While waiting, nothing else moves except the plume's normal sway. No spinner and no progress bar, because the ember is the progress indicator.

### Beat B: Deadlock loaded, to `live` (0 to 500ms)

| ms | Element | Change |
| --- | --- | --- |
| 0 | Atmosphere | `variant="live"`: the plume glides to the right edge, scales to 0.78 and dims to 60%. Street fades to 35%. |
| 0 to 120 | Button label and status line | Fade out |
| 0 to 360 | Button pill | FLIP-morphs into the live chip at the top left of the content column (an emerald dot and "Live"). It moves and scales along one curve, with no bounce. |
| 160 to 500 | Live content | Fades in and rises 8px as one group (hero name at 56px, "4 players synced", the active cosmetic). It moves as one block, not a staggered list. |
| 500 | Focus | Moves to the live chip for keyboard users. Announce "Deadlock is live" through an `aria-live="polite"` region. |

If Deadlock is already running when Glamour opens, skip both beats and render `live` directly. Ending the match runs Beat B in reverse (the chip morphs back into the button).

With `prefers-reduced-motion`, both beats become a 200ms opacity crossfade between the start and end states. The atmosphere already drops drift, wisps and the pigeon takeoff on its own.

## Flat with one place for drama

- Flat means one fill per shape with no strokes, inner shadows, gradients or textures. Silhouettes like the street, lamp and pigeons are single-colour cutouts in Jade or Ink.
- Only the smoke gets layering, translucency (16 to 55% opacity) and the one radial halo. If a second element starts to glow, remove the glow.
- Silhouettes stay at 20% opacity or less in `idle` and disappear in `subtle`. They are scenery, not content.
- Curves follow one family: the hooked flame tip from the mark is reused in every ribbon. New smoke shapes must reuse it rather than introduce a new curl style.
- Corner radii carry meaning: pills for actions and chips, 12px for the expanded sidebar panel, 0 for everything else. There are no cards to round.
- Motion that runs without user action is limited to the plume sway (9 to 14s cycles), four rising wisps (10s) and one mist band (80s). Pass `paused` when the window is hidden so the drift costs nothing during a match.
- Never put text over the plume's bright core. Check by squinting at the screenshot: if a label is hard to find, move the label, not the smoke.

## Mark usage

- Minimum size is 16px. Below 24px the pupil drops out by design and the eye reads as a single bone slash.
- Clear space equals the width of the eye on every side.
- On light backgrounds, use the mark as it is. Do not add outlines or drop shadows.
- Never recolour the eye. Bone is the brand's one non-green note.
