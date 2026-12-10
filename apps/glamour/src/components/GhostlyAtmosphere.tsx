import type { CSSProperties } from 'react';

/**
 * Ethereal spirit-mist backdrop for Glamour.
 *
 * - `idle`      billowing emerald-teal mist banks cradle the centered logo; a soft aura glows behind it.
 * - `launching` the aura swells into a white-emerald surge, halo rings pulse outward, motes rise faster.
 * - `live`      the mist settles low along the bottom and right horizon so the match view stays calm.
 * - `subtle`    a faint corner fog for secondary screens (Mods, Health, Settings).
 *
 * Everything is soft radial gradients on HTML layers moved only with `transform` and `opacity`,
 * so the drift stays on the compositor (no SVG repaint, no blur filters, no canvas).
 * Mist banks are seamless 200% tracks: each tile repeats, and lobes that touch a tile edge
 * are mirrored at 0% and 100% so the seam never shows.
 */
export type GhostlyAtmosphereVariant = 'idle' | 'launching' | 'live' | 'subtle';

export interface GhostlyAtmosphereProps {
  variant?: GhostlyAtmosphereVariant;
  /** Freeze the drift, e.g. while the window is hidden or minimized. */
  paused?: boolean;
  /** Render the composed mist backdrop without continuous CSS animations (for CPU software WebViews). */
  staticMode?: boolean;
  className?: string;
  style?: CSSProperties;
}

const SKYLINE =
  'M0 240V150H70V138H150V160H190V120L230 92L270 120V150H330V110H352V96H366V110H420V140H470V170H520V128H600V118H640V136H700V176H760V132H820V100H832V86H846V100H900V146H960V124L1000 100L1040 124V160H1110V138H1190V116H1240V150H1300V130H1380V158H1440V240Z';
const WATER_TOWER = 'M598 82L619 66L640 82ZM600 82H638V108H600ZM604 108H607V118H604ZM631 108H634V118H631Z';

interface Mote {
  x: string;
  y: string;
  size: number;
  dur: number;
  delay: number;
  dx: number;
  rise: number;
  o: number;
}

// Hand-placed so the spread reads natural: denser low, thinning upward, a few near the logo.
const MOTES: ReadonlyArray<Mote> = [
  { x: '8%', y: '92%', size: 3, dur: 19, delay: -2, dx: 40, rise: 260, o: 0.55 },
  { x: '17%', y: '84%', size: 4, dur: 23, delay: -11, dx: -24, rise: 300, o: 0.45 },
  { x: '26%', y: '96%', size: 2, dur: 17, delay: -6, dx: 30, rise: 220, o: 0.6 },
  { x: '34%', y: '78%', size: 3, dur: 21, delay: -15, dx: 18, rise: 280, o: 0.5 },
  { x: '41%', y: '62%', size: 2, dur: 16, delay: -3, dx: -16, rise: 200, o: 0.55 },
  { x: '46%', y: '88%', size: 5, dur: 25, delay: -9, dx: 26, rise: 340, o: 0.4 },
  { x: '53%', y: '70%', size: 3, dur: 18, delay: -13, dx: -30, rise: 260, o: 0.6 },
  { x: '58%', y: '94%', size: 2, dur: 15, delay: -1, dx: 14, rise: 210, o: 0.55 },
  { x: '63%', y: '58%', size: 2, dur: 20, delay: -7, dx: 22, rise: 180, o: 0.45 },
  { x: '69%', y: '82%', size: 4, dur: 24, delay: -17, dx: -20, rise: 320, o: 0.45 },
  { x: '76%', y: '90%', size: 3, dur: 19, delay: -5, dx: 34, rise: 280, o: 0.5 },
  { x: '83%', y: '74%', size: 2, dur: 17, delay: -12, dx: -18, rise: 230, o: 0.55 },
  { x: '90%', y: '88%', size: 4, dur: 22, delay: -8, dx: -36, rise: 300, o: 0.45 },
  { x: '96%', y: '64%', size: 2, dur: 18, delay: -14, dx: -12, rise: 200, o: 0.4 },
];

