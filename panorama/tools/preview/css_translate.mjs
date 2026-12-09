/**
 * Translates Valve Source 2 Panorama CSS (`synclock_drawer.css`) into faithful Chromium CSS
 * plus a deterministic DOM layout script that reproduces Panorama's flow, alignment,
 * `fill-parent-flow`, `fit-children`, `ignore-parent-flow`, `visibility: collapse`,
 * `wash-color`, `gradient(...)`, and `text-overflow: shrink` semantics.
 */
import fs from 'node:fs';
import path from 'node:path';

function splitTopLevelCommas(str) {
  const parts = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < str.length; i++) {
    const ch = str[i];
    if (ch === '(') depth++;
    else if (ch === ')') depth = Math.max(0, depth - 1);
    else if (ch === ',' && depth === 0) {
      parts.push(str.slice(start, i).trim());
      start = i + 1;
    }
  }
  const tail = str.slice(start).trim();
  if (tail) parts.push(tail);
  return parts;
}

/** Convert Panorama `gradient( linear|radial, ... )` into standard CSS linear/radial-gradient. */
export function translatePanoramaGradient(value) {
  const idx = value.indexOf('gradient(');
  if (idx < 0) return value;

  // Find matching closing paren
  let depth = 0;
  let end = -1;
  for (let i = idx + 'gradient'.length; i < value.length; i++) {
    if (value[i] === '(') depth++;
    else if (value[i] === ')') {
      depth--;
      if (depth === 0) {
        end = i;
        break;
      }
    }
  }
  if (end < 0) return value;

  const inner = value.slice(idx + 'gradient('.length, end).trim();
  const args = splitTopLevelCommas(inner);
  if (args.length < 3) return value;

  const kind = args[0].toLowerCase();
  const stops = [];
  for (const token of args.slice(1)) {
    const fromM = /^from\(\s*(.+?)\s*\)$/i.exec(token);
    if (fromM) {
      stops.push({ pos: 0, color: fromM[1].trim() });
      continue;
    }
    const toM = /^to\(\s*(.+?)\s*\)$/i.exec(token);
    if (toM) {
      stops.push({ pos: 100, color: toM[1].trim() });
      continue;
    }
    const csM = /^color-stop\(\s*([^,]+),\s*(.+?)\s*\)$/i.exec(token);
    if (csM) {
      const rawPos = csM[1].trim();
      const pos = rawPos.endsWith('%') ? parseFloat(rawPos) : parseFloat(rawPos) * 100;
      stops.push({ pos, color: csM[2].trim() });
    }
  }
  stops.sort((a, b) => a.pos - b.pos);
  const stopList = stops.map((s) => `${s.color} ${Number(s.pos.toFixed(2))}%`).join(', ');

  let cssGrad;
  if (kind === 'radial') {
    cssGrad = `radial-gradient(circle, ${stopList})`;
  } else {
    const p0 = /(-?\d+(?:\.\d+)?)%\s+(-?\d+(?:\.\d+)?)%/.exec(args[1] || '');
    const p1 = /(-?\d+(?:\.\d+)?)%\s+(-?\d+(?:\.\d+)?)%/.exec(args[2] || '');
    let dir = 'to bottom';
    if (p0 && p1) {
      const x0 = parseFloat(p0[1]);
      const y0 = parseFloat(p0[2]);
      const x1 = parseFloat(p1[1]);
      const y1 = parseFloat(p1[2]);
      if (x0 === x1 && y0 < y1) dir = 'to bottom';
      else if (x0 === x1 && y0 > y1) dir = 'to top';
      else if (y0 === y1 && x0 < x1) dir = 'to right';
      else if (y0 === y1 && x0 > x1) dir = 'to left';
      else {
        const deg = (Math.atan2(y1 - y0, x1 - x0) * 180) / Math.PI + 90;
        dir = `${Number(deg.toFixed(1))}deg`;
      }
    }
    cssGrad = `linear-gradient(${dir}, ${stopList})`;
  }

  return value.slice(0, idx) + cssGrad + value.slice(end + 1);
}

