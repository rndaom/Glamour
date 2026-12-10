import type { CSSProperties } from 'react';
import { MIST_FAR, MIST_MID, MIST_NEAR, MIST_SKY } from './ghostlyMistTiles';

/**
 * Cel-shaded spirit-mist backdrop for Glamour.
 *
 * - `idle`      three flat fog banks drift and swell under a few sparks and rising motes.
 * - `launching` the banks rise toward the logo.
 * - `live`      the banks settle low so the match view stays calm.
 * - `subtle`    a low strip of mist for secondary screens (Mods, Health, Settings).
 *
 * Every shape is a flat, hard-edged, opaque plane in the logo's tones: no blur, no glow, no gradients,
 * no translucency. Layers move only with `transform`, `translate` and `opacity`.
 * Mist banks are seamless tiles (see ghostlyMistTiles.ts): each track is one tile wider than
 * the viewport and slides left by exactly one tile.
 */
export type GhostlyAtmosphereVariant = 'idle' | 'launching' | 'live' | 'subtle';

export interface GhostlyAtmosphereProps {
  variant?: GhostlyAtmosphereVariant;
  /** Freeze the drift, e.g. while the window is hidden or minimized. */
  paused?: boolean;
  className?: string;
  style?: CSSProperties;
}

const SPARK_PATH = 'M0,-8Q1.1,-1.1 8,0Q1.1,1.1 0,8Q-1.1,1.1 -8,0Q-1.1,-1.1 0,-8Z';

interface Spark {
  x: string;
  y: string;
  size: number;
  dur: number;
  delay: number;
  o: number;
}

const SPARKS: Spark[] = [
  { x: '9%', y: '16%', size: 9, dur: 5.2, delay: -1.1, o: 0.7 },
  { x: '19%', y: '41%', size: 6, dur: 6.4, delay: -3.4, o: 0.45 },
  { x: '27%', y: '9%', size: 7, dur: 4.4, delay: -2.2, o: 0.55 },
  { x: '33%', y: '27%', size: 10, dur: 5.8, delay: -0.6, o: 0.8 },
  { x: '67%', y: '12%', size: 8, dur: 4.8, delay: -2.9, o: 0.6 },
  { x: '73%', y: '36%', size: 6, dur: 6.9, delay: -1.7, o: 0.5 },
  { x: '84%', y: '21%', size: 10, dur: 5.5, delay: -3.8, o: 0.75 },
  { x: '92%', y: '44%', size: 7, dur: 6.1, delay: -4.6, o: 0.55 },
];

// Motes: small flat diamonds that lift off the fog line and fade, as [x, bottom, size, seconds, delay, sideways px].
const MOTES: [string, string, number, number, number, number][] = [
  ['14%', '30vh', 5, 17, -3, 18],
  ['31%', '24vh', 4, 21, -12, -14],
  ['46%', '33vh', 6, 15, -8, 10],
  ['62%', '26vh', 4, 19, -1, -20],
  ['78%', '31vh', 5, 16, -10, 14],
  ['89%', '23vh', 4, 22, -15, -10],
];