// Extra motes that only rise during the launch surge, clustered around the logo.
const SURGE_MOTES: ReadonlyArray<Mote> = [
  { x: '44%', y: '52%', size: 3, dur: 3.4, delay: -0.4, dx: -26, rise: 220, o: 0.85 },
  { x: '48%', y: '58%', size: 2, dur: 2.8, delay: -1.6, dx: 12, rise: 200, o: 0.9 },
  { x: '51%', y: '50%', size: 4, dur: 3.8, delay: -2.4, dx: 20, rise: 260, o: 0.8 },
  { x: '55%', y: '56%', size: 2, dur: 3.1, delay: -0.9, dx: 30, rise: 210, o: 0.85 },
  { x: '47%', y: '46%', size: 2, dur: 2.6, delay: -2, dx: -10, rise: 180, o: 0.9 },
  { x: '53%', y: '62%', size: 3, dur: 3.6, delay: -3, dx: -22, rise: 240, o: 0.8 },
  { x: '42%', y: '60%', size: 2, dur: 3.2, delay: -1.2, dx: -34, rise: 230, o: 0.75 },
  { x: '58%', y: '48%', size: 2, dur: 2.9, delay: -2.7, dx: 26, rise: 190, o: 0.75 },
];

// Rising vapor plumes behind the logo: big feathered ellipses that billow up and dissolve.
const PLUMES: ReadonlyArray<{ x: string; w: string; dur: number; delay: number; tint: string }> = [
  { x: '38%', w: '46vmax', dur: 26, delay: -4, tint: 'rgba(30, 242, 155, 0.11)' },
  { x: '60%', w: '40vmax', dur: 22, delay: -13, tint: 'rgba(8, 185, 120, 0.12)' },
  { x: '50%', w: '54vmax', dur: 30, delay: -20, tint: 'rgba(170, 255, 222, 0.06)' },
  { x: '28%', w: '34vmax', dur: 24, delay: -9, tint: 'rgba(8, 185, 120, 0.09)' },
  { x: '72%', w: '36vmax', dur: 28, delay: -1, tint: 'rgba(30, 242, 155, 0.08)' },
];

const lobe = (w: number, h: number, x: number, y: number, rgb: string, a: number) =>
  `radial-gradient(${w}% ${h}% at ${x}% ${y}%, rgba(${rgb}, ${a}) 0%, rgba(${rgb}, ${(a * 0.45).toFixed(3)}) 42%, rgba(${rgb}, 0) 100%)`;

const EMERALD = '30, 242, 155';
const JADE = '8, 185, 120';
const PINE = '6, 87, 61';
const SPIRIT = '196, 255, 232';

// Near bank: the lushest, low along the floor.
const BANK_NEAR = [
  lobe(22, 62, 0, 78, JADE, 0.2),
  lobe(22, 62, 100, 78, JADE, 0.2),
  lobe(26, 54, 21, 86, EMERALD, 0.13),
  lobe(20, 70, 40, 72, JADE, 0.17),
  lobe(28, 50, 58, 88, EMERALD, 0.12),
  lobe(18, 64, 76, 76, JADE, 0.18),
  lobe(24, 46, 90, 90, EMERALD, 0.1),
].join(', ');

// Mid bank: taller, cooler teal, drifts the other way.
const BANK_MID = [
  lobe(24, 58, 0, 66, PINE, 0.42),
  lobe(24, 58, 100, 66, PINE, 0.42),
  lobe(30, 50, 26, 58, JADE, 0.1),
  lobe(22, 62, 50, 70, PINE, 0.38),
  lobe(28, 44, 70, 54, JADE, 0.09),
  lobe(20, 56, 86, 64, PINE, 0.34),
].join(', ');

