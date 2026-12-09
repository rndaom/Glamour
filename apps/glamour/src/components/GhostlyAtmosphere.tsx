import type { CSSProperties } from 'react';

/**
 * Flat, stylized spirit-smoke backdrop for Glamour.
 *
 * - `idle`      the plume rises behind the centered Play Deadlock button; pigeons perch on the street.
 * - `launching` the plume surges and ignites (bone-white ember), pigeons scatter.
 * - `live`      the plume glides to the right edge and dims so the match UI stays calm.
 * - `subtle`    a faint corner wisp for secondary screens (Wardrobe, Settings).
 *
 * Every animated element is its own HTML layer moved only with `transform` and `opacity`,
 * so the drift stays on the compositor (no SVG repaint, no filters, no canvas).
 * Render it as the first child of a `position: relative` container; content above it
 * needs `position: relative` (or any z-index) to sit on top.
 */
export type GhostlyAtmosphereVariant = 'idle' | 'launching' | 'live' | 'subtle';

export interface GhostlyAtmosphereProps {
  variant?: GhostlyAtmosphereVariant;
  /** Freeze the drift, e.g. while the window is hidden or minimized. */
  paused?: boolean;
  className?: string;
  style?: CSSProperties;
}

const EMERALD = '#34F09E';
const JADE = '#146B49';
const BONE = '#F1EFE9';

const PLUME_VIEWBOX = '0 0 400 640';

const RIBBON_BACK =
  'M90 640C70 560 110 500 150 450C190 400 180 340 140 290C110 250 110 190 150 140C180 105 225 95 250 115C225 112 200 125 195 150C190 180 210 210 240 245C290 300 300 370 260 430C230 475 260 560 310 640Z';
const RIBBON_MID =
  'M180 640C230 590 260 540 250 480C240 420 200 390 210 330C220 270 280 240 300 190C315 150 312 100 296 64C330 90 345 140 335 200C328 260 285 290 278 340C272 390 310 430 300 500C292 560 250 600 250 640Z';
const RIBBON_FRONT =
  'M170 640C150 590 160 540 190 500C220 460 215 420 195 390C182 370 188 345 210 330C232 318 252 326 258 342C246 334 230 338 226 352C222 368 240 384 250 410C266 450 258 500 235 540C220 570 220 610 232 640Z';
const EMBER =
  'M200 610C188 570 196 535 214 505C230 478 228 450 214 425C234 450 238 482 222 512C208 538 202 570 208 610Z';
const WISP = 'M0 30C0 12 14 0 30 2C20 6 14 14 16 24C18 34 10 40 0 30Z';

const SKYLINE =
  'M0 240V150H70V138H150V160H190V120L230 92L270 120V150H330V110H352V96H366V110H420V140H470V170H520V128H600V118H640V136H700V176H760V132H820V100H832V86H846V100H900V146H960V124L1000 100L1040 124V160H1110V138H1190V116H1240V150H1300V130H1380V158H1440V240Z';
const WATER_TOWER = 'M598 82L619 66L640 82ZM600 82H638V108H600ZM604 108H607V118H604ZM631 108H634V118H631Z';
const LAMP_POST = 'M1168 240V156H1171V146H1186V149H1173V156H1172V240Z';
const PIGEON = 'M-7 0C-8 -5 -4 -8 1 -8C3 -11 7 -11 8 -8L11 -7L8 -6C8 -2 5 0 0 0Z';
const MIST =
  'M0 60C240 20 480 20 720 60C960 100 1200 100 1440 60C1680 20 1920 20 2160 60C2400 100 2640 100 2880 60V120H0Z';

const WISPS: ReadonlyArray<{ x: string; y: string; size: number; delay: string; dx: string; o: number }> = [
  { x: '62%', y: '16%', size: 22, delay: '0s', dx: '-26px', o: 0.5 },
  { x: '36%', y: '24%', size: 16, delay: '-3.5s', dx: '20px', o: 0.38 },
  { x: '54%', y: '8%', size: 12, delay: '-6s', dx: '-12px', o: 0.3 },
  { x: '70%', y: '34%', size: 14, delay: '-8.5s', dx: '14px', o: 0.32 },
];

const PIGEONS: ReadonlyArray<{ x: number; y: number; flip: boolean; delay: string }> = [
  { x: 536, y: 128, flip: false, delay: '0ms' },
  { x: 552, y: 128, flip: true, delay: '60ms' },
  { x: 571, y: 128, flip: false, delay: '140ms' },
];