const CSS = `
.ga-root {
  position: absolute;
  inset: 0;
  overflow: hidden;
  pointer-events: none;
  user-select: none;
  contain: strict;
  background: #0a0e11;
  --ga-ease: cubic-bezier(0.22, 1, 0.36, 1);
  --ga-slow: cubic-bezier(0.33, 0, 0.2, 1);
}
.ga-layer {
  position: absolute;
  inset: 0;
  transition: transform 1100ms var(--ga-slow), opacity 900ms var(--ga-slow);
}

/* Veil mist banks: one tile wider than the viewport, sliding left by one tile. */
.ga-bank {
  top: auto;
  bottom: var(--b);
  height: var(--h);
  --tw: calc(var(--h) * var(--ratio));
  animation: ga-swell var(--swell) ease-in-out infinite alternate;
}
.ga-bank::after {
  content: '';
  position: absolute;
  left: 0;
  right: 0;
  top: calc(100% - 1px);
  height: 70vh;
  background: var(--floor);
}
.ga-sky {
  bottom: auto;
  top: 3vh;
  height: var(--h);
  --tw: calc(var(--h) * var(--ratio));
}
.ga-track {
  position: absolute;
  top: 0;
  left: 0;
  width: calc(100% + var(--tw));
  height: 100%;
  background-image: var(--img);
  background-repeat: repeat-x;
  background-size: var(--tw) 100%;
  will-change: transform;
  animation: ga-drift var(--dur) linear infinite;
  animation-delay: var(--delay);
}
.ga-sky .ga-track { animation-direction: reverse; }
.ga-bank-far { --h: clamp(240px, 37.5vh, 440px); --b: 21vh; --floor: #101e22; --swell: 11s; --lift: 4px; }
.ga-bank-mid { --h: clamp(210px, 32.5vh, 380px); --b: 8vh; --floor: #0c231f; --swell: 9s; --lift: 6px; }
.ga-bank-near { --h: clamp(180px, 27.5vh, 330px); --b: -5vh; --floor: #0a2920; --swell: 7s; --lift: 8px; }
.ga-sky { --h: clamp(160px, 30vh, 320px); }

/* Software compositing (Linux WebKitGTK) repaints every frame on the CPU: bitmap copies of the tiles
   at their native 1800px width, moved a whole pixel at a time, make each repaint a straight copy. */
:root[data-software-renderer] .ga-sky { --h: 240px; }
:root[data-software-renderer] .ga-bank-far { --h: 300px; animation-timing-function: steps(8); }
:root[data-software-renderer] .ga-bank-mid { --h: 260px; animation-timing-function: steps(12); }
:root[data-software-renderer] .ga-bank-near { --h: 220px; animation-timing-function: steps(16); }
:root[data-software-renderer] .ga-track { image-rendering: pixelated; animation-timing-function: steps(1800); }
:root[data-software-renderer] .ga-sky .ga-track { background-image: image-set(url('/mist-sky.png') 1x, url('/mist-sky-2x.png') 2x); }
:root[data-software-renderer] .ga-bank-far .ga-track { background-image: image-set(url('/mist-far.png') 1x, url('/mist-far-2x.png') 2x); }
:root[data-software-renderer] .ga-bank-mid .ga-track { background-image: image-set(url('/mist-mid.png') 1x, url('/mist-mid-2x.png') 2x); }
:root[data-software-renderer] .ga-bank-near .ga-track { background-image: image-set(url('/mist-near.png') 1x, url('/mist-near-2x.png') 2x); }

/* Sparks: flat four-point stars. */
.ga-spark {
  position: absolute;
  left: var(--x);
  top: var(--y);
  width: var(--s);
  height: var(--s);
  margin: calc(var(--s) / -2) 0 0 calc(var(--s) / -2);
  opacity: var(--o);
  animation: ga-twinkle var(--dur) ease-in-out infinite;
  animation-delay: var(--delay);
}
.ga-spark svg { display: block; width: 100%; height: 100%; overflow: visible; }
.ga-mote {
  position: absolute;
  left: var(--x);
  bottom: var(--y);
  width: var(--s);
  height: var(--s);
  background: #62f9bd;
  opacity: 0;
  animation: ga-rise var(--dur) linear infinite;
  animation-delay: var(--delay);
}

@keyframes ga-drift {
  to { transform: translate3d(calc(var(--tw) * -1), 0, 0); }
}
@keyframes ga-swell {
  from { translate: 0 calc(var(--lift) * -1); }
  to { translate: 0 var(--lift); }
}
@keyframes ga-rise {
  0% { opacity: 0; transform: translate3d(0, 0, 0) rotate(45deg); }
  12% { opacity: 0.7; }
  70% { opacity: 0.5; }
  100% { opacity: 0; transform: translate3d(var(--dx), -36vh, 0) rotate(45deg); }
}
@keyframes ga-twinkle {
  0%, 100% { opacity: calc(var(--o) * 0.2); transform: scale(0.5); }
  50% { opacity: var(--o); transform: scale(1); }
}

/* launching: the banks rise. */
.ga-root[data-variant='launching'] .ga-bank-far { transform: translate3d(0, -2vh, 0); }
.ga-root[data-variant='launching'] .ga-bank-mid { transform: translate3d(0, -4vh, 0); }
.ga-root[data-variant='launching'] .ga-bank-near { transform: translate3d(0, -6vh, 0); }

/* live: the mist settles low. */
.ga-root[data-variant='live'] .ga-bank-far { transform: translate3d(0, 26vh, 0); }
.ga-root[data-variant='live'] .ga-bank-mid { transform: translate3d(0, 15vh, 0); }
.ga-root[data-variant='live'] .ga-bank-near { transform: translate3d(0, 8vh, 0); }
.ga-root[data-variant='live'] .ga-sparks { opacity: 0.6; }

/* subtle: a low strip of mist under secondary screens. */
.ga-root[data-variant='subtle'] .ga-bank-far { transform: translate3d(0, 40vh, 0); opacity: 0; }
.ga-root[data-variant='subtle'] .ga-bank-mid { transform: translate3d(0, 27vh, 0); }
.ga-root[data-variant='subtle'] .ga-bank-near { transform: translate3d(0, 15vh, 0); }
.ga-root[data-variant='subtle'] .ga-sky,
.ga-root[data-variant='subtle'] .ga-sparks { opacity: 0; }

/* Nothing animates under a work screen: the strip is hidden or covered there. */
.ga-root[data-variant='subtle'] * { animation-play-state: paused; }

.ga-root[data-paused] * { animation-play-state: paused !important; }

@media (prefers-reduced-motion: reduce) {
  .ga-root * {
    animation: none !important;
    will-change: auto !important;
  }
  .ga-root .ga-layer { transition: opacity 200ms linear; }
}
`;

