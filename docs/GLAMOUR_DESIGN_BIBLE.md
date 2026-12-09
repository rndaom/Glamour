# Glamour design bible

Glamour is the desktop companion for Glamour. It lets Deadlock players see each other's hero mods, and it should feel as light as the idea: press one button, play, and the people in your match show up looking the way they chose.

This bible sets the direction: how Glamour should feel, the rules that keep it that way, and how each screen behaves. Exact tokens, measurements, CSS and component specs live in [`apps/glamour/DESIGN.md`](../apps/glamour/DESIGN.md). When the two disagree on a number, DESIGN.md wins. When they disagree on intent, this file wins.

It replaces the brass Art Deco dashboard.

## One flame in the fog

Picture the Cursed Apple at night. Mist hangs over the street, green spirit steam leaks from the grates, pale ghost pigeons sit on the roofs, and a few warm lanterns burn in the windows. The scene is almost all fog, and your eye goes straight to the light.

Glamour borrows that logic, not the detail:

- **The fog is the app.** Flat, dark, quiet surfaces with lots of nothing on them.
- **There is one flame.** Spirit green marks the single thing that matters on a screen: the Play button, or the live state once Deadlock is running. It is the only thing that glows.
- **Lanterns mean attention.** Warm gold marks something worth a look, such as an update or a player waiting for your OK.
- **Ghosts take form.** Other players' looks arrive as mint silhouettes and fill in with color once their mods are ready.

What that means in practice:

- A new player knows what to do within a second: press the green button.
- The app talks like a person, not a log file. Technical facts exist, but they sit behind "Details".
- Empty space is part of the design. Half of the Play screen and at least a third of every other screen shows only canvas.

## What we left behind

| The rejected dashboard | Glamour now |
| --- | --- |
| Brass bevels, chamfered boxes, emboss, metallic gradients | Flat fills separated by small tonal steps |
| Octagon medal logo with a green diamond | The wisp G: one flat flame stroke with a pale core |
| Serif display type | Deadlock's own Oracle and Pulp, read from the player's install, with Jost for text |
| Telemetry strip ("FUSE", "Updated 2 seconds ago", "Public safe") | One status sentence. Facts live in Details. |
| Dense player table | A short list of people with plain Hide, Mute and Allow buttons |
| Ornament spread across every panel | Smoke only behind the crest, empty states and the live hero stage |
| Sanctum, Wardrobe, Diagnostics | Play, Mods, Health, Settings |

## The rules

**The One Flame Rule.** Each screen has at most one full-strength spirit element: the Play button, the live chip, or an empty state's main action. Switch tracks (spirit-track) and the 1 px sync progress line (spirit-deep) use quieter spirit tones and never compete with it. The 8 px status dots are signals and don't count.

**The Fog Is Flat Rule.** Surfaces are flat fills separated by tonal steps (canvas, rail, mist). There are no bevels, inner shadows, outlines-as-decoration or gradients. The system has exactly one gradient: the spirit aura behind the crest and in the app icon.

**The Smoke Belongs to Moments Rule.** The Veil (smoke ribbons and spectral silhouettes) appears only on the Play stage, behind empty states, and through the Play-to-Live transition. Mods, Health and Settings stay dead clean.

**The Whisper Rule.** Status is one short sentence in sage under the main action. It is never a strip, grid or table of states.

**The Details Drawer Rule.** Paths, hashes, ports, mount modes, server addresses and logs live behind a "Details" or "Advanced" disclosure. If a word needs explaining, it doesn't belong on the surface.

**The Lantern Rule.** Lantern gold means "worth a look". Rose means "broken or dangerous". Neither is ever decoration.

## Color

The palette is near-black green fog with one living green, one warm light and one warning red. Each color has a single job, which is what keeps a dark-plus-green palette from feeling generic.