function tintSvgDataUri(svgText, washColor) {
  const tinted = washColor
    ? svgText
        .replace(/fill="white"/gi, `fill="${washColor}"`)
        .replace(/stroke="white"/gi, `stroke="${washColor}"`)
    : svgText;
  return `url("data:image/svg+xml;utf8,${encodeURIComponent(tinted)}")`;
}

function translatePanoramaSelector(rawSel) {
  return rawSel
    .split(',')
    .map((part) =>
      part
        .trim()
        .replace(/\bImage\b/g, 'img')
        .replace(/\bLabel\b/g, 'span')
        .replace(/\bButton\b/g, 'div[data-paneltype="Button"]')
        .replace(/\bPanel\b/g, 'div[data-paneltype="Panel"]'),
    )
    .join(', ');
}

function translateDeclarationList(rawBody, assets) {
  const rawDecls = [];
  for (const item of rawBody.split(';')) {
    const colon = item.indexOf(':');
    if (colon < 0) continue;
    const k = item.slice(0, colon).trim().toLowerCase();
    const v = item.slice(colon + 1).trim();
    if (k && v) rawDecls.push([k, v]);
  }

  const washDecl = rawDecls.find(([k]) => k === 'wash-color');
  const washColor = washDecl ? washDecl[1] : null;
  const out = [];

  for (const [k, origV] of rawDecls) {
    let v = translatePanoramaGradient(origV);

    if (k === 'sound' || k === 'wash-color' || k.startsWith('transition')) {
      continue;
    }

    if (k === 'flow-children') {
      out.push(`--flow: ${v}`);
      continue;
    }
    if (k === 'horizontal-align') {
      out.push(`--ha: ${v}`);
      continue;
    }
    if (k === 'vertical-align') {
      out.push(`--va: ${v}`);
      continue;
    }
    if (k === 'ignore-parent-flow') {
      if (v === 'true') out.push('--ipf: 1');
      continue;
    }
    if (k === 'visibility') {
      out.push(`--vis: ${v}`);
      continue;
    }
    if (k === 'background-color' && v.includes('-gradient(')) {
      out.push(`background-image: ${v}`);
      continue;
    }
    if (k === 'background-image') {
      const urlM = /url\(\s*["']?(s2r:\/\/[^"')]+)["']?\s*\)/i.exec(v);
      if (urlM) {
        const asset = assets.get(urlM[1]);
        if (asset?.svgText) {
          out.push(`background-image: ${tintSvgDataUri(asset.svgText, washColor)}`);
          continue;
        }
        if (asset?.fileUrl) {
          out.push(`background-image: url("${asset.fileUrl}")`);
          continue;
        }
      }
      out.push(`background-image: ${v}`);
      continue;
    }
    if (k === 'width') {
      const fillM = /^fill-parent-flow\(\s*([\d.]+)\s*\)$/i.exec(v);
      if (fillM) {
        out.push(`--fill-w: ${fillM[1]}`);
        out.push(`flex: ${fillM[1]} 1 0px`);
        out.push('min-width: 0px');
        continue;
      }
      if (v === 'fit-children') {
        out.push('--fit-w: 1');
        out.push('width: fit-content');
        continue;
      }
      if (v === '100%') {
        out.push('--pct-w: 100');
      }
      out.push(`width: ${v}`);
      continue;
    }
    if (k === 'height') {
      const fillM = /^fill-parent-flow\(\s*([\d.]+)\s*\)$/i.exec(v);
      if (fillM) {
        out.push(`--fill-h: ${fillM[1]}`);
        out.push(`flex: ${fillM[1]} 1 0px`);
        out.push('min-height: 0px');
        continue;
      }
      if (v === 'fit-children') {
        out.push('--fit-h: 1');
        out.push('height: fit-content');
        continue;
      }
      out.push(`height: ${v}`);
      continue;
    }
    if (k === 'overflow') {
      if (v === 'noclip') out.push('overflow: visible');
      else if (v === 'clip') out.push('overflow: hidden');
      else if (v.includes('scroll')) {
        out.push('overflow-x: hidden');
        out.push('overflow-y: auto');
      } else {
        out.push(`overflow: ${v}`);
      }
      continue;
    }
    if (k === 'box-shadow') {
      // Panorama syntax: <color> <x> <y> <blur> [<spread>]
      const parts = v.split(/\s+/).filter((t) => t !== 'fill' && t !== 'inset');
      if (parts.length >= 4) {
        const [color, x, y, blur, spread = '0px'] = parts;
        out.push(`box-shadow: ${x} ${y} ${blur} ${spread} ${color}`);
        continue;
      }
    }
    if (k === 'text-shadow') {
      // Panorama syntax: <x> <y> <blur> <strength> <color>
      const parts = v.split(/\s+/);
      if (parts.length >= 5) {
        const [x, y, blur, strength, color] = parts;
        const single = `${x} ${y} ${blur} ${color}`;
        out.push(
          parseFloat(strength) >= 1.5
            ? `text-shadow: ${single}, ${single}`
            : `text-shadow: ${single}`,
        );
        continue;
      }
    }
    if (k === 'pre-transform-scale2d') {
      out.push(`scale: ${v}`);
      continue;
    }
    if (k === 'brightness') {
      out.push(`filter: brightness(${v})`);
      continue;
    }
    if (k === 'font-family') {
      const map = {
        oracle: '"DeadlockOracle", "Impact", "Arial Narrow", sans-serif',
        block: '"DeadlockBlock", "Arial Narrow", "Helvetica", sans-serif',
        sans: '"DeadlockSans", "Helvetica Neue", "Arial", sans-serif',
      };
      out.push(`font-family: ${map[v] || v}`);
      continue;
    }
    if (k === 'font-weight' && v === 'semi-bold') {
      out.push('font-weight: 600');
      continue;
    }
    if (k === 'text-overflow' && v === 'shrink') {
      out.push('--text-shrink: 1');
      out.push('overflow: hidden');
      continue;
    }

    out.push(`${k}: ${v}`);
  }

  return out.join('; ');
}