// Far bank: pale spirit vapor, barely there.
const BANK_FAR = [
  lobe(30, 46, 0, 50, SPIRIT, 0.05),
  lobe(30, 46, 100, 50, SPIRIT, 0.05),
  lobe(26, 40, 34, 40, SPIRIT, 0.045),
  lobe(34, 50, 64, 56, SPIRIT, 0.04),
].join(', ');

const CSS = `
.ga-root {
  --ga-ease: cubic-bezier(0.22, 1, 0.36, 1);
  --ga-slow: cubic-bezier(0.33, 0, 0.2, 1);
  position: absolute;
  inset: 0;
  overflow: hidden;
  pointer-events: none;
  user-select: none;
  contain: strict;
  background: #0B0F12;
}
.ga-layer {
  position: absolute;
  inset: 0;
  transition: transform 1100ms var(--ga-slow), opacity 900ms var(--ga-slow);
}

/* Horizon wash: deep pine glow rising off the floor. */
.ga-horizon {
  background:
    radial-gradient(90% 46% at 50% 104%, rgba(6, 87, 61, 0.5), rgba(6, 87, 61, 0.16) 52%, rgba(6, 87, 61, 0) 100%),
    radial-gradient(60% 40% at 50% 34%, rgba(8, 185, 120, 0.05), rgba(8, 185, 120, 0) 100%);
}

/* Cursed Apple rooftops, melted far back into the vapor. */
.ga-skyline { top: auto; height: 26%; }
.ga-skyline svg {
  width: 100%;
  height: 100%;
  display: block;
  -webkit-mask-image: linear-gradient(to top, transparent 0%, #000 38%, #000 62%, transparent 100%);
  mask-image: linear-gradient(to top, transparent 0%, #000 38%, #000 62%, transparent 100%);
}

/* Mist banks */
/* Banks run past the bottom edge so the swell and variant lifts never expose a seam. */
.ga-bank { top: auto; bottom: -12%; }
.ga-bank-far { height: 90%; }
.ga-bank-mid { height: 74%; }
.ga-bank-near { height: 60%; }
.ga-track {
  position: absolute;
  inset: 0 auto 0 0;
  width: 200%;
  background-repeat: repeat-x;
  background-size: 50% 100%;
  will-change: transform;
  animation: ga-drift 120s linear infinite;
}
.ga-bank-far .ga-track { background-image: ${BANK_FAR}; animation-duration: 170s; }
.ga-bank-mid .ga-track { background-image: ${BANK_MID}; animation-duration: 120s; animation-direction: reverse; }
.ga-bank-near .ga-track { background-image: ${BANK_NEAR}; animation-duration: 84s; }
.ga-swell {
  position: absolute;
  inset: 0;
  will-change: transform;
  animation: ga-swell 18s ease-in-out infinite;
  transform-origin: 50% 100%;
}
.ga-bank-mid .ga-swell { animation-duration: 23s; animation-delay: -7s; }
.ga-bank-far .ga-swell { animation-duration: 29s; animation-delay: -12s; }

/* Billowing vapor plumes */
.ga-plumes { transform-origin: 50% 100%; }
.ga-plume {
  position: absolute;
  bottom: -18%;
  aspect-ratio: 1 / 0.8;
  margin-left: calc(var(--ga-w) / -2);
  width: var(--ga-w);
  background: radial-gradient(closest-side, var(--ga-tint), transparent 100%);
  opacity: 0;
  will-change: transform, opacity;
  animation: ga-billow 26s cubic-bezier(0.37, 0, 0.63, 1) infinite;
}

/* Spirit aura behind the logo */
.ga-aura-anchor {
  position: absolute;
  left: 50%;
  top: calc(50% - 4.5vh - 114px);
  width: 0;
  height: 0;
  transition: transform 1100ms var(--ga-slow), opacity 900ms var(--ga-slow);
}
.ga-aura,
.ga-core,
.ga-ring {
  position: absolute;
  left: 0;
  top: 0;
  border-radius: 50%;
  will-change: transform, opacity;
}
.ga-aura {
  width: 620px;
  height: 520px;
  margin: -260px 0 0 -310px;
  background: radial-gradient(closest-side, rgba(30, 242, 155, 0.2), rgba(8, 185, 120, 0.09) 42%, rgba(6, 87, 61, 0.05) 66%, transparent 100%);
  animation: ga-breathe 9s ease-in-out infinite;
}
.ga-core {
  width: 300px;
  height: 300px;
  margin: -150px 0 0 -150px;
  background: radial-gradient(closest-side, rgba(236, 255, 247, 0.32), rgba(110, 255, 196, 0.16) 40%, rgba(30, 242, 155, 0.06) 70%, transparent 100%);
  opacity: 0;
  transition: opacity 600ms var(--ga-ease), transform 900ms var(--ga-ease);
  transform: scale(0.7);
}
.ga-ring {
  width: 360px;
  height: 360px;
  margin: -180px 0 0 -180px;
  background: radial-gradient(closest-side, transparent 58%, rgba(170, 255, 222, 0.2) 74%, rgba(30, 242, 155, 0.08) 86%, transparent 100%);
  opacity: 0;
  animation: ga-ring 2.4s cubic-bezier(0.2, 0.6, 0.3, 1) infinite;
  animation-play-state: paused;
  visibility: hidden;
}
.ga-ring-2 { animation-delay: -1.2s; }

/* Spirit motes */
.ga-mote {
  position: absolute;
  border-radius: 50%;
  background: radial-gradient(circle, #F2FFF9 0%, rgba(140, 255, 208, 0.9) 35%, rgba(30, 242, 155, 0) 72%);
  box-shadow: 0 0 6px 1px rgba(30, 242, 155, 0.35);
  opacity: 0;
  will-change: transform, opacity;
  animation: ga-mote 20s linear infinite;
}
.ga-surge-motes { opacity: 0; }
.ga-surge-motes .ga-mote { animation-play-state: paused; visibility: hidden; }

/* Side and corner fog */
.ga-side {
  background:
    radial-gradient(46% 62% at 104% 86%, rgba(8, 185, 120, 0.16), rgba(8, 185, 120, 0.05) 50%, transparent 100%),
    radial-gradient(70% 30% at 70% 104%, rgba(30, 242, 155, 0.08), transparent 100%);
  opacity: 0;
}
.ga-corner { opacity: 0; }
.ga-corner-fog {
  position: absolute;
  inset: 0;
  background:
    radial-gradient(40% 48% at 100% 100%, rgba(8, 185, 120, 0.14), rgba(8, 185, 120, 0.05) 48%, transparent 100%),
    radial-gradient(30% 30% at 82% 104%, rgba(30, 242, 155, 0.07), transparent 100%),
    radial-gradient(28% 34% at 0% 0%, rgba(8, 185, 120, 0.06), transparent 100%);
  will-change: transform;
  animation: ga-corner 34s ease-in-out infinite;
  transform-origin: 100% 100%;
}

/* Variants */
.ga-root[data-variant='launching'] .ga-aura-anchor { transform: scale(1.32); }
.ga-root[data-variant='launching'] .ga-core { opacity: 1; transform: scale(1); }
.ga-root[data-variant='launching'] .ga-ring { visibility: visible; animation-play-state: running; }
.ga-root[data-variant='launching'] .ga-surge-motes { opacity: 1; }
.ga-root[data-variant='launching'] .ga-surge-motes .ga-mote { visibility: visible; animation-play-state: running; }
.ga-root[data-variant='launching'] .ga-plumes { transform: translate3d(0, -6%, 0) scale(1.08); opacity: 1.0; }
.ga-root[data-variant='launching'] .ga-bank-near { transform: translate3d(0, -4%, 0); }
.ga-root[data-variant='launching'] .ga-skyline { transform: translate3d(0, 8%, 0); opacity: 0.6; }

.ga-root[data-variant='live'] .ga-aura-anchor { transform: translate3d(34vw, 52vh, 0) scale(0.9); opacity: 0.5; }
.ga-root[data-variant='live'] .ga-plumes { opacity: 0; transform: translate3d(18%, 10%, 0); }
.ga-root[data-variant='live'] .ga-plume { animation-play-state: paused; }
.ga-root[data-variant='live'] .ga-bank-far { opacity: 0.4; transform: translate3d(0, 12%, 0); }
.ga-root[data-variant='live'] .ga-bank-mid { opacity: 0.7; transform: translate3d(0, 10%, 0); }
.ga-root[data-variant='live'] .ga-bank-near { opacity: 0.75; transform: translate3d(0, 8%, 0); }
.ga-root[data-variant='live'] .ga-skyline { opacity: 0.35; transform: translate3d(0, 12%, 0); }
.ga-root[data-variant='live'] .ga-side { opacity: 1; }
.ga-root[data-variant='live'] .ga-motes { opacity: 0.6; }

.ga-root[data-variant='subtle'] .ga-aura-anchor { opacity: 0; transform: translate3d(36vw, 50vh, 0) scale(0.7); }
.ga-root[data-variant='subtle'] .ga-plumes,
.ga-root[data-variant='subtle'] .ga-skyline,
.ga-root[data-variant='subtle'] .ga-bank-far,
.ga-root[data-variant='subtle'] .ga-bank-mid,
.ga-root[data-variant='subtle'] .ga-motes { opacity: 0; }
.ga-root[data-variant='subtle'] .ga-bank-near { opacity: 0.32; transform: translate3d(0, 22%, 0); }
.ga-root[data-variant='subtle'] .ga-horizon { opacity: 0.35; }
.ga-root[data-variant='subtle'] .ga-corner { opacity: 1; }
.ga-root[data-variant='subtle'] .ga-plume,
.ga-root[data-variant='subtle'] .ga-aura,
.ga-root[data-variant='subtle'] .ga-bank-far *,
.ga-root[data-variant='subtle'] .ga-bank-mid *,
.ga-root[data-variant='subtle'] .ga-motes .ga-mote { animation-play-state: paused; }
.ga-root:not([data-variant='subtle']) .ga-corner-fog { animation-play-state: paused; }

.ga-root[data-paused] * { animation-play-state: paused !important; }

.ga-root[data-static] *,
.ga-root[data-static] *::before,
.ga-root[data-static] *::after {
  animation: none !important;
  will-change: auto !important;
}
.ga-root[data-static] .ga-layer,
.ga-root[data-static] .ga-aura-anchor {
  transition: opacity 200ms linear;
}
.ga-root[data-static] .ga-track {
  width: 100%;
  background-size: 100% 100%;
}
.ga-root[data-static] .ga-mote,
.ga-root[data-static] .ga-ring {
  display: none;
}
.ga-root[data-static] .ga-plume {
  opacity: 0.65;
  transform: translate3d(0, -22%, 0);
}

@keyframes ga-drift {
  from { transform: translate3d(0, 0, 0); }
  to { transform: translate3d(-50%, 0, 0); }
}
@keyframes ga-swell {
  0%, 100% { transform: translate3d(0, 0, 0) scaleY(1); }
  50% { transform: translate3d(0, -3%, 0) scaleY(1.08); }
}
@keyframes ga-billow {
  0% { transform: translate3d(0, 12%, 0) scale(0.7); opacity: 0; }
  22% { opacity: 1; }
  70% { opacity: 0.8; }
  100% { transform: translate3d(var(--ga-dx, 0px), -62%, 0) scale(1.4); opacity: 0; }
}
@keyframes ga-breathe {
  0%, 100% { transform: scale(0.94); opacity: 0.85; }
  50% { transform: scale(1.06); opacity: 1; }
}
@keyframes ga-ring {
  0% { transform: scale(0.5); opacity: 0; }
  20% { opacity: 1; }
  100% { transform: scale(1.9); opacity: 0; }
}
@keyframes ga-mote {
  0% { transform: translate3d(0, 0, 0) scale(0.6); opacity: 0; }
  15% { opacity: var(--ga-o); }
  80% { opacity: calc(var(--ga-o) * 0.7); }
  100% { transform: translate3d(var(--ga-dx), calc(var(--ga-rise) * -1), 0) scale(1); opacity: 0; }
}
@keyframes ga-corner {
  0%, 100% { transform: translate3d(0, 0, 0) scale(1); }
  50% { transform: translate3d(-2%, -3%, 0) scale(1.06); }
}

@media (prefers-reduced-motion: reduce) {
  .ga-root *, .ga-root *::before, .ga-root *::after { animation: none !important; }
  .ga-layer, .ga-aura-anchor { transition: opacity 200ms linear; }
  .ga-mote, .ga-ring { display: none; }
  .ga-plume { opacity: 0.7; transform: translate3d(0, -20%, 0); }
}
`;

