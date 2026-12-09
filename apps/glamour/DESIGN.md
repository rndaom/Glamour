---
name: Glamour
description: Visual system for Glamour, the desktop app for the Glamour Deadlock mod.
colors:
  canvas: "#090E0C"
  rail: "#0D1411"
  mist: "#131C18"
  mist-high: "#1A2520"
  line: "#22302A"
  edge: "#56655E"
  ink: "#F1EFE9"
  sage: "#8C9C95"
  spirit: "#36F1A0"
  spirit-lift: "#5FF5B4"
  spirit-deep: "#28D489"
  spirit-track: "#17573B"
  spirit-mist: "#9FFFD6"
  spirit-core: "#E8FFF4"
  lantern: "#D8BE87"
  rose: "#E25D6A"
  tile: "#0A100E"
typography:
  wordmark:
    fontFamily: "DeadlockPulp, Jost, sans-serif"
    fontSize: "64px"
    fontWeight: 700
    lineHeight: "64px"
    letterSpacing: "0.04em"
  wordmark-sm:
    fontFamily: "DeadlockPulp, Jost, sans-serif"
    fontSize: "20px"
    fontWeight: 700
    lineHeight: "20px"
    letterSpacing: "0.04em"
  display:
    fontFamily: "DeadlockOracle, Barlow Condensed, sans-serif"
    fontSize: "44px"
    fontWeight: 500
    lineHeight: "48px"
    letterSpacing: "0em"
  heading:
    fontFamily: "DeadlockOracle, Barlow Condensed, sans-serif"
    fontSize: "28px"
    fontWeight: 600
    lineHeight: "34px"
    letterSpacing: "0em"
  title:
    fontFamily: "DeadlockOracle, Barlow Condensed, sans-serif"
    fontSize: "20px"
    fontWeight: 600
    lineHeight: "26px"
    letterSpacing: "0em"
  action:
    fontFamily: "Jost, Plus Jakarta Sans, sans-serif"
    fontSize: "17px"
    fontWeight: 600
    lineHeight: "20px"
    letterSpacing: "0em"
  body:
    fontFamily: "Jost, Plus Jakarta Sans, sans-serif"
    fontSize: "15px"
    fontWeight: 400
    lineHeight: "22px"
    letterSpacing: "0em"
  label:
    fontFamily: "Jost, Plus Jakarta Sans, sans-serif"
    fontSize: "15px"
    fontWeight: 500
    lineHeight: "22px"
    letterSpacing: "0em"
  meta:
    fontFamily: "Jost, Plus Jakarta Sans, sans-serif"
    fontSize: "13px"
    fontWeight: 400
    lineHeight: "18px"
    letterSpacing: "0em"
  micro:
    fontFamily: "Jost, Plus Jakarta Sans, sans-serif"
    fontSize: "12px"
    fontWeight: 500
    lineHeight: "16px"
    letterSpacing: "0em"
  name:
    fontFamily: "DeadlockRadiance, Jost, Plus Jakarta Sans, sans-serif"
    fontSize: "15px"
    fontWeight: 600
    lineHeight: "22px"
    letterSpacing: "0em"
  mono:
    fontFamily: "JetBrains Mono, monospace"
    fontSize: "12px"
    fontWeight: 400
    lineHeight: "18px"
    letterSpacing: "0em"
rounded:
  sm: "6px"
  md: "8px"
  lg: "12px"
  pill: "9999px"
spacing:
  "1": "4px"
  "2": "8px"
  "3": "12px"
  "4": "16px"
  "6": "24px"
  "8": "32px"
  "12": "48px"
  "16": "64px"
  "24": "96px"
components:
  button-primary:
    backgroundColor: "{colors.spirit}"
    textColor: "{colors.canvas}"
    typography: "{typography.action}"
    rounded: "{rounded.pill}"
    padding: "0 36px"
    height: "56px"
  button-primary-hover:
    backgroundColor: "{colors.spirit-lift}"
  button-primary-pressed:
    backgroundColor: "{colors.spirit-deep}"
  button-primary-disabled:
    backgroundColor: "{colors.mist}"
    textColor: "{colors.edge}"
  button-secondary:
    backgroundColor: "{colors.mist}"
    textColor: "{colors.ink}"
    typography: "{typography.label}"
    rounded: "{rounded.pill}"
    padding: "0 16px"
    height: "36px"
  button-secondary-hover:
    backgroundColor: "{colors.mist-high}"
  button-ghost:
    backgroundColor: "transparent"
    textColor: "{colors.sage}"
    typography: "{typography.label}"
    rounded: "{rounded.pill}"
    padding: "0 12px"
    height: "32px"
  button-ghost-hover:
    backgroundColor: "{colors.mist}"
    textColor: "{colors.ink}"
  button-danger:
    backgroundColor: "transparent"
    textColor: "{colors.rose}"
    typography: "{typography.label}"
    rounded: "{rounded.pill}"
    padding: "0 12px"
    height: "32px"
  button-danger-confirm:
    backgroundColor: "{colors.rose}"
    textColor: "{colors.canvas}"
    typography: "{typography.label}"
    rounded: "{rounded.pill}"
    padding: "0 16px"
    height: "36px"
  rail:
    backgroundColor: "{colors.rail}"
    padding: "16px 10px"
    width: "64px"
  rail-expanded:
    width: "204px"
  rail-item:
    backgroundColor: "transparent"
    textColor: "{colors.sage}"
    typography: "{typography.label}"
    rounded: "{rounded.pill}"
    padding: "0 12px"
    height: "44px"
  rail-item-hover:
    textColor: "{colors.ink}"
  rail-item-active:
    backgroundColor: "{colors.mist-high}"
    textColor: "{colors.ink}"
  tooltip:
    backgroundColor: "{colors.mist-high}"
    textColor: "{colors.ink}"
    typography: "{typography.meta}"
    rounded: "{rounded.sm}"
    padding: "6px 10px"
  status-dot:
    backgroundColor: "{colors.sage}"
    rounded: "{rounded.pill}"
    size: "8px"
  status-dot-live:
    backgroundColor: "{colors.spirit}"
  status-dot-attention:
    backgroundColor: "{colors.lantern}"
  status-dot-problem:
    backgroundColor: "{colors.rose}"
  live-bar:
    backgroundColor: "transparent"
    padding: "0 24px"
    height: "64px"
  live-chip:
    backgroundColor: "{colors.mist}"
    textColor: "{colors.ink}"
    typography: "{typography.label}"
    rounded: "{rounded.pill}"
    padding: "0 14px 0 12px"
    height: "32px"
  sync-line:
    backgroundColor: "{colors.spirit-deep}"
    height: "1px"
  whisper:
    backgroundColor: "transparent"
    textColor: "{colors.sage}"
    typography: "{typography.body}"
  peer-row:
    backgroundColor: "transparent"
    textColor: "{colors.ink}"
    typography: "{typography.name}"
    rounded: "{rounded.lg}"
    padding: "0 12px"
    height: "64px"
  peer-row-hover:
    backgroundColor: "{colors.rail}"
  peer-portrait:
    backgroundColor: "{colors.mist}"
    rounded: "{rounded.md}"
    size: "48px"
  hero-tile:
    backgroundColor: "{colors.mist}"
    textColor: "{colors.ink}"
    typography: "{typography.title}"
    rounded: "{rounded.lg}"
  hero-tile-hover:
    backgroundColor: "{colors.mist-high}"
  field:
    backgroundColor: "{colors.mist}"
    textColor: "{colors.ink}"
    typography: "{typography.body}"
    rounded: "{rounded.md}"
    padding: "0 12px"
    height: "40px"
  switch:
    backgroundColor: "{colors.mist-high}"
    textColor: "{colors.sage}"
    rounded: "{rounded.pill}"
    width: "36px"
    height: "20px"
  switch-on:
    backgroundColor: "{colors.spirit-track}"
    textColor: "{colors.ink}"
  segmented:
    backgroundColor: "{colors.mist}"
    textColor: "{colors.sage}"
    typography: "{typography.label}"
    rounded: "{rounded.pill}"
    padding: "3px"
    height: "36px"
  segmented-selected:
    backgroundColor: "{colors.mist-high}"
    textColor: "{colors.ink}"
  disclosure:
    backgroundColor: "transparent"
    textColor: "{colors.sage}"
    typography: "{typography.label}"
    height: "32px"
  details-block:
    backgroundColor: "{colors.rail}"
    textColor: "{colors.sage}"
    typography: "{typography.mono}"
    rounded: "{rounded.md}"
    padding: "12px 16px"
  inline-confirm:
    backgroundColor: "{colors.mist}"
    textColor: "{colors.ink}"
    typography: "{typography.body}"
    rounded: "{rounded.lg}"
    padding: "16px 20px"
  drawer:
    backgroundColor: "{colors.rail}"
    textColor: "{colors.ink}"
    padding: "32px"
    width: "440px"
