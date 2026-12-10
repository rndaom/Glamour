---
name: Glamour
description: Visual system for Glamour, the desktop app and in-game drawer for the Glamour Deadlock mod.
colors:
  ink: "#0A0E11"
  well: "#0C1114"
  slate-1: "#10161A"
  slate-2: "#151D22"
  surface-hover: "#1B262C"
  hair: "#212D33"
  hair-soft: "#182227"
  ring-hover: "#2F4049"
  ring-off: "#34454E"
  track: "#26343B"
  bone: "#F0F6F4"
  emerald: "#1EF29B"
  emerald-bright: "#62F9BD"
  emerald-hover: "#43F5AD"
  emerald-mid: "#08B978"
  emerald-sea: "#0BC27D"
  emerald-deep: "#06573D"
  mint: "#8FFFD0"
  pine: "#0C2A21"
  pine-2: "#113A2C"
  edge: "#0E9466"
  edge-soft: "#14503B"
  on-emerald: "#04140E"
  jade-icon: "#5A9A85"
  brass: "#DFC07A"
  brass-ink: "#262114"
  brass-edge: "#6F6038"
  danger: "#E25D6A"
typography:
  title:
    fontFamily: "DeadlockPulp, DeadlockOracle, Barlow Condensed, sans-serif"
  display:
    fontFamily: "DeadlockOracle, Barlow Condensed, sans-serif"
  ui:
    fontFamily: "DeadlockRadiance, Jost, Plus Jakarta Sans, sans-serif"
  mono:
    fontFamily: "JetBrains Mono, monospace"
  scale: ["12px", "13px", "15px", "20px", "32px", "56px"]
rounded:
  card: "16px"
  pill: "999px"
---

# Design System: Glamour

## Overview

Glamour looks like its mark: the spirit-ribbon `G` with the open eye. The mark is built from flat planes that step pine, sea-jade, emerald and mint, cut against each other with hard edges and no outlines. Every surface in the app and in the in-game drawer uses the same construction. Colour changes in steps, never in soft falloffs. Light is a lighter plane, shadow is a deeper plane, and neither is a glow.

The ground is near-black ink with a cool cast. Surfaces are flat slate steps separated by 1 px hairlines. Emerald is reserved for the thing you act on and the thing that is live. Atmosphere comes from the spirit veil behind the Play stage, not from effects on controls.

This file holds the exact values. The implementation is `src/index.css` (desktop), `src/components/GhostlyAtmosphere.tsx` and `ghostlyMistTiles.ts` (mist), and `panorama/styles/glamour_drawer.css` (in-game).

## Colors

### Ground and surfaces
- **Ink** `#0A0E11`: app background and the in-game drawer.
- **Well** `#0C1114`: inputs, segmented tracks, recessed areas. Always with a hair ring.
- **Slate 1** `#10161A`: cards and rows.
- **Slate 2** `#151D22`: raised controls, switch off-track, quiet hover.
- **Surface hover** `#1B262C`: hover fill on slate.
- **Hair** `#212D33` and **hair soft** `#182227`: dividers and card rings.
- **Ring hover** `#2F4049`, **ring off** `#34454E`: neutral control boundaries. **Track** `#26343B`: neutral fills and scrollbar thumbs.

### Text
- **Bone** `#F0F6F4`: primary text. Secondary text is bone at 72% and 56% on desktop. The in-game drawer uses the solid equivalents `#B4C0BE` and `#8A9A96`, both at least 4.5:1 on ink.

### Emerald, from the mark
- **Emerald** `#1EF29B`: primary actions, the on state, the live signal.
- **Emerald bright** `#62F9BD` and `#0CCB86`: the lighter top lip and deeper bottom lip on an emerald fill.
- **Emerald hover** `#43F5AD`: hover on emerald fills, with **mint** `#8FFFD0` as its top lip.
- **Mint** `#8FFFD0`: focus rings, sparks and rim light.
- **Pine** `#0C2A21` and **pine 2** `#113A2C`: selected and active surfaces. Pine 2 is the light plane on crests and banners only.
- **Edge** `#0E9466` and **edge soft** `#14503B`: the 1 px ring on pine surfaces.
- **On emerald** `#04140E`: text and thumbs on emerald fills.
- **Jade icon** `#5A9A85`: inactive rail icons.
- **Emerald mid** `#08B978`, **sea** `#0BC27D`, **deep** `#06573D`: mist tones and mark midtones.

### Signals
- **Brass** `#DFC07A` on **brass ink** `#262114` with a **brass edge** `#6F6038` ring: warnings, offline, needs approval, and the hero you are playing now.
- **Danger** `#E25D6A`: errors and destructive actions only. In-game, on `#2A1418` with a `#6B2F37` ring and `#F0949D` text.

## Rules

**Cel lips, not gradients.** An emerald solid is a flat fill with a hard-stepped lighter lip along its top edge and a deeper lip along its bottom edge, like the stepped planes in the mark. On desktop the lips are the `--lip` (2 px top, 3 px bottom) and `--lip-lg` (3 px top, 5 px bottom) inset shadows. Panorama has no inset shadow, so the same lips are a vertical hard-stop linear gradient there. Pine surfaces and switches stay flat.