| Token | Hex | Job | Contrast on canvas |
| --- | --- | --- | --- |
| canvas | `#090E0C` | App background | |
| rail | `#0D1411` | Rail, drawers, the stage band, Details blocks | |
| mist | `#131C18` | Raised quiet surfaces: fields, chips, secondary buttons, portrait wells | |
| mist-high | `#1A2520` | Selected and pressed states, the active rail item, tooltips | |
| line | `#22302A` | Dividers (decorative only) | 1.41:1 |
| edge | `#56655E` | Control boundaries on canvas and rail (3.04:1 on rail), disabled text. On mist and mist-high, boundaries use sage instead. | 3.17:1 |
| ink | `#F1EFE9` | Primary text, bone white | 16.91:1 |
| sage | `#8C9C95` | Secondary text, whispers, inactive icons | 6.77:1 |
| spirit | `#36F1A0` | The flame: primary action fill, live state | 13.19:1 |
| spirit-lift | `#5FF5B4` | Hover on the flame | |
| spirit-deep | `#28D489` | Pressed flame, the sync progress line | |
| spirit-track | `#17573B` | Switch on-track (spirit at 32%, flattened). The ink thumb carries the state at 7.42:1. | |
| spirit-mist | `#9FFFD6` | The Veil's ribbons and silhouettes, the ghost tint on portraits, focus rings | 16.44:1 |
| spirit-core | `#E8FFF4` | The mark's pale core, the launch ember | |
| lantern | `#D8BE87` | Attention: updates, warnings, choices waiting on you | 10.78:1 |
| rose | `#E25D6A` | Errors and danger only | 5.56:1 |
| tile | `#0A100E` | App icon ground only | |

Text on the flame is canvas (13.19:1 on spirit, 10.07:1 on spirit-deep). Secondary text is always the solid sage color, never ink at reduced opacity, so contrast stays predictable on every surface.

Rough proportions on any screen: about 85% canvas, rail and mist; about 10% ink and sage text; 5% or less spirit. Lantern and rose appear only when a state calls for them.

## Type

Glamour speaks in Deadlock's own voice for names and headings and in a clean geometric sans for everything you read.

| Role | Face | Used for |
| --- | --- | --- |
| Wordmark | Deadlock Pulp (fallback Jost 700) | The GLAMOUR wordmark on the stage and in the live bar. Nothing else. |
| Display and headings | Deadlock Oracle (fallback Barlow Condensed) | Your hero's name in the live view, screen titles, section titles, hero names in Mods |
| Text | Jost, with Plus Jakarta Sans for the Vietnamese glyphs Jost lacks | Body copy, buttons, rail labels, whispers, captions |
| Player names | Deadlock Radiance (fallback Jost 600) | Names of the players in your match, so the people from the game speak in the game's text face |
| Details | JetBrains Mono | Hashes, paths and logs, only inside Details and Advanced |

**Your fonts, never ours.** Oracle, Pulp and Radiance are Valve's typefaces. Glamour never bundles, copies, caches or uploads them. At startup it reads them from the player's own install (`game/citadel/panorama/fonts/`), registers them in memory for that session, and forgets them on exit. If Deadlock isn't found, the bundled fallbacks take over and every layout still holds.

The brief's names are aliases for Valve's real families:

| Alias | Valve family | Files |
| --- | --- | --- |
| DeadlockOracle | VALVE Oracle | `valveoracle-medium.ttf`, `valveoracle-semibold.ttf` |
| DeadlockPulp | VALVE Pulp | `valvepulp-bold.ttf` |
| DeadlockRadiance | Radiance | `radiance-regular.otf`, `radiance-semibold.otf` |

Jost holds the text role on purpose. Deadlock ships Jost in the same fonts folder, so the text voice matches the game, and the bundled copy (via `@fontsource/jost`) means text metrics never depend on whether the install was found. Radiance stays small: Deadlock's own English UI swaps it for Retail Demo (see `fonts.conf`), so Glamour uses it for player names only.

Type rules:

- Sentence case everywhere. The GLAMOUR wordmark is the only uppercase text in the app.
- No eyebrow labels, no tracked small caps, no label stacked on top of a heading.
- One display-size line per screen at most.
- Numbers that change (counts, the storage slider's value) use tabular figures so they don't jitter.

## The mark and the app icon

The mark is a single flat flame stroke that curls into a G. Its body is two offset circles, so the stroke swells smoothly from a thin right side to a heavy lower left. A tongue curls into the counter to make the G, and the top flicks up into a hooked flame tip. A pale core (spirit-core) lines the inside of the heaviest part, like the hottest part of a flame. The construction follows Deadlock's flat spirit art: emerald ribbons with sharp hooked tips and pale centers, with no shading or outlines.

- **Files.** `apps/glamour/public/glamour-mark.svg` (64 unit grid, transparent) and `apps/glamour/src-tauri/icons/icon.svg` (1024 tile).
- **Colors.** Spirit `#36F1A0` with a spirit-core `#E8FFF4` crescent. Nothing else.
- **Sizes.** Crisp from 16 px up. Use 24 px in the rail, 104 px on the stage, 28 px in the live bar, 48 px in empty states.
- **Clear space.** Keep a quarter of the mark's height clear on every side.
- **Grounds.** The mark is drawn for dark grounds (canvas, rail, tile). On light grounds, use the app icon tile instead, because the pale core disappears on white.
- **The icon.** The same mark on a flat `#0A100E` rounded tile (896 px inside 1024, 208 px corner radius) with a soft spirit aura behind it. It has no rim, emboss or filigree. Generate the platform PNG, ICO and ICNS files from `icon.svg` with `npx tauri icon src-tauri/icons/icon.svg`.
- **Don't** recolor the mark, add strokes or glows to it, set it in a circle or medal, rotate it, or animate its shape. It may fade, move and scale (the crest glides into the live bar).

## Atmosphere: the Veil

The Veil is Glamour's smoke: a few flat ghost ribbons curling up behind the focal point, plus at most one group of spectral silhouettes (ghost pigeons on a roofline, a hooded spirit). It is the one place the app is allowed to be atmospheric, so it has strict limits.

| Moment | What shows |
| --- | --- |
| Play, idle | The full Veil: up to three ribbons rising behind the crest, the spirit aura, the stage band, and optionally one silhouette group |
| Play, launching | The ribbons drift faster and the aura brightens slightly. A spirit-core ember may flare once. |
| Play, live | The Veil parts to the sides and settles at 35% of its idle strength behind your hero's name |
| Empty states | One ribbon and the aura at half strength, behind the empty-state message |
| Mods, Health, Settings | Nothing |

How to draw it:

- Flat shapes only, filled with spirit-mist at low opacity: back ribbon 6%, middle 10%, front 14%, silhouettes up to 18%. Where layers overlap, the overlap simply reads a little brighter, like real smoke.
- Ribbons are long tapered strokes with sharp hooked tips, built the same way as the mark. They are never soft clouds, blurs or particle fields.
- Silhouettes are single flat shapes (pale heads with dark eye cutouts for the ghost pigeons, a roofline cut from canvas). Never draw Deadlock heroes or other Valve characters. Hero imagery comes only from portraits in the player's own install.
- The stage band is one flat diagonal block of the rail color at about 62°, behind the crest. It echoes the color blocking in Deadlock's character art.
- The aura is a soft radial glow of spirit behind the crest, matching the one in the app icon. It is the system's only gradient.
- Keep the Veil thin behind text. Where layers stack behind the whisper or any sage text, their combined strength stays at or below 14% (sage stays at 4.84:1). Ink text can sit on the full stack.

How it moves:

- Each ribbon drifts on its own slow loop between 18 and 28 seconds (for example 19 s, 23 s and 27 s, so they never line up), using only transform and opacity, and moving no more than 3% of the stage.
- Hovering Play stokes the aura by 8% and speeds the drift up a little.
- Reduced motion freezes the Veil in its resting pose. A hidden or minimized window pauses it.

## Layout

The window opens at 1240 × 800 and can shrink to 960 × 640. Everything sits on a 4 px rhythm, mostly 8, 16, 24, 32, 48, 64 and 96.

- **Rail.** A flat column on the left, 64 px collapsed and 204 px expanded.
- **Stage.** Everything right of the rail. On Play it is one open composition centered in the stage.
- **Column.** Mods, Health and Settings use a left-aligned column that starts 96 px from the rail (48 px below 1100 px wide). Text columns are at most 720 px wide, and the Mods grid at most 960 px.
- **Emptiness.** Measured on a 1280 × 800 screenshot, at least 50% of the Play idle stage and 35% of other screens shows nothing but canvas, the band or the Veil.

## The rail

The rail is the only navigation: four items and a status dot, quiet enough to forget.

- **Items.** Play (`Play`), Mods (`Drama`), Health (`HeartPulse`) and Settings (`Settings2`), all lucide icons at 20 px with a 1.5 stroke.
- **States.** Inactive icons are sage. Hover turns them ink. The current screen gets an ink icon on a mist-high pill. Spirit never appears in the rail except in the live dot.
- **Collapse.** Collapsed is the default. The mark at the top of the rail is the toggle: on hover or focus it crossfades to the panel icon. Ctrl+B toggles it too. The width animates over 280 ms and pushes the stage. Labels fade in once the rail has mostly opened and fade out before it closes. The choice is remembered.
- **Tooltips.** When collapsed, each item shows its label in a small tooltip after a short hover.
- **Live dot.** A small dot at the bottom of the rail tells you the state without words. Sage means idle. Spirit, breathing slowly, means Deadlock is live. Lantern means something is worth a look. Rose means something is broken. Expanded, it gains a short label ("In a match", "Update ready").

## Play to Live: the Ascent

This is the signature moment. When Deadlock goes live, the crest rises out of the way and the match comes forward. It should feel like smoke clearing, not a page change.

1. **Press.** The Play button dips to 98% in 80 ms and springs back over 160 ms. Its label becomes "Starting Deadlock" with a small spinner. The Veil quickens.
2. **Deadlock goes live** (detected by the agent; also the trigger when the player starts Deadlock from Steam):

| Time | What happens |
| --- | --- |
| 0 to 120 ms | The whisper fades out |
| 0 to 360 ms | The Play button morphs into the small live chip in the bar ("In a match", with a breathing dot) |
| 60 to 520 ms | The mark and wordmark glide up into the live bar (mark 104 to 28 px, wordmark 64 to 20 px) |
| 120 to 560 ms | The Veil parts to the sides and settles at 35% |
| 280 to 640 ms | The live bar fades in and your hero's name rises 12 px into place |
| 320 to 750 ms | Player rows rise after it, 30 ms apart (the first six animate, the rest appear with the sixth) |

All of it uses one ease-out curve, `cubic-bezier(0.22, 1, 0.36, 1)`.

- **Return.** When Deadlock closes, the same story plays backwards in about 420 ms and the Veil gathers again.
- **Reduced motion.** Idle and live crossfade over 200 ms with nothing moving.
- **Opening Glamour mid-match.** It shows the live view straight away with a plain 240 ms fade, without the Ascent.
- **Hidden window.** If the window is hidden or minimized, it jumps to the end state.
- **Launch failure.** If Deadlock hasn't gone live after 90 seconds, the button returns and the whisper explains in one sentence with a rose dot: "Deadlock didn't start. Try again, or start it from Steam."

## Progressive disclosure

The surface says what happened in plain words. Details say how.

| Technical fact | Where it lives | What the surface says |
| --- | --- | --- |
| Mount mode (FUSE, WebDAV), bridge port, agent PID and version | Health, Details | "Glamour is connected to Deadlock" or the problem in plain words |
| `gameinfo.gi` state | Health, Details; its fix is a plain button | "Deadlock isn't loading Glamour's files" with "Repair" |
| Steam paths, account IDs, launch options | Settings, Advanced | "Enabled in Steam" |
| Server address | Settings, Advanced | Nothing, unless it's unreachable |
| Mod hashes, peer IDs, raw sync status | Each player row's Details | "Midnight Gala on Haze" |
| Quarantined hashes | Settings, Advanced, "Blocked files" | "Blocked for safety" on the affected row |
| Logs and the health report | Health, Details | A one-line summary |
| Uninstall | Settings, Advanced | "Remove Glamour from Steam" |

Disclosures are plain text buttons with a chevron ("Details", "Advanced", "Show 9 passing checks"). They start closed every time.

## The four screens

### Play

Play is a stage, not a dashboard. When idle it holds the mark, the GLAMOUR wordmark, one button and one whisper, centered over the Veil, with everything else empty.

| Situation | Button | Whisper |
| --- | --- | --- |
| Ready | Play Deadlock | "12 mods ready", or "Add mods in Mods to change how heroes look." when there are none |
| First launch, Steam not set up | Enable in Steam | "Glamour adds itself to Deadlock's launch options in Steam." |
| Setup while Steam is running | Enable in Steam | Inline confirm: "Steam needs to restart to finish." with Restart Steam and Not now |
| Deadlock not found | Find Deadlock | "Glamour couldn't find Deadlock. Point it to the install folder." |
| Update available | (unchanged) | A lantern dot and "Glamour 0.1.4 is ready" that opens Settings, Updates |
| Something broken | (unchanged) | A rose dot and "Something needs fixing" that opens Health |

Only one whisper shows at a time, in that order of importance: broken, setup, update, ready.

**Live.** After the Ascent, the live bar sits along the top: the mark and small wordmark on the left and the live chip on the right ("In a match", "In the hideout" or "Deadlock is running"). While mods download, a 1 px spirit line along the bar's bottom edge fills from left to right.

Below the bar, the live view:

- **Your hero.** Your hero's name in Oracle at display size with your look under it in sage ("Midnight Gala skin, Velvet voice", or "Default look").
- **Players using Glamour.** One row per player: portrait, name (Radiance), what they're wearing ("Midnight Gala on Haze") or a status word, and plain buttons on the right. Each row has its own Details.
- **Materialize.** Portraits start as mint ghosts (dimmed and tinted spirit-mist). When a player's look is ready, the portrait fills in with full color over 600 ms. Blocked or hidden players stay ghosts.
- **Outside a match** ("Deadlock is running", menus): "Join a match and players using Glamour show up here."
- **Empty** (in a match, nobody else uses Glamour): Veil-backed, "No one else in this match uses Glamour yet." with "Your own mods are still active." under it.

### Mods

Mods is your wardrobe: which skin and voice each hero wears, and what you share.

- **Header.** The title "Mods" with one sage line under it ("12 mods across 7 heroes"), then a search field, a filter (All heroes / With mods) and an "Add mod" button. Players can also drop a `.vpk` anywhere on the window.
- **Hero grid.** Portrait tiles (3:4) with the hero's name and a sage caption ("2 skins, 1 voice"). Heroes without mods are dimmed, not hidden.
- **Hero drawer.** Opens from the right, 440 px wide. It holds the portrait and name, Skin and Voice choices (each including "Default"), and two switches, "Share my look" and "Show other players' looks". Details shows file names, sizes, sources and hashes.
- **Packs.** Multi-hero packs are listed under the grid with one switch each.
- **Empty state.** Veil-backed, "Add your first mod" with "Drop a .vpk here or choose a file." and a "Choose a file" button. This is the one place on Mods where the flame appears.

### Health

Health answers one question: is everything working?

- **Summary.** One sentence: "Everything looks good." or "2 things need a look."
- **Problems first.** Only warnings (lantern dot) and failures (rose dot) are listed, each with a plain summary and a Fix button when the backend offers one: Enable in Steam, Sync now, Repair, Clear blocked files.
- **Passing checks.** Collapsed behind "Show 9 passing checks".
- **Details.** "Copy report" (the redacted report), "Open logs folder", and the recent log lines in mono.

### Settings

Settings is a single quiet column of switches and short captions, grouped into sections.

- **Privacy and safety.** "Hide mature content", and "Streamer mode" ("Only show looks marked safe").
- **Syncing.** "Sync looks with other players", "Allow new players automatically" ("When off, you approve each player once."), and "Match other players' choices" ("If someone uses no mods, you see their hero's default look.").
- **Storage.** "Space for other players' mods" (a slider) and "Clear downloaded mods".
- **Allowed players.** The players you've allowed, each with Remove.
- **Updates.** The current version, "Check for updates", and the release notes when an update is ready.
- **Advanced** (closed by default). Server address, maximum download wait, Blocked files, folder shortcuts, and "Remove Glamour from Steam" in rose. Removal asks for confirmation inline, with one choice, "Keep my mods and settings", on by default.

## Voice

Glamour talks like a friend who set this up for you: short, specific and calm.

- Say what happened and what to do next, in one sentence.
- Use the player's words: mods, looks, skins, voices, players, match. Avoid sync engine, slice, peer, payload, VPK (except in "Drop a .vpk"), quarantine and mount.
- Don't apologize, exclaim, or tell people what they just saw.

Player status words:

| Sync status | What the row says | Buttons |
| --- | --- | --- |
| Loaded | "Midnight Gala on Haze" | Hide, Mute |
| Downloading | "Downloading" | Hide, Mute |
| Download missed the match start (`missedWindow`) | "Shows next match" | Hide, Mute |
| Vanilla fallback | "Default look" | Hide, Mute |
| Blocked: unverified upload | "Needs your OK" (lantern) | Allow, Hide |
| Blocked: NSFW | "Hidden: mature content" | (none; change it in Settings) |
| Blocked: safety | "Blocked for safety" (rose) | (none) |
| Hidden by you | "Hidden by you" | Show |
| Muted by you | "Muted" (with the look) | Unmute |

## Accessibility and motion

- Text meets 4.5:1 and control boundaries meet 3:1 on their real backgrounds. The contrast column above lists the checked pairs.
- Every control is reachable by keyboard, and focus is a 2 px spirit-mist ring with a 2 px gap.
- State changes that matter (Deadlock live, a player waiting for approval, a failed fix) are announced through a polite live region in plain words.
- Motion uses transform and opacity only. The one exception is the rail's width, which animates so the stage can follow it. Nothing loops except the Veil's drift, the live dot's breathing and the launch spinner. Under reduced motion the drift and the breathing stop.
- Color never carries meaning alone: every dot has a word next to it, or a label when the rail is expanded.

## Checklist for new work

1. Does the screen have one obvious thing to do, and at most one spirit element?
2. Is there a sentence a non-technical player would understand, and is everything technical behind Details or Advanced?
3. Is the Veil only where a moment calls for it?
4. Are all surfaces flat tonal steps, with no borders, shadows or gradients added for decoration?
5. Do headings use Oracle and text use Jost, with sentence case throughout?
6. Is at least a third of the screen empty?
7. Does it work at 960 × 640, with the keyboard, and with reduced motion?