---

# Design System: Glamour

## Overview

**Creative North Star: "One flame in the fog"**

Glamour is a dark, flat, mostly empty app with one living light in it. The fog is a family of near-black greens that rise in small tonal steps. The light is a single spirit-green element per screen, usually the Play button. Atmosphere (smoke ribbons, spectral silhouettes, a soft aura) appears only behind the moments that matter: the Play stage, empty states and the move into a live match. Everywhere else is flat type on a flat ground.

Density is deliberately low. The Play stage holds a mark, a wordmark, one button and one sentence. The other screens are single left-aligned columns of plain-language rows, with the technical detail folded behind Details and Advanced. The shape language is soft and quiet: pills for actions, gentle corners for wells and panels, and no outlines unless a control needs one to be found.

The system rejects the earlier brass Art Deco direction outright: no bevels, emboss, metallic gradients, chamfered frames, medal logos, serif display type or telemetry strips. Direction, screen behavior and copy live in [`docs/GLAMOUR_DESIGN_BIBLE.md`](../../docs/GLAMOUR_DESIGN_BIBLE.md); this file holds the exact values.

**Key Characteristics:**
- Flat tonal surfaces with no decorative borders, shadows or gradients.
- One full-strength spirit element per screen.
- Deadlock's own display faces, read from the player's install, with Jost for everything you read.
- Smoke only behind focal moments, always flat and slow.
- At least 50% empty canvas on the Play stage and 35% on every other screen.

## Colors

Near-black green fog, one spirit green that glows, one warm lantern gold for attention and one rose for danger.