**Selected is pine with an edge.** Selected, active and pressed states are a pine fill with a full 1 px edge ring. Never a white fill, never a bar down one side.

**No glow.** No zero-offset coloured shadows, no text shadows, no backdrop blur, no drop-shadow filters. Only overlays that float above the app carry a shadow, and it is neutral black with an offset and blur.

**Hairlines for structure.** Cards are slate 1 with a 1 px hair ring and a 16 px radius, and no shadow. Hover changes the ring, not the elevation.

**One colour, one meaning.** Emerald is action and live state. Brass is "worth a look". Danger is broken or destructive. None of them is decoration. The mark's eye is never recoloured.

**Motion is cheap and can stop.** Animation uses transform and opacity only, pauses when the window is hidden, has a static mode for software renderers and honours reduced motion.

## Typography

- **Title**: DeadlockPulp (the player's local VALVE Pulp), falling back to DeadlockOracle and Barlow Condensed. Wordmark and screen titles.
- **Display**: DeadlockOracle, falling back to Barlow Condensed.
- **UI**: DeadlockRadiance, falling back to Jost and Plus Jakarta Sans. Everything you read.
- **Mono**: JetBrains Mono, for paths and technical detail only.
- Scale: 12, 13, 15 (body), 20, 32, 56 px. Line height 1.5 for body.

The in-game drawer uses Deadlock's own families directly: `oracle` for the title and tile names, `block` for uppercase labels, `sans` for body.

## Components

- **Primary button**: emerald with cel lips, on-emerald label, pill. Hover swaps to emerald hover.
- **Secondary button**: slate 2 with a hair ring. Hover is surface hover with an edge ring.
- **Switch**: 44×26 slate 2 track with a ring-off ring and a bone-56 thumb. On is flat emerald with an on-emerald thumb. Hover ring is edge.
- **Segmented control**: well track with a hair ring; the selected segment is pine with an edge ring and a bone label.
- **Card and row**: slate 1, hair ring, 16 px radius. Selected rows are flat pine with an edge ring.
- **Input**: well with a hair ring, ring hover on hover, and an emerald-mid ring on focus (edge in-game). Keyboard focus elsewhere is a 2 px mint outline with a 3 px offset.
- **Status tags**: pine with an edge-soft ring for good, brass ink with a brass edge for warnings, danger ink for blocked.
- **Scrollbar**: 10 px, track-coloured thumb, edge-soft on hover.

## The spirit veil

`GhostlyAtmosphere` draws the atmosphere as flat shapes, not as blur.

- Layers, back to front: sky bars, far bank, mid bank, near bank, sparks, motes.
- **Banks** are three opaque stratus banks in depth tones, built from flat rounded bars. Each track is one tile wider than the viewport and slides left by one tile while the bank swells a few pixels up and down. The tiles are generated into `ghostlyMistTiles.ts` (`MIST_FAR`, `MIST_MID`, `MIST_NEAR`, `MIST_SKY`).
- **Sparks** are four-point mint stars that twinkle. **Motes** are small mint squares that rise and fade.
- Variants: `idle`; `launching`, where the banks rise toward the mark; `live`, where they settle low; and `subtle` for the content screens, where the mist drops out of the way and nothing animates.
- Nothing sits behind the mark or the Play button: no halo, no rings, no shafts or beams of light.
- No blur, no glow, no gradients, no translucency.
- Linux WebKitGTK paints in software. There `App.tsx` steps looping animations every 50 ms, and the banks use bitmap copies of the tiles (`public/mist-*.png`, 1x and 2x) at native size, moved in whole pixels.

## The mark

`public/glamour-mark.png` is the 1024 px transparent master. Each place the mark appears loads a copy rasterised at its exact size, with a 2x copy in `srcSet` (`glamour-mark-32.png` and `-64` for the rail, `-132` and `-264` for the home screen), so it is never resampled on screen. The platform icons in `src-tauri/icons/` are rasterised from the same master. The mark is flat planes in the app's own tokens and nothing else: `--emerald` body, `--emerald-bright` highlight, `--emerald-sea`, `--edge` and `--emerald-deep` shade steps, `--bone` crescent and eye white, `--ink` pupil. It has no gradients and no baked aura; it sits directly on ink.

## In-game drawer

`panorama/styles/glamour_drawer.css` applies the same system inside Deadlock's Escape menu.

- The drawer is ink at near-full opacity with a hair ring, a 14 px radius and a neutral black drop shadow. The backdrop dims the game in stepped flat bands rather than a smooth fade.
- The header is flat ink: the title, the close button and the tab row over a hairline.
- Tabs underline in emerald. Filter pills, segments and mini toggles select to pine with an edge ring.
- Hero tiles are slate 1 with a hair ring. A hero with an active mod gets an edge ring, the hero being played gets a brass ring and a brass "NOW" tag, and hover moves the ring to emerald.
- Apply Skin Now and Allow are emerald with cel lips. The on state of switches is flat emerald.
- Mod rows sit in soft hairline rings. The selected row is flat pine with an edge ring.
- Status gems are flat diamonds with no glow: emerald when live, brass when offline.