function tile(mist: { ratio: number; image: string }, dur: number, delay: number): CSSProperties {
  return { '--ratio': mist.ratio, '--img': mist.image, '--dur': `${dur}s`, '--delay': `${delay}s` } as CSSProperties;
}

export function GhostlyAtmosphere({
  variant = 'idle',
  paused = false,
  className,
  style,
}: GhostlyAtmosphereProps) {
  return (
    <div
      aria-hidden="true"
      className={className ? `ga-root ${className}` : 'ga-root'}
      data-variant={variant}
      data-paused={paused ? '' : undefined}
      style={style}
    >
      <style href="glamour-ghostly-atmosphere" precedence="default">
        {CSS}
      </style>

      <div className="ga-layer ga-sky" style={tile(MIST_SKY, 300, -90)}>
        <div className="ga-track" />
      </div>

      <div className="ga-layer ga-bank ga-bank-far" style={tile(MIST_FAR, 260, -60)}>
        <div className="ga-track" />
      </div>
      <div className="ga-layer ga-bank ga-bank-mid" style={tile(MIST_MID, 170, -40)}>
        <div className="ga-track" />
      </div>
      <div className="ga-layer ga-bank ga-bank-near" style={tile(MIST_NEAR, 110, -20)}>
        <div className="ga-track" />
      </div>

      <div className="ga-layer ga-sparks">
        {SPARKS.map((s, i) => (
          <div
            key={i}
            className="ga-spark"
            style={
              {
                '--x': s.x,
                '--y': s.y,
                '--s': `${s.size}px`,
                '--dur': `${s.dur}s`,
                '--delay': `${s.delay}s`,
                '--o': s.o,
              } as CSSProperties
            }
          >
            <svg viewBox="-8 -8 16 16">
              <path d={SPARK_PATH} fill="#8fffd0" />
            </svg>
          </div>
        ))}
        {MOTES.map(([x, y, size, dur, delay, dx], i) => (
          <div
            key={i}
            className="ga-mote"
            style={
              { '--x': x, '--y': y, '--s': `${size}px`, '--dur': `${dur}s`, '--delay': `${delay}s`, '--dx': `${dx}px` } as CSSProperties
            }
          />
        ))}
      </div>
    </div>
  );
}

export default GhostlyAtmosphere;