function moteStyle(m: Mote): CSSProperties {
  return {
    left: m.x,
    top: m.y,
    width: m.size,
    height: m.size,
    animationDuration: `${m.dur}s`,
    animationDelay: `${m.delay}s`,
    '--ga-dx': `${m.dx}px`,
    '--ga-rise': `${m.rise}px`,
    '--ga-o': m.o,
  } as CSSProperties;
}

export function GhostlyAtmosphere({
  variant = 'idle',
  paused = false,
  staticMode = false,
  className,
  style,
}: GhostlyAtmosphereProps) {
  return (
    <div
      aria-hidden="true"
      className={className ? `ga-root ${className}` : 'ga-root'}
      data-variant={variant}
      data-paused={paused ? '' : undefined}
      data-static={staticMode ? '' : undefined}
      style={style}
    >
      <style href="glamour-ghostly-atmosphere" precedence="default">
        {CSS}
      </style>

      <div className="ga-layer ga-horizon" />

      <div className="ga-layer ga-bank ga-bank-far">
        <div className="ga-swell">
          <div className="ga-track" />
        </div>
      </div>

      <div className="ga-layer ga-skyline">
        <svg viewBox="0 0 1440 240" preserveAspectRatio="xMidYMax slice">
          <path d={SKYLINE} fill="#06573D" fillOpacity={0.12} />
          <path d={WATER_TOWER} fill="#06573D" fillOpacity={0.12} />
        </svg>
      </div>

      <div className="ga-layer ga-plumes">
        {PLUMES.map((p) => (
          <div
            key={p.x}
            className="ga-plume"
            style={
              {
                left: p.x,
                animationDuration: `${p.dur}s`,
                animationDelay: `${p.delay}s`,
                '--ga-w': p.w,
                '--ga-tint': p.tint,
              } as CSSProperties
            }
          />
        ))}
      </div>

      <div className="ga-aura-anchor">
        <div className="ga-aura" />
        <div className="ga-core" />
        <div className="ga-ring" />
        <div className="ga-ring ga-ring-2" />
      </div>

      <div className="ga-layer ga-bank ga-bank-mid">
        <div className="ga-swell">
          <div className="ga-track" />
        </div>
      </div>

      <div className="ga-layer ga-side" />

      <div className="ga-layer ga-motes">
        {MOTES.map((m) => (
          <div key={`${m.x}-${m.y}`} className="ga-mote" style={moteStyle(m)} />
        ))}
      </div>

      <div className="ga-layer ga-surge-motes">
        {SURGE_MOTES.map((m) => (
          <div key={`${m.x}-${m.y}`} className="ga-mote" style={moteStyle(m)} />
        ))}
      </div>

      <div className="ga-layer ga-bank ga-bank-near">
        <div className="ga-swell">
          <div className="ga-track" />
        </div>
      </div>

      <div className="ga-layer ga-corner">
        <div className="ga-corner-fog" />
      </div>
    </div>
  );
}

export default GhostlyAtmosphere;