const CSS = `
.ga-root {
  --ga-ease: cubic-bezier(0.22, 1, 0.36, 1);
  --ga-ink: #0B0E0D;
  position: absolute;
  inset: 0;
  overflow: hidden;
  pointer-events: none;
  user-select: none;
  contain: strict;
}
.ga-layer {
  position: absolute;
  inset: 0;
  transition: transform 500ms var(--ga-ease), opacity 400ms var(--ga-ease);
}

/* Street: Cursed Apple rooftops, flat jade silhouettes with ink foreground. */
.ga-street { top: auto; height: 30%; transform-origin: 50% 100%; }
.ga-street svg { width: 100%; height: 100%; display: block; }
.ga-pigeon { transform-box: fill-box; transform-origin: 50% 100%; }
.ga-lamp-glow { transition: opacity 400ms var(--ga-ease); }

/* Plume: the one place allowed to carry drama. */
.ga-plume { transform-origin: 50% 100%; }
.ga-plume-box {
  position: absolute;
  left: 50%;
  bottom: -4%;
  height: min(80%, 820px);
  aspect-ratio: 400 / 640;
  transform: translateX(-50%);
}
.ga-halo {
  position: absolute;
  inset: 20% -40% -10%;
  background: radial-gradient(closest-side, rgba(52, 240, 158, 0.14), rgba(52, 240, 158, 0.04) 55%, transparent);
  opacity: 0.6;
  transition: opacity 500ms var(--ga-ease);
}
.ga-ribbon {
  position: absolute;
  inset: 0;
  transform-origin: 50% 100%;
  will-change: transform;
  animation: ga-sway 12s ease-in-out infinite;
}
.ga-ribbon svg { width: 100%; height: 100%; display: block; overflow: visible; }
.ga-ribbon-back { animation-duration: 14s; animation-delay: -4s; }
.ga-ribbon-mid { animation-duration: 11s; animation-delay: -7s; animation-direction: reverse; }
.ga-ribbon-front { animation-name: ga-sway-tight; animation-duration: 9s; }
.ga-ember { transition: opacity 400ms var(--ga-ease); opacity: 0; }

.ga-wisp {
  position: absolute;
  opacity: 0;
  will-change: transform, opacity;
  animation: ga-rise 10s cubic-bezier(0.4, 0, 0.6, 1) infinite;
}
.ga-wisp svg { width: 100%; height: 100%; display: block; }

/* Mist: one flat band sliding sideways on a seamless 2x track. */
.ga-mist { top: auto; height: 14%; }
.ga-mist-track {
  position: absolute;
  inset: 0 auto 0 0;
  width: 200%;
  will-change: transform;
  animation: ga-slide 80s linear infinite;
}
.ga-mist-track svg { width: 100%; height: 100%; display: block; }

/* Variants */
.ga-root[data-variant='launching'] .ga-plume { transform: translate3d(0, -3%, 0) scale(1.1); }
.ga-root[data-variant='launching'] .ga-halo { opacity: 1; }
.ga-root[data-variant='launching'] .ga-ember { opacity: 0.75; }
.ga-root[data-variant='launching'] .ga-street { transform: translate3d(0, 6%, 0); opacity: 0.7; }
.ga-root[data-variant='launching'] .ga-pigeon { animation: ga-takeoff 900ms var(--ga-ease) both; }

.ga-root[data-variant='live'] .ga-plume { transform: translate3d(34%, 6%, 0) scale(0.78); opacity: 0.6; }
.ga-root[data-variant='live'] .ga-halo { opacity: 0.3; }
.ga-root[data-variant='live'] .ga-street { transform: translate3d(0, 10%, 0); opacity: 0.35; }
.ga-root[data-variant='live'] .ga-pigeon,
.ga-root[data-variant='subtle'] .ga-pigeon { opacity: 0; }
.ga-root[data-variant='live'] .ga-mist { opacity: 0.6; }

.ga-root[data-variant='subtle'] .ga-plume { transform: translate3d(40%, 10%, 0) scale(0.66); opacity: 0.38; }
.ga-root[data-variant='subtle'] .ga-halo { opacity: 0; }
.ga-root[data-variant='subtle'] .ga-street { transform: translate3d(0, 14%, 0); opacity: 0; }
.ga-root[data-variant='subtle'] .ga-lamp-glow { opacity: 0; }
.ga-root[data-variant='subtle'] .ga-mist { opacity: 0.45; }
.ga-root[data-variant='subtle'] .ga-wisp { animation-play-state: paused; visibility: hidden; }

.ga-root[data-paused] * { animation-play-state: paused !important; }

@keyframes ga-sway {
  0%, 100% { transform: rotate(-1.6deg) skewX(1deg); }
  50% { transform: rotate(1.8deg) skewX(-1.5deg); }
}
@keyframes ga-sway-tight {
  0%, 100% { transform: rotate(1.2deg) scaleY(0.97); }
  50% { transform: rotate(-2.2deg) scaleY(1.03); }
}
@keyframes ga-rise {
  0% { transform: translate3d(0, 0, 0) scale(0.7) rotate(0deg); opacity: 0; }
  20% { opacity: var(--ga-o); }
  100% { transform: translate3d(var(--ga-dx), -180px, 0) scale(1.1) rotate(-24deg); opacity: 0; }
}
@keyframes ga-slide {
  from { transform: translate3d(0, 0, 0); }
  to { transform: translate3d(-50%, 0, 0); }
}
@keyframes ga-takeoff {
  0% { transform: translate(0, 0); opacity: 1; }
  100% { transform: translate(46px, -120px) rotate(-18deg); opacity: 0; }
}

@media (prefers-reduced-motion: reduce) {
  .ga-root *, .ga-root *::before, .ga-root *::after { animation: none !important; }
  .ga-layer { transition: opacity 200ms linear; }
  .ga-wisp { display: none; }
}
`;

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

      <div className="ga-layer ga-street">
        <svg viewBox="0 0 1440 240" preserveAspectRatio="xMidYMax slice">
          <path d={SKYLINE} fill={JADE} fillOpacity={0.2} />
          <path d={WATER_TOWER} fill={JADE} fillOpacity={0.2} />
          <circle className="ga-lamp-glow" cx={1182} cy={156} r={26} fill={EMERALD} fillOpacity={0.08} />
          <rect className="ga-lamp-glow" x={1177} y={149} width={10} height={9} rx={2} fill={EMERALD} fillOpacity={0.7} />
          <path d={LAMP_POST} fill="var(--ga-ink)" />
          {PIGEONS.map((p) => (
            <g key={p.x} transform={`translate(${p.x} ${p.y})${p.flip ? ' scale(-1 1)' : ''}`}>
              <path
                className="ga-pigeon"
                d={PIGEON}
                fill={EMERALD}
                fillOpacity={0.75}
                style={{ animationDelay: p.delay }}
              />
            </g>
          ))}
        </svg>
      </div>

      <div className="ga-layer ga-plume">
        <div className="ga-plume-box">
          <div className="ga-halo" />
          <div className="ga-ribbon ga-ribbon-back">
            <svg viewBox={PLUME_VIEWBOX} preserveAspectRatio="xMidYMax meet">
              <path d={RIBBON_BACK} fill={JADE} fillOpacity={0.55} />
            </svg>
          </div>
          <div className="ga-ribbon ga-ribbon-mid">
            <svg viewBox={PLUME_VIEWBOX} preserveAspectRatio="xMidYMax meet">
              <path d={RIBBON_MID} fill={EMERALD} fillOpacity={0.16} />
            </svg>
          </div>
          <div className="ga-ribbon ga-ribbon-front">
            <svg viewBox={PLUME_VIEWBOX} preserveAspectRatio="xMidYMax meet">
              <path d={RIBBON_FRONT} fill={EMERALD} fillOpacity={0.42} />
              <path className="ga-ember" d={EMBER} fill={BONE} />
            </svg>
          </div>
          {WISPS.map((w) => (
            <div
              key={w.delay}
              className="ga-wisp"
              style={
                {
                  left: w.x,
                  top: w.y,
                  width: w.size,
                  height: w.size,
                  animationDelay: w.delay,
                  '--ga-dx': w.dx,
                  '--ga-o': w.o,
                } as CSSProperties
              }
            >
              <svg viewBox="0 0 32 40">
                <path d={WISP} fill={EMERALD} />
              </svg>
            </div>
          ))}
        </div>
      </div>

      <div className="ga-layer ga-mist">
        <div className="ga-mist-track">
          <svg viewBox="0 0 2880 120" preserveAspectRatio="none">
            <path d={MIST} fill={EMERALD} fillOpacity={0.05} />
          </svg>
        </div>
      </div>
    </div>
  );
}

export default GhostlyAtmosphere;