### Primary
- **Spirit** (#36F1A0): the flame. It fills the Play button, the live chip's dot and an empty state's main action, once per screen. Labels on it are canvas (13.19:1).
- **Spirit lift** (#5FF5B4): hover on spirit fills (canvas label 14.08:1).
- **Spirit deep** (#28D489): pressed spirit fills (canvas label 10.07:1) and the 1 px sync line in the live bar.

### Secondary
- **Spirit mist** (#9FFFD6): the Veil's ribbons and silhouettes, the ghost tint on portraits, and every focus ring (16.44:1 on canvas). It never fills a control.
- **Spirit track** (#17573B): the switch's on-track, which is spirit at 32% flattened onto canvas. It is quiet enough to repeat down a Settings column. The ink thumb carries the state (7.42:1).
- **Spirit core** (#E8FFF4): the pale core of the mark and the one-time launch ember. Nothing else.

### Tertiary
- **Lantern** (#D8BE87): warm attention. Update ready, "Needs your OK", Health warnings and attention dots. Flat, never metallic (10.78:1 on canvas, 9.64:1 on mist).
- **Rose** (#E25D6A): errors, failures and destructive actions only (5.56:1 on canvas, 4.52:1 on mist high). Labels on a rose fill are canvas (5.56:1).

### Neutral
- **Canvas** (#090E0C): the app background, and the label color on spirit and rose fills.
- **Rail** (#0D1411): the rail, drawers, the stage band, Details blocks and row hover.
- **Mist** (#131C18): fields, secondary buttons, the live chip, segmented tracks, portrait wells and inline confirms.
- **Mist high** (#1A2520): selected and pressed states, the active rail item, tooltips and switch off-tracks.
- **Line** (#22302A): dividers between list rows. Decorative only (1.41:1), never a control boundary.
- **Edge** (#56655E): control boundaries on canvas and rail (3.17:1 and 3.04:1), scrollbar thumbs, disabled labels.
- **Ink** (#F1EFE9): primary text and active icons (16.91:1 on canvas, 13.74:1 on mist high).
- **Sage** (#8C9C95): secondary text, whispers, captions, inactive icons, and control boundaries on mist surfaces (6.77:1 on canvas, 5.49:1 on mist high).
- **Tile** (#0A100E): the app icon's ground only.

### Named Rules
**The One Flame Rule.** At most one full-strength spirit element per screen. The 8 px status dots are signals and don't count.

**The Solid Steps Rule.** Text, icons and surfaces use solid tokens, never ink or spirit at reduced opacity, so contrast holds on every ground. Opacity belongs to the Veil, the ghost portraits and the text selection.

**The Boundary Rule.** A control that needs a visible edge uses edge on canvas or rail and sage on mist or mist high. Line never marks a control.

**The Lantern Rule.** Lantern means "worth a look" and rose means "broken or dangerous". Neither is ever decoration.

## Typography

**Display Font:** DeadlockOracle, the player's local VALVE Oracle (with Barlow Condensed)
**Wordmark Font:** DeadlockPulp, the player's local VALVE Pulp (with Jost 700)
**Body Font:** Jost (with Plus Jakarta Sans for the Vietnamese glyphs Jost lacks)
**Name Font:** DeadlockRadiance, the player's local Radiance (with Jost)
**Label/Mono Font:** JetBrains Mono, for Details only

**Character:** Deadlock's condensed display faces give names and headings the game's own voice, and Jost's geometric calm keeps everything you read quiet. Pulp appears once per screen at most, in the wordmark.

### Hierarchy
- **Wordmark** (Pulp 700, 64px, 64px line, +0.04em): the GLAMOUR wordmark on the Play stage. The text is written "Glamour" and uppercased by CSS so screen readers say the word. In the live bar it drops to 20px with a 20px line, the same proportions, so it scales evenly when it glides there.
- **Display** (Oracle 500, 44px, 48px line): your hero's name in the live view. One per screen at most.
- **Heading** (Oracle 600, 28px, 34px line): screen titles (Mods, Health, Settings).
- **Title** (Oracle 600, 20px, 26px line): section titles and hero names on tiles and in the drawer.
- **Action** (Jost 600, 17px, 20px line): the Play button's label.
- **Body** (Jost 400, 15px, 22px line): sentences, whispers, row summaries. Lines stop at 64ch.
- **Label** (Jost 500, 15px, 22px line): buttons, rail labels, setting names.
- **Meta** (Jost 400, 13px, 18px line): captions, second lines in rows, tooltips.
- **Micro** (Jost 500, 12px, 16px line): counts beside rail labels. Rare.
- **Name** (Radiance 600, 15px, 22px line): player names in live rows only.
- **Mono** (JetBrains Mono 400, 12px, 18px line): hashes, paths and logs inside Details and Advanced only.

### Named Rules
**The Your Fonts Rule.** Oracle, Pulp and Radiance load at runtime from the player's own `game/citadel/panorama/fonts/` and are never bundled, cached to disk or uploaded. Every screen must hold its layout with the fallbacks alone.

**The Sentence Case Rule.** Sentence case everywhere. No eyebrow labels, no tracked small caps, and no label stacked above a heading. The wordmark is the only uppercase text.

**The Steady Numbers Rule.** Numbers that change in place (counts, progress) use tabular figures.

## Layout

The window opens at 1240 × 800 and can shrink to 960 × 640. Spacing uses only 4, 8, 12, 16, 24, 32, 48, 64 and 96 px.

- **Rail and stage.** The rail sits on the left (64 px collapsed, 204 px expanded) and pushes the stage, which is everything to its right.
- **Play stage.** One stack centered across the stage, not the window: mark (104 px), 24 px gap, wordmark, 48 px gap, Play button, 16 px gap, whisper. The crest (mark, gap and wordmark, 192 px) is centered on a line 36% down the stage, which puts the whole stack's center at 45% in the default window. Nothing else is on screen except the Veil.
- **Live view.** A transparent 64 px bar spans the top of the stage, with the crest on the left, the live chip on the right and 24 px side padding. Below it, a left-aligned column at the column inset holds your hero 64 px below the bar, then the player list 48 px lower (720 px wide at most, scrolling in the space below the bar).
- **Layers.** The Play stack and the live view are both absolutely positioned in the stage, so mounting one never moves the other.
- **Column screens.** Mods, Health and Settings use a left-aligned column that starts 96 px from the rail (48 px when the window is under 1100 px wide) and 64 px from the top. The heading is followed by an 8 px gap, the summary line, a 32 px gap and the content. Text columns stop at 720 px and the Mods grid at 960 px. Sections are 48 px apart.
- **Mods grid.** Tiles fill the row at 152 px minimum, with a 16 px column gap and a 24 px row gap.
- **Drawer.** 440 px wide at the right edge, full height, over a canvas scrim at 60%.
- **Emptiness.** On a 1280 × 800 capture, at least 50% of the Play idle stage and 35% of any other screen is plain canvas, band or Veil.

## Elevation & Depth

Glamour is flat. Depth comes from tonal steps (canvas, rail, mist, mist high), each slightly lighter than the last, not from shadows or borders. Only what floats above the page casts a shadow: the drawer, tooltips and menus. The Veil is atmosphere, not elevation. It sits behind everything and never implies a raised surface.

### Shadow Vocabulary
- **Overlay** (`box-shadow: 0 12px 32px -8px rgb(0 0 0 / 0.6)`): the drawer, tooltips and menus. Nothing else.

### Named Rules
**The Fog Is Flat Rule.** No bevels, inner shadows, glows on controls or gradients. The one gradient in the system is the spirit aura behind the crest and in the app icon.

## Shapes

Soft and consistent. Every action is a pill (full radius). Wells and blocks (portrait wells, fields, Details blocks) have gentle corners (8 px). Tiles, rows and inline confirms use 12 px, and tooltips use 6 px. There are no chamfers, notches, octagons or decorative frames. The only organic shapes are the mark and the Veil: tapered calligraphic strokes built from offset circular arcs, ending in sharp hooked tips.

## Components

### Buttons
- **Shape:** every button is a pill (9999px radius).
- **Primary (the flame):** spirit fill, canvas label in Action type, 56 px tall with 36 px side padding, once per screen. Hover moves to spirit lift and strengthens the aura behind the crest by 8%. Press moves to spirit deep and dips the button to 98% in 80 ms, and release springs it back over 160 ms. While Deadlock starts, the label becomes "Starting Deadlock" beside a 16 px spinner and the button is `aria-busy`.
- **Secondary:** mist fill, ink label in Label type, 36 px tall with 16 px side padding, mist high on hover. For "Add mod", "Fix", "Restart Steam".
- **Ghost:** no fill, sage label, 32 px tall with 12 px side padding, with an optional 16 px icon before the label. Hover adds a mist fill and turns the label ink. For row actions (Hide, Mute, Allow) and Copy.
- **Danger:** a ghost button with a rose label. Its confirm button is a rose fill with a canvas label, 36 px tall.
- **Focus:** a 2 px spirit mist ring with a 2 px gap (3 px on the primary).
- **Disabled:** mist fill, edge label, no hover.
- **Feedback:** a quick action confirms by swapping its own label for 2 s ("Copy" becomes "Copied"). Glamour has no toasts.

### Chips
- **Live chip:** a mist pill, 32 px tall, holding an 8 px status dot and a Label in ink ("In a match"). On the live screen it is the flame.
- **Status dot:** an 8 px circle. Sage when idle, spirit breathing on a 2.4 s cycle when live, lantern for attention, rose for a problem. It always sits beside a word, or a label when the rail is expanded.
- **Status words** are plain Meta text, not chips: sage by default, lantern for "Needs your OK", rose for "Blocked for safety".

### Whisper
- One line of Body text in sage, centered 16 px under the Play button, 64ch at most. Only one shows at a time.
- When it reports an update or a problem, an 8 px status dot sits 8 px before the words, and the whole line becomes a text button that turns ink on hover and opens the screen that explains it.

### Cards / Containers
- **Corner Style:** 12 px for tiles, rows and inline confirms, 8 px for wells and Details blocks.
- **Background:** content sits directly on canvas. The only containers are portrait wells (mist), Details blocks (rail), inline confirms (mist) and the drawer (rail). Space groups settings and rows, not cards.
- **Shadow Strategy:** only the drawer, with the Overlay shadow.
- **Border:** none.
- **Internal Padding:** 16 px for Details blocks and inline confirms (20 px at the sides of confirms), 32 px for the drawer.
- Never place a container inside another container.

### Inputs / Fields
- **Field:** mist fill, 1 px edge boundary, 8 px corners, 40 px tall with 12 px side padding, ink text and sage placeholder. Search adds a 16 px sage icon on the left.
- **Focus:** the boundary turns sage and the 2 px spirit mist ring appears.
- **Error:** the boundary turns rose and a Meta line in rose sits 8 px below.
- **Switch:** a 36 × 20 px track with a 14 px thumb, inset 3 px. Off is a mist high track with a sage thumb at the left. On is a spirit track with an ink thumb at the right. The thumb slides in 160 ms.
- **Segmented:** a mist pill track, 36 px tall with a 3 px inset. The selected segment is a mist high pill with an ink label, and the rest are sage.
- **Range:** a 4 px edge track whose filled part is sage, with a 16 px ink thumb. The value sits at the right in Meta type with tabular figures.
- **Checkbox:** 16 px with 4 px corners. Its boundary is sage on mist (6.05:1) or edge on canvas. When checked it fills ink with a canvas check.
- **Disclosure:** a sage text button ("Details", "Advanced", "Show 9 passing checks") with a 16 px chevron that turns 180° when open. The panel opens at once and its content fades in over 160 ms. It starts closed every time.

### Navigation
- **Rail:** a full-height column in the rail tone with 10 px side padding and no border. At the top, the 24 px mark sits in a 44 px toggle that crossfades to a panel icon on hover or focus. The toggle carries `aria-expanded` and responds to Ctrl+B. The items start 24 px below it, and the status dot sits at the bottom.
- **Items:** 44 px pills with 20 px lucide icons at a 1.5 stroke (Play, Drama, HeartPulse, Settings2). Labels show only when the rail is expanded. Inactive items are sage, hover turns them ink, and the current screen is ink on mist high with `aria-current="page"`. No spirit appears in the rail except the status dot.
- **Collapsed:** each item shows its label as a tooltip after 400 ms of hover, or at once on keyboard focus.
- **Motion:** the width changes over 280 ms on the spirit curve. Opening, labels fade in over 120 ms after a 100 ms delay. Closing, labels fade out in 80 ms and the width follows 60 ms later. The choice persists between sessions.

### Live bar
- Transparent, 64 px tall across the top of the stage, with 24 px side padding. The crest sits on the left (the 28 px mark, a 12 px gap, the wordmark at 20 px) and the live chip on the right.
- While mods download, a 1 px spirit deep line along the bottom edge grows from the left to the share of downloads finished, easing each step over 240 ms. It fades out over 240 ms once everything has arrived.

### Peer row
- A 64 px row with 12 px side padding and 12 px corners, showing the rail tone on hover. From left: a 48 px portrait well, a 12 px gap, two lines (the player's name in Name type and ink, then a Meta status line in sage), and ghost buttons at the right.
- In the Ascent, rows rise 12 px into place 30 ms apart, and rows after the sixth rise with the sixth.

### Hero tile
- A 3:4 portrait well in mist with 12 px corners, the hero's name 12 px below in Title type and ink, and a sage Meta caption under it ("2 skins, 1 voice"). On hover the well lifts to mist high and the portrait scales to 102%.
- Heroes without mods show the portrait at 45% opacity and the name in sage.
- A missing portrait shows the hero's initial in Display type and sage, centered in the well. The mark is never recolored to fill the gap.

### Materialize
- Portraits of other players' heroes start as ghosts: the image at 55% opacity over the mist well, tinted spirit mist through a `color` blend. When that player's look has loaded, the tint fades out and the image rises to full strength over 600 ms on the spirit curve. Blocked and hidden players stay ghosts. Only opacity animates, and reduced motion makes the change instant.

### The Veil
- Glamour's smoke: one inline SVG behind the Play stage or an empty state, never behind Mods, Health or Settings content.
- Layers, from the back: the stage band (one flat rail-tone parallelogram at 62°), the aura (spirit radial glow, 20% at the center, 6% at 55% of the radius, 0 at the edge), at most one silhouette group (up to 18%), and up to three ribbons in spirit mist at 6%, 10% and 14%.
- Ribbons are single closed paths, each a tapered calligraphic stroke from offset arcs with a sharp hooked tip, at most 16 segments, coordinates to one decimal. They rise from below the frame and curl toward the crest, at least one on each side and never symmetrical. Combined Veil strength behind sage text stays at or below 14% (sage stays at 4.84:1).
- Silhouettes are flat single shapes: ghost pigeons on a ridge with eye holes cut by the even-odd rule, or a roofline in canvas that hides the lower half of the aura. Never draw Deadlock heroes or other Valve characters.
- No blur, filters, strokes, soft masks or extra gradients.
- Distances are in Veil units: the SVG's 1600 × 1000 viewBox, where one unit is 0.8 px in the default window.
- Motion: each ribbon layer drifts on its own loop (19, 23 and 27 s), turning slightly about its own center and moving at most 18 units sideways and 24 up, alternating direction, on the drift curve. Hovering Play raises the aura from 92% to full strength and speeds the drift to 1.25×. Launching holds the aura at full strength and speeds the drift to 1.6× without restarting it. Live parts the sides 96 units outward and settles the whole Veil at 35%. Empty states use one ribbon and the aura at half strength in a 480 × 320 box behind the message. A hidden window pauses the Veil, and reduced motion freezes it in place.
- The ember (optional): when Deadlock starts, a spirit core circle of radius 48 units at the aura's center flares once, growing from 60% to 160% while fading from 50% to nothing over 600 ms.

### The Ascent
The move from the Play stage into the live view when Deadlock goes live. Every beat uses the spirit curve unless noted.

| Beat | Starts | Lasts | Change |
| --- | --- | --- | --- |
| Whisper leaves | 0 ms | 120 ms, linear | Opacity to 0 |
| Button becomes the chip | 0 ms | 360 ms | Glides onto the live chip's slot, scaling to its height while fading to 0 |
| Crest rises | 60 ms | 460 ms | The mark glides into the bar at 28/104 scale and the wordmark at 20/64 |
| Veil parts | 120 ms | 440 ms | Opacity to 35%, sides move 96 units outward |
| Bar arrives | 280 ms | 360 ms | Opacity from 0 |
| Your hero rises | 280 ms | 360 ms | 12 px up and in from 0 opacity |
| Rows rise | 320 ms + 30 ms each | 280 ms | 12 px up and in; rows after the sixth start with the sixth, so the last lands at 750 ms |

- **Return** (Deadlock closes): the crest and the button glide from the bar back to their stage places (the crest after 60 ms, both over 360 ms), the bar and the live content fade out in 160 ms, the whisper fades back in, and the Veil gathers over 360 ms. About 420 ms in all.
- **Reduced motion:** nothing moves. The stage and the live view crossfade over 200 ms, both ways.
- **Opened mid-match:** the live view fades in over 240 ms with no Ascent.
- **Hidden window:** jump to the end state.

## Do's and Don'ts

### Do:
- **Do** keep one full-strength spirit element per screen and let the fog carry the rest.
- **Do** separate surfaces with tonal steps (canvas #090E0C, rail #0D1411, mist #131C18, mist high #1A2520).
- **Do** put paths, hashes, ports, mount modes, server addresses and logs behind Details or Advanced.
- **Do** load Oracle, Pulp and Radiance only from the player's install, and check every screen with the fallbacks alone.
- **Do** write one plain status sentence instead of a grid of states.
- **Do** leave at least 50% of the Play stage and 35% of every other screen empty.
- **Do** honor reduced motion: freeze the Veil, stop the breathing dot and fade the Ascent in 200 ms.

### Don't:
- **Don't** use bevels, emboss, inner shadows, metallic gradients, chamfered frames or brass.
- **Don't** add telemetry strips or status tiles ("FUSE", ports, "Updated 2 seconds ago", "Public safe").
- **Don't** put the Veil behind Mods, Health or Settings.
- **Don't** blur, glow, outline, recolor or badge the mark.
- **Don't** draw Deadlock heroes or other Valve characters. Hero images come only from portraits in the player's install.
- **Don't** use eyebrow labels, uppercase labels, middle-dot meta strings, arrows on buttons, gradient text or colored side stripes on rounded boxes.
- **Don't** set text in ink or sage at reduced opacity. Use the solid tokens.
- **Don't** bundle, copy or upload Valve's fonts.

## Implementation

For `apps/glamour`: React 19, Tailwind v4 through `@tailwindcss/vite`, and Tauri v2 (WebView2 on Windows, WebKitGTK on Linux). The CSS token names match the frontmatter keys. `@theme static` emits every token as a CSS variable even when no utility uses it, so hand-written CSS can use `var(--color-spirit)` and the rest. The hand-written blocks after the theme go inside `@layer components { … }`, so a utility on the same element still wins over them.

### Theme

```css
/* src/index.css */
@import "tailwindcss";

@theme static {
  --color-*: initial;
  --color-canvas: #090e0c;
  --color-rail: #0d1411;
  --color-mist: #131c18;
  --color-mist-high: #1a2520;
  --color-line: #22302a;
  --color-edge: #56655e;
  --color-ink: #f1efe9;
  --color-sage: #8c9c95;
  --color-spirit: #36f1a0;
  --color-spirit-lift: #5ff5b4;
  --color-spirit-deep: #28d489;
  --color-spirit-track: #17573b;
  --color-spirit-mist: #9fffd6;
  --color-spirit-core: #e8fff4;
  --color-lantern: #d8be87;
  --color-rose: #e25d6a;
  --color-tile: #0a100e;

  --font-sans: "Jost", "Plus Jakarta Sans", ui-sans-serif, system-ui, sans-serif;
  --font-mono: "JetBrains Mono", ui-monospace, monospace;
  --font-wordmark: "DeadlockPulp", "Jost", sans-serif;
  --font-display: "DeadlockOracle", "Barlow Condensed", sans-serif;
  --font-name: "DeadlockRadiance", "Jost", "Plus Jakarta Sans", sans-serif;

  --text-*: initial;
  --text-wordmark: 4rem;
  --text-wordmark--line-height: 4rem;
  --text-wordmark--letter-spacing: 0.04em;
  --text-wordmark--font-weight: 700;
  --text-wordmark-sm: 1.25rem;
  --text-wordmark-sm--line-height: 1.25rem;
  --text-wordmark-sm--letter-spacing: 0.04em;
  --text-wordmark-sm--font-weight: 700;
  --text-display: 2.75rem;
  --text-display--line-height: 3rem;
  --text-display--font-weight: 500;
  --text-heading: 1.75rem;
  --text-heading--line-height: 2.125rem;
  --text-heading--font-weight: 600;
  --text-title: 1.25rem;
  --text-title--line-height: 1.625rem;
  --text-title--font-weight: 600;
  --text-action: 1.0625rem;
  --text-action--line-height: 1.25rem;
  --text-action--font-weight: 600;
  --text-body: 0.9375rem;
  --text-body--line-height: 1.375rem;
  --text-body--font-weight: 400;
  --text-label: 0.9375rem;
  --text-label--line-height: 1.375rem;
  --text-label--font-weight: 500;
  --text-meta: 0.8125rem;
  --text-meta--line-height: 1.125rem;
  --text-meta--font-weight: 400;
  --text-micro: 0.75rem;
  --text-micro--line-height: 1rem;
  --text-micro--font-weight: 500;
  --text-name: 0.9375rem;
  --text-name--line-height: 1.375rem;
  --text-name--font-weight: 600;
  --text-mono: 0.75rem;
  --text-mono--line-height: 1.125rem;
  --text-mono--font-weight: 400;

  --radius-*: initial;
  --radius-sm: 6px;
  --radius-md: 8px;
  --radius-lg: 12px;
  --radius-pill: 9999px;

  --ease-spirit: cubic-bezier(0.22, 1, 0.36, 1);
  --ease-drift: cubic-bezier(0.37, 0, 0.63, 1);

  --shadow-*: initial;
  --shadow-overlay: 0 12px 32px -8px rgb(0 0 0 / 0.6);

  --animate-breathe: breathe 2.4s var(--ease-drift) infinite;
  --animate-rise: rise 360ms var(--ease-spirit) both;
  --animate-fade-in: fade-in 240ms var(--ease-spirit) both;
}

@keyframes breathe {
  0%, 100% { opacity: 1; transform: scale(1); }
  50% { opacity: 0.45; transform: scale(0.8); }
}
@keyframes rise {
  from { opacity: 0; transform: translateY(12px); }
}
@keyframes fade-in {
  from { opacity: 0; }
}

:root {
  color-scheme: dark;

  --gl-rail-closed: 64px;
  --gl-rail-open: 204px;
  --gl-bar-h: 64px;
  --gl-drawer-w: 440px;
  --gl-column-inset: 96px;
  --gl-column-max: 720px;
  --gl-grid-max: 960px;
  --gl-mark-stage: 104px;
  --gl-mark-bar: 28px;
  --gl-mark-rail: 24px;
  --gl-mark-empty: 48px;

  --gl-dur-press: 80ms;
  --gl-dur-quick: 160ms;
  --gl-dur-base: 240ms;
  --gl-dur-rail: 280ms;
  --gl-dur-materialize: 600ms;
}

@media (max-width: 1099px) {
  :root { --gl-column-inset: 48px; }
}

@layer base {
  html {
    background-color: var(--color-canvas);
    color: var(--color-ink);
  }
  body {
    font-size: var(--text-body);
    line-height: var(--text-body--line-height);
    font-synthesis: none;
    -webkit-font-smoothing: antialiased;
    -moz-osx-font-smoothing: grayscale;
  }
  ::selection {
    background-color: rgb(54 241 160 / 0.28); /* #164E35 on canvas; ink on it is 8.40:1 */
    color: var(--color-ink);
  }
  :focus-visible {
    outline: 2px solid var(--color-spirit-mist);
    outline-offset: 2px;
  }
  * {
    scrollbar-width: thin;
    scrollbar-color: var(--color-edge) transparent;
  }
  ::-webkit-scrollbar { width: 10px; height: 10px; }
  ::-webkit-scrollbar-track { background: transparent; }
  ::-webkit-scrollbar-thumb {
    background-color: var(--color-edge);
    background-clip: padding-box;
    border: 3px solid transparent;
    border-radius: 9999px;
  }
}
```

Tailwind's default `--spacing` (0.25rem) already produces the spacing scale: `p-1` is 4 px, `p-4` is 16 px and `p-24` is 96 px. Durations have no theme namespace in Tailwind v4, so use them as `duration-(--gl-dur-quick)`. Opacity modifiers such as `bg-canvas/60` compile to `color-mix()`, which current WebView2 and WebKitGTK 2.40 or later support. The solid tint tokens keep the core UI independent of it. `font-synthesis: none` stops the browser from faking a weight the local Deadlock files don't have.

### Component recipes

| Component | Classes |
| --- | --- |
| Wordmark | `font-wordmark text-wordmark uppercase text-ink` (live bar: `text-wordmark-sm`) |
| Screen heading | `font-display text-heading text-ink` |
| Whisper | `text-body text-sage`; with a dot: `inline-flex items-center gap-2 hover:text-ink` |
| Primary button | `h-14 rounded-pill bg-spirit px-9 text-action text-canvas transition-[background-color,scale] duration-(--gl-dur-quick) ease-spirit hover:bg-spirit-lift active:scale-[0.98] active:bg-spirit-deep active:duration-(--gl-dur-press) focus-visible:outline-offset-3` |
| Secondary button | `h-9 rounded-pill bg-mist px-4 text-label text-ink hover:bg-mist-high` |
| Ghost button | `inline-flex h-8 items-center gap-1.5 rounded-pill px-3 text-label text-sage hover:bg-mist hover:text-ink` |
| Danger button | `h-8 rounded-pill px-3 text-label text-rose hover:bg-mist`; confirm: `h-9 rounded-pill bg-rose px-4 text-label text-canvas` |
| Rail | `flex h-full flex-col bg-rail px-2.5 py-4`, with its width and motion from the Rail CSS below |
| Rail item | `flex h-11 items-center gap-3 overflow-hidden rounded-pill px-3 text-label text-sage hover:text-ink aria-[current=page]:bg-mist-high aria-[current=page]:text-ink` |
| Tooltip | `rounded-sm bg-mist-high px-2.5 py-1.5 text-meta text-ink shadow-overlay` |
| Status dot | `size-2 rounded-pill bg-sage`; live: `bg-spirit animate-breathe motion-reduce:animate-none`; attention: `bg-lantern`; problem: `bg-rose` |
| Live chip | `inline-flex h-8 items-center gap-2 rounded-pill bg-mist pr-3.5 pl-3 text-label text-ink` |
| Sync line | `absolute inset-x-0 bottom-0 h-px origin-left bg-spirit-deep scale-x-(--share) transition-[scale,opacity] duration-(--gl-dur-base) ease-spirit`, with `--share` set inline to `completed / total`; add `opacity-0` when nothing is downloading |
| Peer row | `flex h-16 items-center gap-3 rounded-lg px-3 hover:bg-rail`; name: `font-name text-name text-ink`; status: `text-meta text-sage` |
| Peer portrait | `size-12 shrink-0 rounded-md bg-mist`, plus `data-portrait` |
| Field | `h-10 rounded-md border border-edge bg-mist px-3 text-body text-ink placeholder:text-sage focus-visible:border-sage` |
| Switch | track `<button role="switch">`: `group relative h-5 w-9 rounded-pill bg-mist-high aria-checked:bg-spirit-track`; thumb: `absolute top-0.75 left-0.75 size-3.5 rounded-pill bg-sage transition-[translate,background-color] duration-(--gl-dur-quick) ease-spirit group-aria-checked:translate-x-4 group-aria-checked:bg-ink` |
| Segmented | track: `inline-flex h-9 rounded-pill bg-mist p-0.75`; segment `role="radio"`: `rounded-pill px-3 text-label text-sage aria-checked:bg-mist-high aria-checked:text-ink` |
| Disclosure | `group inline-flex h-8 items-center gap-1.5 text-label text-sage hover:text-ink`; chevron: `size-4 transition-transform duration-(--gl-dur-quick) group-aria-expanded:rotate-180` |
| Details block | `rounded-md bg-rail px-4 py-3 font-mono text-mono text-sage` |
| Inline confirm | `rounded-lg bg-mist px-5 py-4 text-body text-ink` |
| Hero tile | tile: `group`; well: `aspect-[3/4] rounded-lg bg-mist transition-colors duration-(--gl-dur-base) group-hover:bg-mist-high`, plus `data-portrait`; image: `group-hover:scale-[1.02]`; name: `mt-3 font-display text-title text-ink`; caption: `text-meta text-sage` |
| Drawer | `fixed inset-y-0 right-0 w-(--gl-drawer-w) bg-rail p-8 shadow-overlay`; scrim: `fixed inset-0 bg-canvas/60` |

Icons are lucide-react at 20 px with `strokeWidth={1.5}` in the rail and 16 px inside buttons. The mark is `<img src="/glamour-mark.svg">` with `alt=""` when the wordmark sits beside it and `alt="Glamour"` when it stands alone. The rail toggle is a button labeled "Expand sidebar" or "Collapse sidebar".

### Fonts

`src/main.tsx` imports the bundled fallbacks from `@fontsource` and calls `loadLocalDeadlockFonts()` (`src/lib/deadlockFonts.ts`). That asks the Tauri command `get_local_deadlock_fonts` (`src-tauri/src/lib.rs`) for an allowlisted set of files from the player's install and registers each one in memory as a `FontFace` with a `data:` URL, under the family names DeadlockOracle, DeadlockPulp and DeadlockRadiance. The CSP's `font-src 'self' data:` already allows this.

- Register `valveoracle-semibold.ttf` at weight 600, the weight the Heading and Title roles ask for. It is registered at 700 today, which still matches 600 requests but misstates the file.
- Hold both crests back until the fonts settle, for 400 ms at most, so the wordmark doesn't visibly switch faces:

```ts
// src/main.tsx
const fontsSettled = Promise.race([
  loadLocalDeadlockFonts(),
  new Promise((resolve) => setTimeout(resolve, 400)),
]);
void fontsSettled.then(() => {
  document.documentElement.dataset.fonts = 'ready';
});
```

```css
[data-crest] { transition: opacity var(--gl-dur-base) var(--ease-spirit); }
:root:not([data-fonts="ready"]) [data-crest] { opacity: 0; }
```

`data-crest` marks the wrapper around the mark and the wordmark, both on the stage and in the live bar.

### Rail

```css
[data-rail] {
  width: var(--gl-rail-closed);
  transition: width var(--gl-dur-rail) var(--ease-spirit) 60ms; /* closing waits for the labels */
}
[data-rail][data-expanded] {
  width: var(--gl-rail-open);
  transition-delay: 0ms;
}
[data-rail-label] {
  opacity: 0;
  white-space: nowrap;
  transition: opacity 80ms linear;
}
[data-rail][data-expanded] [data-rail-label] {
  opacity: 1;
  transition: opacity 120ms linear 100ms;
}
@media (prefers-reduced-motion: reduce) {
  [data-rail], [data-rail-label] { transition: none; }
}
```

```tsx
const [expanded, setExpanded] = useState(() => localStorage.getItem('glamour.rail') === 'open');
useEffect(() => localStorage.setItem('glamour.rail', expanded ? 'open' : 'closed'), [expanded]);
useEffect(() => {
  const onKey = (e: KeyboardEvent) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'b') {
      e.preventDefault();
      setExpanded((v) => !v);
    }
  };
  window.addEventListener('keydown', onKey);
  return () => window.removeEventListener('keydown', onKey);
}, []);
// <nav data-rail data-expanded={expanded || undefined}> ... </nav>
```

### The Veil

```tsx
const auraId = useId();
<svg data-veil data-variant="stage" viewBox="0 0 1600 1000" preserveAspectRatio="xMidYMid slice"
     aria-hidden="true" focusable="false">
  <defs>
    <radialGradient id={auraId} cx="800" cy="360" r="420" gradientUnits="userSpaceOnUse">
      <stop offset="0" stopColor="#36F1A0" stopOpacity="0.2" />
      <stop offset="0.55" stopColor="#36F1A0" stopOpacity="0.06" />
      <stop offset="1" stopColor="#36F1A0" stopOpacity="0" />
    </radialGradient>
  </defs>
  <polygon data-band points="778,-50 1258,-50 674,1050 194,1050" />
  <circle data-aura cx="800" cy="360" r="420" fill={`url(#${auraId})`} />
  <circle data-ember cx="800" cy="360" r="48" />
  <g data-side="left"><g data-layer="back" fill="currentColor" fillOpacity="0.06">{/* ribbon */}</g></g>
  <g data-side="right"><g data-layer="mid" fill="currentColor" fillOpacity="0.1">{/* ribbon */}</g></g>
  <g data-side="left"><g data-layer="front" fill="currentColor" fillOpacity="0.14">{/* ribbon */}</g></g>
</svg>
```

The point (800, 360) is the crest's center whenever the stage is narrower than 16:10, which includes the default and minimum windows. On wider stages it sits slightly high, which the soft falloff hides. The band runs through the same point at 62°. Empty states use `data-variant="empty"` with one ribbon and no band or ember. `useId()` keeps gradient ids unique when two Veils are mounted at once.

```css
@keyframes veil-drift {
  from { transform: translate(-18px, 0) rotate(-0.6deg); }
  to { transform: translate(18px, -24px) rotate(0.6deg); }
}
@keyframes ember {
  from { opacity: 0.5; transform: scale(0.6); }
  to { opacity: 0; transform: scale(1.6); }
}

[data-veil] {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  pointer-events: none;
  color: var(--color-spirit-mist);
  transition: opacity 360ms var(--ease-spirit); /* gathering again */
}
[data-veil] [data-band] { fill: var(--color-rail); }
[data-veil] [data-aura] { opacity: 0.92; transition: opacity var(--gl-dur-base) var(--ease-spirit); }
:is([data-stage]:has([data-primary]:hover), [data-phase="launching"]) [data-veil] [data-aura] { opacity: 1; }
[data-veil] [data-ember] {
  fill: var(--color-spirit-core);
  opacity: 0;
  transform-box: fill-box;
  transform-origin: center;
}
[data-phase="launching"] [data-veil] [data-ember] { animation: ember 600ms var(--ease-spirit) both; }
[data-veil] [data-side] { transition: transform 360ms var(--ease-spirit); }
[data-veil] [data-layer] {
  transform-box: fill-box; /* turn each layer about its own center, not the viewBox corner */
  transform-origin: center;
  animation: veil-drift 23s var(--ease-drift) infinite alternate;
}
[data-veil] [data-layer="back"] { animation-duration: 27s; }
[data-veil] [data-layer="mid"] { animation-delay: -7s; }
[data-veil] [data-layer="front"] { animation-duration: 19s; animation-delay: -3s; }
[data-veil][data-paused] [data-layer] { animation-play-state: paused; }
[data-veil][data-variant="empty"] { opacity: 0.5; }

/* Parting. Going in, the Veil waits 120 ms for the button to start moving. */
:is([data-phase="ascending"], [data-phase="live"]) [data-veil][data-variant="stage"] {
  opacity: 0.35;
  transition: opacity 440ms var(--ease-spirit) 120ms;
}
:is([data-phase="ascending"], [data-phase="live"]) [data-veil][data-variant="stage"] [data-side] {
  transition: transform 440ms var(--ease-spirit) 120ms;
}
:is([data-phase="ascending"], [data-phase="live"]) [data-veil][data-variant="stage"] [data-side="left"] { transform: translateX(-96px); }
:is([data-phase="ascending"], [data-phase="live"]) [data-veil][data-variant="stage"] [data-side="right"] { transform: translateX(96px); }

@media (prefers-reduced-motion: reduce) {
  [data-veil] [data-layer] { animation: none; }
  [data-phase] [data-veil] [data-ember] { animation: none; }
  [data-phase] [data-veil][data-variant] [data-side] { transform: none; transition: none; }
}
```

Change the drift speed through the Web Animations API, since changing `animation-duration` would make the ribbons jump:

```ts
// src/lib/veil.ts
/** Sets the drift speed without restarting it: 1.6 while Deadlock starts, else 1.25 while Play is hovered, else 1. */
export function setVeilPace(veil: Element, rate: number) {
  for (const animation of veil.getAnimations({ subtree: true })) {
    if (animation instanceof CSSAnimation && animation.animationName === 'veil-drift') {
      animation.updatePlaybackRate(rate);
    }
  }
}
```

### Materialize

```css
[data-portrait] {
  position: relative;
  isolation: isolate;
  overflow: hidden;
}
[data-portrait] img {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: cover;
  object-position: 50% 20%;
  transition:
    opacity var(--gl-dur-materialize) var(--ease-spirit),
    scale var(--gl-dur-base) var(--ease-spirit);
}
[data-portrait]::after {
  content: "";
  position: absolute;
  inset: 0;
  background-color: var(--color-spirit-mist);
  mix-blend-mode: color; /* hue from spirit mist, light and dark from the portrait */
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--gl-dur-materialize) var(--ease-spirit);
}
[data-portrait][data-ghost] img { opacity: 0.55; }
[data-portrait][data-ghost]::after { opacity: 1; }
[data-portrait][data-dim] img { opacity: 0.45; }
@media (prefers-reduced-motion: reduce) {
  [data-portrait] img, [data-portrait]::after { transition: none; }
}
```

A peer row sets `data-ghost` on its portrait until its status is Loaded and the player isn't hidden. A hero tile without mods sets `data-dim`.

### The Ascent

The stage element carries `data-phase`, which moves through `idle`, `launching`, `ascending`, `live` and `descending`. During `ascending` and `descending`, the Play stack and the live view are both mounted, and both are absolutely positioned, so neither moves the other. Only the stage copies of the crest and the button ever move. They are drawn at full size and scaled down, so the text and the mark stay crisp, while the bar's crest stays hidden until the phase changes. When `ascend()` resolves, set `live`. That unmounts the stage stack and shows the bar crest in the same commit, so nothing flickers.

```ts
// src/lib/ascent.ts
const EASE = 'cubic-bezier(0.22, 1, 0.36, 1)';
const ASCENT_MS = 750; // the last row lands at 320 + 5 × 30 + 280 ms
const CROSSFADE_MS = 200; // reduced motion

const wait = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));
const reducedMotion = () => matchMedia('(prefers-reduced-motion: reduce)').matches;

type GlideOptions = { delay?: number; duration?: number; fade?: boolean; back?: boolean };

/**
 * Moves `el` onto the box `target` occupies, scaled to its height, and holds it there.
 * With `back`, it starts on `target` and returns home instead.
 */
function glide(el: Element, target: Element, { delay = 0, duration = 460, fade = false, back = false }: GlideOptions = {}) {
  const a = el.getBoundingClientRect();
  const b = target.getBoundingClientRect();
  const scale = b.height / a.height;
  const dx = b.left + b.width / 2 - (a.left + a.width / 2);
  const dy = b.top + b.height / 2 - (a.top + a.height / 2);
  const home: Keyframe = { transform: 'none' };
  const away: Keyframe = { transform: `translate(${dx}px, ${dy}px) scale(${scale})` };
  if (fade) {
    home.opacity = 1;
    away.opacity = 0;
  }
  const animation = el.animate(back ? [away, home] : [home, away], {
    delay,
    duration,
    easing: EASE,
    fill: back ? 'backwards' : 'forwards',
  });
  // Rejects if the element unmounts mid-glide, and then there is nothing left to hand off.
  return animation.finished.then(
    () => undefined,
    () => undefined,
  );
}

/** The stage copies that move, and the live bar slots they land in. */
export interface StageParts { mark: Element; wordmark: Element; action: Element }
export interface BarParts { mark: Element; wordmark: Element; chip: Element }

/** Play stage to live view. Resolves when the phase may become "live". */
export async function ascend(stage: StageParts, bar: BarParts): Promise<void> {
  if (document.hidden) return;
  if (reducedMotion()) return wait(CROSSFADE_MS);
  await Promise.all([
    glide(stage.action, bar.chip, { duration: 360, fade: true }),
    glide(stage.mark, bar.mark, { delay: 60 }),
    glide(stage.wordmark, bar.wordmark, { delay: 60 }),
    wait(ASCENT_MS),
  ]);
}

/** Live view back to the Play stage. Resolves when the phase may become "idle". */
export async function descend(stage: StageParts, bar: BarParts): Promise<void> {
  if (document.hidden) return;
  if (reducedMotion()) return wait(CROSSFADE_MS);
  await Promise.all([
    glide(stage.action, bar.chip, { duration: 360, fade: true, back: true }),
    glide(stage.mark, bar.mark, { delay: 60, duration: 360, back: true }),
    glide(stage.wordmark, bar.wordmark, { delay: 60, duration: 360, back: true }),
  ]);
}
```

Call `ascend()` from a `useLayoutEffect` when the phase becomes `ascending`, so the first painted frame is already part of the glide, and set `live` when it resolves unless the phase has changed since. `descend()` works the same way from `descending` to `idle`. If Play isn't the current screen, skip both and go straight to the end state.

```css
[data-stage] { position: relative; overflow: hidden; }
[data-stage-stack] {
  position: absolute;
  inset-inline: 0;
  top: 36%;
  translate: 0 -96px; /* centers the crest (mark 104 + gap 24 + wordmark 64) on the 36% line */
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
}
[data-live] { position: absolute; inset: 0; }
[data-live-bar] { position: absolute; inset: 0 0 auto; height: var(--gl-bar-h); }
[data-live-body] { position: absolute; inset: var(--gl-bar-h) 0 0; overflow-y: auto; }

[data-phase="ascending"] [data-whisper] { opacity: 0; transition: opacity 120ms linear; }
:is([data-phase="ascending"], [data-phase="descending"]) [data-live-bar] [data-crest] { visibility: hidden; }
[data-phase="ascending"] [data-live-bar] { animation: fade-in 360ms var(--ease-spirit) 280ms both; }
[data-phase="ascending"] [data-rise] { animation: rise 360ms var(--ease-spirit) 280ms both; }
[data-phase="ascending"] [data-peer-row] {
  animation: rise 280ms var(--ease-spirit) both;
  animation-delay: calc(320ms + var(--i, 0) * 30ms); /* --i is min(index, 5), set inline */
}
[data-phase="descending"] :is([data-live-bar], [data-live-body]) { opacity: 0; transition: opacity var(--gl-dur-quick) linear; }
[data-phase="descending"] [data-whisper] { animation: fade-in var(--gl-dur-base) var(--ease-spirit) 180ms both; }
[data-phase="live"][data-cold] [data-live] { animation: var(--animate-fade-in); }

@media (prefers-reduced-motion: reduce) {
  /* Nothing moves: the Play stack and the live view crossfade. */
  [data-phase] :is([data-whisper], [data-live-bar], [data-live-body], [data-rise], [data-peer-row]) {
    opacity: 1;
    animation: none;
    transition: none;
  }
  [data-phase] [data-live-bar] [data-crest] { visibility: visible; }
  [data-phase="ascending"] [data-stage-stack],
  [data-phase="descending"] [data-live] { opacity: 0; transition: opacity 200ms linear; }
  :is([data-phase="ascending"], [data-phase="live"]) [data-live],
  [data-phase="descending"] [data-stage-stack] { animation: fade-in 200ms linear both; }
}
```

`data-rise` goes on whatever arrives with your hero: the hero block, and the empty or outside-a-match message. `data-cold` marks a live view that was already live when Glamour opened.

### Migration from the current `src/index.css`

| Current | This system | Why |
| --- | --- | --- |
| `--ink` #0b0e0d | `canvas` #090E0C | Here "ink" is the text color |
| `--ink-lift` #111513, `--ink-panel` #121715 | `rail` #0D1411, `mist` #131C18 | Four named tonal steps |
| `--bone` #f1efe9 | `ink` #F1EFE9 | Same value |
| `--bone-72`, `--bone-48` | `sage` #8C9C95 | Solid, so contrast holds on every surface |
| `--fill-2` to `--fill-14` | `rail`, `mist`, `mist-high` | Solid tonal steps instead of bone alpha |
| `--emerald` #34f09e, `--emerald-hover` #5ff5b4 | `spirit` #36F1A0, `spirit-lift` #5FF5B4 | Matches the mark and icon |
| `--jade` #146b49 | `sage` for inactive icons, `spirit-track` for switches, spirit mist at 6–18% for silhouettes | Jade is 2.99:1 on canvas, under the 3:1 icons need |
| `--brass` #d4af63 | `lantern` #D8BE87 | Flat, softer, and only for attention |
| `--font-ui` with Radiance first | `font-sans` (Jost) for text, `font-name` (Radiance) for player names only | Deadlock's English UI swaps Radiance for Retail Demo, so Radiance is kept small |
| `--font-title` (Pulp) | `font-wordmark`, the wordmark only | |
| `--t-13` to `--t-56` | `text-meta` to `text-wordmark` | Roles instead of sizes |
| `--ease` | `--ease-spirit` | Same curve |
| `--rail` 64px plus a 232 px `.side-panel` overlay with a scrim | Rail at 64 px or 204 px that pushes the stage | The brief asks for a collapsible sidebar |
| `.idle-stack` centered on the window | Centered across the stage, with the crest on the 36% line | It moves with the rail |
| `.idle-mark` 64 px using `glamour-mark-alt.svg` | 104 px using `glamour-mark.svg` | New mark |
| `.play-pill` 60 px tall, 20px/600 | 56 px tall, Action type (17px/600) | |
| `.hero-name` 56px | Display (44px) | |
| `GhostlyAtmosphere` `subtle` on every non-Play screen | The Veil on Play and empty states only; `subtle` becomes the empty-state Veil | The Smoke Belongs to Moments rule |