/** Translate a complete Panorama `.css` stylesheet into browser CSS. */
export function translatePanoramaCss(rawCss, assets) {
  let css = rawCss.replace(/\/\*[\s\S]*?\*\//g, '');
  // Strip @keyframes blocks
  css = css.replace(/@keyframes[^{]*\{(?:[^{}]*\{[^{}]*\})*[^{}]*\}/g, '');

  const translated = [];
  const ruleRe = /([^{}]+)\{([^{}]*)\}/g;
  let m;
  while ((m = ruleRe.exec(css)) !== null) {
    const rawSel = m[1].trim();
    if (!rawSel || rawSel.startsWith('@')) continue;
    const sel = translatePanoramaSelector(rawSel);
    const body = translateDeclarationList(m[2], assets);
    if (body) {
      translated.push(`${sel} { ${body}; }`);
    }
  }
  return translated.join('\n');
}

/** Generate `@font-face` declarations pointing at Deadlock's real font files when installed. */
export function buildDeadlockFontFaces(fontsDir) {
  if (!fontsDir) return '';
  const faces = [
    ['DeadlockOracle', 'valveoracle-medium.ttf', '400', 'normal'],
    ['DeadlockOracle', 'valveoracle-semibold.ttf', '700', 'normal'],
    ['DeadlockBlock', 'valvepulp-bold.ttf', '100 900', 'normal'],
    ['DeadlockSans', 'radiance-regular.otf', '400', 'normal'],
    ['DeadlockSans', 'radiance-semibold.otf', '600', 'normal'],
    ['DeadlockSans', 'radiance-bold.otf', '700', 'normal'],
    ['DeadlockSans', 'radiance-regularitalic.otf', '400', 'italic'],
  ];
  return faces
    .filter(([, file]) => fs.existsSync(path.join(fontsDir, file)))
    .map(
      ([family, file, weight, style]) =>
        `@font-face { font-family: "${family}"; src: url("file://${path.join(fontsDir, file)}"); font-weight: ${weight}; font-style: ${style}; }`,
    )
    .join('\n');
}

/**
 * Browser-side layout runtime injected into the preview HTML.
 * Resolves Panorama custom properties (`--vis`, `--flow`, `--ha`, `--va`, `--ipf`,
 * `--fill-w`, `--fit-w`, `--pct-w`, `--text-shrink`) after stylesheets apply, then
 * records structured QA metrics on `window.__SYNCLOCK_QA__` and `#__qa_metrics` (hidden).
 */
export const PANORAMA_LAYOUT_SCRIPT = `
(function initPanoramaPreview() {
  const root = document.getElementById('SynclockHost');
  if (!root) return;

  function applyLayoutPasses() {
    const nodes = [root, ...root.querySelectorAll('*')];

    // Pass 1: resolve visibility: collapse and container layout model (flow vs stack grid).
    for (const el of nodes) {
      const cs = getComputedStyle(el);
      const vis = (el.dataset.inlineVis || cs.getPropertyValue('--vis').trim() || 'visible').toLowerCase();
      if (vis === 'collapse') {
        el.style.display = 'none';
        el.dataset.collapsed = '1';
        continue;
      }

      const flow = (el.dataset.inlineFlow || cs.getPropertyValue('--flow').trim() || '').toLowerCase();
      if (flow && flow !== 'none') {
        el.style.display = 'flex';
        el.style.flexDirection = flow.startsWith('down') ? 'column' : 'row';
        if (flow.endsWith('wrap')) el.style.flexWrap = 'wrap';
        el.style.alignItems = 'flex-start';
        el.style.position = 'relative';
        el.dataset.layoutKind = flow;
      } else if (el.tagName === 'DIV' && el.children.length > 0) {
        // Default Panorama panel layout: children stack in the same box aligned by --ha / --va.
        el.style.display = 'grid';
        const fitW = cs.getPropertyValue('--fit-w').trim() === '1';
        const fitH = cs.getPropertyValue('--fit-h').trim() === '1';
        el.style.gridTemplateColumns = fitW ? 'max-content' : 'minmax(0, 1fr)';
        el.style.gridTemplateRows = fitH ? 'max-content' : 'minmax(0, 1fr)';
        el.style.position = 'relative';
        el.dataset.layoutKind = 'stack';
      }
    }

    // Pass 2: position children according to parent's layoutKind.
    for (const el of nodes) {
      if (el === root || el.dataset.collapsed === '1') continue;
      const parent = el.parentElement;
      if (!parent) continue;

      const cs = getComputedStyle(el);
      const ha = (el.dataset.inlineHa || cs.getPropertyValue('--ha').trim() || 'left').toLowerCase();
      const va = (el.dataset.inlineVa || cs.getPropertyValue('--va').trim() || 'top').toLowerCase();
      const ipf = el.dataset.inlineIpf === '1' || cs.getPropertyValue('--ipf').trim() === '1';
      const fillW = cs.getPropertyValue('--fill-w').trim();
      const pctW = cs.getPropertyValue('--pct-w').trim();
      const pKind = parent.dataset.layoutKind || '';

      if (pKind === 'down' || pKind === 'right' || pKind === 'right-wrap') {
        if (ipf) {
          el.style.position = 'absolute';
          let tx = '0px';
          let ty = '0px';
          if (ha === 'center') { el.style.left = '50%'; tx = '-50%'; }
          else if (ha === 'right') { el.style.right = '0px'; }
          else { el.style.left = '0px'; }
          if (va === 'center') { el.style.top = '50%'; ty = '-50%'; }
          else if (va === 'bottom') { el.style.bottom = '0px'; }
          else { el.style.top = '0px'; }
          if (tx !== '0px' || ty !== '0px') {
            el.style.translate = tx + ' ' + ty;
          }
        } else {
          const cross = pKind === 'down' ? ha : va;
          if (cross === 'center') el.style.alignSelf = 'center';
          else if (cross === 'right' || cross === 'bottom') el.style.alignSelf = 'flex-end';
          else el.style.alignSelf = 'flex-start';

          if (!fillW) {
            el.style.flexShrink = '0';
          }
          // In Panorama, width: 100% inside flow-children: down subtracts horizontal margins.
          if (pKind === 'down' && pctW === '100') {
            const ml = parseFloat(cs.marginLeft) || 0;
            const mr = parseFloat(cs.marginRight) || 0;
            if (ml > 0 || mr > 0) {
              el.style.width = 'calc(100% - ' + (ml + mr) + 'px)';
            }
          }
        }
      } else if (pKind === 'stack') {
        el.style.gridArea = '1 / 1';
        if (ha === 'center') el.style.justifySelf = 'center';
        else if (ha === 'right') el.style.justifySelf = 'end';
        else el.style.justifySelf = 'start';

        if (va === 'center') el.style.alignSelf = 'center';
        else if (va === 'bottom') el.style.alignSelf = 'end';
        else el.style.alignSelf = 'start';
      }
    }
  }

  function applyShrinkAndMeasure() {
    const nodes = [root, ...root.querySelectorAll('*')];

    // Pass 3: emulate Panorama text-overflow: shrink on single-line labels using loaded fonts.
    const shrunkLabels = [];
    for (const el of nodes) {
      if (el.dataset.collapsed === '1') continue;
      const cs = getComputedStyle(el);
      if (cs.getPropertyValue('--text-shrink').trim() !== '1') continue;
      if (el.clientWidth <= 0) continue;
      el.style.fontSize = '';
      let fs = parseFloat(getComputedStyle(el).fontSize);
      const origFs = fs;
      let guard = 0;
      while (el.scrollWidth > el.clientWidth + 0.5 && fs > 7 && guard++ < 20) {
        fs -= 0.5;
        el.style.fontSize = fs + 'px';
      }
      if (fs < origFs) {
        shrunkLabels.push({ id: el.id || el.className, text: (el.textContent || '').trim(), from: origFs, to: fs });
      }
    }

    // Optional deterministic scroll offset for inspecting below-the-fold sections (e.g. Per-Hero Sharing).
    const bodies = document.getElementById('SynclockBodies');
    const wantScroll = Number(document.body.dataset.scrollBodiesTop || '0');
    if (bodies && wantScroll > 0) {
      bodies.scrollTop = wantScroll;
    }

    // Pass 4: collect objective layout QA metrics for automated audit.
    const vw = document.body.offsetWidth || window.innerWidth;
    const vh = document.body.offsetHeight || window.innerHeight;
    const drawer = document.getElementById('SynclockDrawer');
    const drawerRect = drawer ? drawer.getBoundingClientRect() : null;
    const bodiesRect = bodies ? bodies.getBoundingClientRect() : null;

    const clippedTexts = [];
    const crampedButtons = [];
    const tightSiblingGaps = [];

    const measureTextWidth = (el) => {
      const range = document.createRange();
      range.selectNodeContents(el);
      return range.getBoundingClientRect().width;
    };

    for (const el of root.querySelectorAll('span')) {
      if (el.offsetParent === null) continue;
      const parent = el.parentElement;
      if (!parent) continue;
      const cs = getComputedStyle(el);
      const padH = (parseFloat(cs.paddingLeft) || 0) + (parseFloat(cs.paddingRight) || 0);
      const pr = parent.getBoundingClientRect();
      const pcs = getComputedStyle(parent);
      const pPadH =
        (parseFloat(pcs.paddingLeft) || 0) +
        (parseFloat(pcs.paddingRight) || 0) +
        (parseFloat(pcs.borderLeftWidth) || 0) +
        (parseFloat(pcs.borderRightWidth) || 0);
      const textW = measureTextWidth(el);

      if (el.scrollWidth > el.clientWidth + 1.5 && cs.whiteSpace === 'nowrap') {
        clippedTexts.push({
          id: el.id || el.className,
          text: (el.textContent || '').trim(),
          scrollW: Math.round(el.scrollWidth),
          clientW: Math.round(el.clientWidth),
        });
      } else if (
        parent.dataset.paneltype === 'Button' &&
        !parent.classList.contains('SynclockHeroTile') &&
        !parent.classList.contains('SynclockModBtn') &&
        !parent.classList.contains('SynclockToggle') &&
        textW > pr.width - pPadH - 6 &&
        parent.children.length === 1
      ) {
        const marginLeft = Math.round((pr.width - textW) / 2);
        if (marginLeft < 8) {
          crampedButtons.push({
            buttonId: parent.id || parent.className,
            text: (el.textContent || '').trim(),
            textW: Math.round(textW),
            buttonW: Math.round(pr.width),
            sidePaddingPx: marginLeft,
          });
        }
      }
      // Flag tight sibling badges in hero tiles (e.g. NOW vs BOTH) or peer info rows (e.g. LATE vs HIDDEN BY YOU).
      if (el.classList.contains('SynclockTileNow')) {
        const siblingBadge = parent.querySelector('.SynclockTileBadge');
        if (siblingBadge && siblingBadge.offsetParent !== null) {
          const gap = siblingBadge.getBoundingClientRect().left - el.getBoundingClientRect().right;
          if (gap < 6) {
            tightSiblingGaps.push({
              container: parent.id,
              left: (el.textContent || '').trim(),
              right: (siblingBadge.textContent || '').trim(),
              gapPx: Math.round(gap),
            });
          }
        }
      }
      if (el.classList.contains('SynclockTag') && parent.classList.contains('SynclockPeerInfo')) {
        const statusBadge = parent.querySelector('.SynclockStatusBadge');
        if (statusBadge && statusBadge.offsetParent !== null) {
          const gap = statusBadge.getBoundingClientRect().left - el.getBoundingClientRect().right;
          if (gap < 4) {
            tightSiblingGaps.push({
              container: parent.closest('.SynclockPeerCard')?.id || 'PeerInfo',
              left: (el.textContent || '').trim(),
              right: (statusBadge.textContent || '').trim(),
              gapPx: Math.round(gap),
            });
          }
        }
      }
    }

    const metrics = {
      viewport: { width: vw, height: vh },
      drawer: drawerRect ? {
        left: Math.round(drawerRect.left),
        top: Math.round(drawerRect.top),
        width: Math.round(drawerRect.width),
        height: Math.round(drawerRect.height),
        bottom: Math.round(drawerRect.bottom),
        bottomWithCorner: Math.round(drawerRect.bottom + 5),
        bottomOverflowPx: Math.round(drawerRect.bottom - vh),
        rightOverflowPx: Math.round(drawerRect.right - vw),
      } : null,
      bodies: bodies && bodiesRect ? {
        height: Math.round(bodiesRect.height),
        scrollHeight: Math.round(bodies.scrollHeight),
        overflowY: Math.round(bodies.scrollHeight - bodies.clientHeight),
        scrollTop: Math.round(bodies.scrollTop),
        clientWidth: Math.round(bodies.clientWidth),
      } : null,
      shrunkLabels,
      clippedTexts,
      crampedButtons,
      tightSiblingGaps,
    };

    window.__SYNCLOCK_QA__ = metrics;
    const tag = document.getElementById('__qa_metrics');
    if (tag) tag.textContent = JSON.stringify(metrics);
  }

  applyLayoutPasses();
  if (document.fonts && document.fonts.ready) {
    document.fonts.ready.then(applyShrinkAndMeasure);
  } else {
    applyShrinkAndMeasure();
  }
})();
`;
