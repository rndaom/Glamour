// Deadlock Hero ID <-> Glamour slug & display name fallback registry.
// Live mappings from glamour-agent's HeroCatalog always take precedence when present.

import { LocalHeroState, normalizeHeroSlug } from './protocol';

export const HERO_ID_TO_SLUG: Readonly<Record<number, string>> = Object.freeze({
  1: 'inferno',
  2: 'gigawatt',
  3: 'hornet',
  4: 'ghost',
  6: 'atlas',
  7: 'wraith',
  8: 'forge',
  10: 'chrono',
  11: 'dynamo',
  12: 'kelvin',
  13: 'haze',
  14: 'astro',
  15: 'bebop',
  16: 'nano',
  17: 'orion',
  18: 'krill',
  19: 'shiv',
  20: 'tengu',
  25: 'warden',
  27: 'yamato',
  31: 'lash',
  35: 'viscous',
  50: 'synth',
  52: 'mirage',
  58: 'viper',
  60: 'magician',
  63: 'vampirebat',
  64: 'drifter',
  65: 'priest',
  66: 'frank',
  67: 'bookworm',
  69: 'doorman',
  72: 'punkgoat',
  76: 'necro',
  77: 'fencer',
  78: 'deadpack',
  79: 'familiar',
  80: 'werewolf',
  81: 'unicorn',
  84: 'ratking',
  85: 'chessmaster',
  86: 'artist',
  87: 'nurse',
  88: 'baba',
});

export const HERO_SLUG_TO_DISPLAY_NAME: Readonly<Record<string, string>> = Object.freeze({
  atlas: 'Abrams',
  fencer: 'Apollo',
  baba: 'Baba',
  bebop: 'Bebop',
  punkgoat: 'Billy',
  nano: 'Calico',
  unicorn: 'Celeste',
  deadpack: 'Deadman Danny',
  drifter: 'Drifter',
  dynamo: 'Dynamo',
  necro: 'Graves',
  orion: 'Grey Talon',
  haze: 'Haze',
  astro: 'Holliday',
  inferno: 'Infernus',
  tengu: 'Ivy',
  kelvin: 'Kelvin',
  ghost: 'Lady Geist',
  lash: 'Lash',
  forge: 'McGinnis',
  vampirebat: 'Mina',
  mirage: 'Mirage',
  krill: 'Mo & Krill',
  nurse: 'Nurse Harrow',
  bookworm: 'Paige',
  chrono: 'Paradox',
  synth: 'Pocket',
  ratking: 'Rat King',
  familiar: 'Rem',
  gigawatt: 'Seven',
  shiv: 'Shiv',
  werewolf: 'Silver',
  magician: 'Sinclair',
  chessmaster: 'Solomon',
  doorman: 'The Doorman',
  priest: 'Venator',
  frank: 'Victor',
  hornet: 'Vindicta',
  artist: 'Violet',
  viscous: 'Viscous',
  viper: 'Vyper',
  warden: 'Warden',
  wraith: 'Wraith',
  yamato: 'Yamato',
});

const DISPLAY_NAME_TO_SLUG: Readonly<Record<string, string>> = (() => {
  const map: Record<string, string> = {};
  for (const [slug, name] of Object.entries(HERO_SLUG_TO_DISPLAY_NAME)) {
    map[name.toLowerCase()] = slug;
  }
  return Object.freeze(map);
})();

export function resolveHeroSlug(
  heroId: number | null | undefined,
  heroNameText?: string | null,
  dynamicHeroIdMap?: Record<string, string> | null,
): string | null {
  if (typeof heroId === 'number' && Number.isInteger(heroId) && heroId > 0) {
    const dyn = dynamicHeroIdMap ? dynamicHeroIdMap[String(heroId)] : undefined;
    if (dyn) return normalizeHeroSlug(dyn);
    const known = HERO_ID_TO_SLUG[heroId];
    if (known) return known;
  }

  if (typeof heroNameText === 'string' && heroNameText.trim()) {
    const cleaned = heroNameText.replace(/\s+/g, ' ').trim().toLowerCase();
    if (DISPLAY_NAME_TO_SLUG[cleaned]) return DISPLAY_NAME_TO_SLUG[cleaned];
    if (HERO_SLUG_TO_DISPLAY_NAME[cleaned]) return cleaned;
  }

  if (typeof heroId === 'number' && Number.isInteger(heroId) && heroId > 0) {
    return `hero_${heroId}`;
  }
  return null;
}

export const HERO_SLUG_TO_PORTRAIT_IMAGE: Readonly<Record<string, string>> = Object.freeze({
  atlas: 's2r://panorama/images/heroes/bull_card_psd.vtex',
  orion: 's2r://panorama/images/heroes/archer_card_psd.vtex',
  krill: 's2r://panorama/images/heroes/digger_card_psd.vtex',
  forge: 's2r://panorama/images/heroes/engineer_card_psd.vtex',
  ghost: 's2r://panorama/images/heroes/spectre_card_psd.vtex',
  viper: 's2r://panorama/images/heroes/kali_card_psd.vtex',
  dynamo: 's2r://panorama/images/heroes/sumo_card_psd.vtex',
});

export function displayHeroName(slug: string, localHeroes?: readonly LocalHeroState[]): string {
  const norm = normalizeHeroSlug(slug);
  if (!norm) return 'Unknown';
  if (localHeroes) {
    for (const h of localHeroes) {
      if (h.slug === norm && h.displayName) return h.displayName;
    }
  }
  if (HERO_SLUG_TO_DISPLAY_NAME[norm]) return HERO_SLUG_TO_DISPLAY_NAME[norm];
  const fallbackMatch = /^hero_(\d+)$/.exec(norm);
  if (fallbackMatch) return `Hero ${fallbackMatch[1]}`;
  return norm.charAt(0).toUpperCase() + norm.slice(1);
}

export function portraitImageForHero(slug: string, localHeroes?: readonly LocalHeroState[]): string {
  const norm = normalizeHeroSlug(slug);
  if (localHeroes) {
    for (const h of localHeroes) {
      if (h.slug === norm && h.portraitImage) return h.portraitImage;
    }
  }
  if (!norm) return 's2r://panorama/images/heroes/generic_vertical_psd.vtex';
  if (HERO_SLUG_TO_PORTRAIT_IMAGE[norm]) return HERO_SLUG_TO_PORTRAIT_IMAGE[norm];
  if (!HERO_SLUG_TO_DISPLAY_NAME[norm]) {
    return 's2r://panorama/images/heroes/generic_vertical_psd.vtex';
  }
  return `s2r://panorama/images/heroes/${norm}_card_psd.vtex`;
}
