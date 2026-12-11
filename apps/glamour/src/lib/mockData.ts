import type {
  AppInfo,
  ClearPeerCacheResult,
  GlamourSettings,
  GlamourSettingsPatch,
  GlobalPackCard,
  HealthCheckItem,
  HealthCheckReport,
  HealthRemediationResult,
  HeroWardrobeEntry,
  ImportVpkResult,
  LivePeerEntry,
  LiveRuntimeStatus,
  ModSlot,
  ModSlotCard,
  OpenFolderTarget,
  PeerOverrideRequest,
  SetupResult,
  SetupSteamRequest,
  SteamDiscovery,
  UninstallRequest,
  UninstallResult,
  UpdateCheckResult,
  WardrobeOverview,
  WardrobeStats,
} from './ipc';

export type PreviewScenario =
  | 'ready'
  | 'setup-needed'
  | 'steam-running'
  | 'in-match'
  | 'health-warn'
  | 'update-available';

const VALID_SCENARIOS: ReadonlySet<PreviewScenario> = new Set([
  'ready',
  'setup-needed',
  'steam-running',
  'in-match',
  'health-warn',
  'update-available',
]);

let scenarioOverride: PreviewScenario | null = null;
let cachedStore: MockGlamourStore | null = null;
let cachedStoreScenario: PreviewScenario | null = null;

export function getPreviewScenario(): PreviewScenario {
  if (scenarioOverride) {
    return scenarioOverride;
  }
  if (typeof window !== 'undefined') {
    const raw = new URLSearchParams(window.location.search)
      .get('preview')
      ?.trim()
      .toLowerCase();
    if (raw && VALID_SCENARIOS.has(raw as PreviewScenario)) {
      return raw as PreviewScenario;
    }
  }
  return 'ready';
}

export function setPreviewScenario(scenario: PreviewScenario): void {
  scenarioOverride = scenario;
  cachedStore = null;
  cachedStoreScenario = null;
}

export function resetMockStore(): void {
  cachedStore = null;
  cachedStoreScenario = null;
}

export function getMockStore(): MockGlamourStore {
  const scenario = getPreviewScenario();
  if (!cachedStore || cachedStoreScenario !== scenario) {
    cachedStore = new MockGlamourStore(scenario);
    cachedStoreScenario = scenario;
  }
  return cachedStore;
}

// ---------------------------------------------------------------------------
// Artistic Offline SVG Hero Portraits for Browser Preview Mode
// ---------------------------------------------------------------------------

interface PortraitTheme {
  accent: string;
  secondary: string;
  initials: string;
  epithet: string;
}

const HERO_PORTRAIT_THEMES: Readonly<Record<string, PortraitTheme>> = {
  ghost: {
    accent: '#2fb888',
    secondary: '#d4af63',
    initials: 'LG',
    epithet: 'Oathkeeper',
  },
  haze: {
    accent: '#c9a45c',
    secondary: '#6a8f82',
    initials: 'HZ',
    epithet: 'Sandman',
  },
  inferno: {
    accent: '#d96b43',
    secondary: '#e0b35a',
    initials: 'IN',
    epithet: 'Afterburn',
  },
  lash: {
    accent: '#d4a64a',
    secondary: '#5c8a72',
    initials: 'LS',
    epithet: 'Contender',
  },
  atlas: {
    accent: '#5988b8',
    secondary: '#c8a35d',
    initials: 'AB',
    epithet: 'Detective',
  },
  chrono: {
    accent: '#9c78c8',
    secondary: '#d4af63',
    initials: 'PX',
    epithet: 'Thief',
  },
  wraith: {
    accent: '#9866d0',
    secondary: '#4bb590',
    initials: 'WR',
    epithet: 'Syndicate',
  },
  gigawatt: {
    accent: '#56b6c2',
    secondary: '#d4af63',
    initials: 'SV',
    epithet: 'Fugitive',
  },
  shiv: {
    accent: '#c45b5b',
    secondary: '#cfa65c',
    initials: 'SH',
    epithet: 'Baxter',
  },
  hornet: {
    accent: '#7aa2d4',
    secondary: '#d8b46a',
    initials: 'VN',
    epithet: 'Revenant',
  },
  synth: {
    accent: '#5aa68c',
    secondary: '#c99b52',
    initials: 'PK',
    epithet: 'Heir',
  },
  mirage: {
    accent: '#d49a4a',
    secondary: '#4b9b7e',
    initials: 'MR',
    epithet: 'Envoy',
  },
  tengu: {
    accent: '#6fb37f',
    secondary: '#c9a35f',
    initials: 'IV',
    epithet: 'Gargoyle',
  },
  yamato: {
    accent: '#c86060',
    secondary: '#d8b66c',
    initials: 'YM',
    epithet: 'Heirloom',
  },
  nano: {
    accent: '#64a38f',
    secondary: '#d4a758',
    initials: 'CL',
    epithet: 'Shadow',
  },
  punkgoat: {
    accent: '#c47b4e',
    secondary: '#82b596',
    initials: 'BL',
    epithet: 'Riot',
  },
};

function escapeXml(raw: string): string {
  return raw
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function buildPortraitDataUrl(slug: string, displayName: string): string {
  const theme = HERO_PORTRAIT_THEMES[slug] ?? {
    accent: '#c9a45c',
    secondary: '#4d9c7e',
    initials: displayName.slice(0, 2).toUpperCase(),
    epithet: 'Cursed Apple',
  };
  const svg = [
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 320" width="240" height="320">`,
    `<defs>`,
    `<linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">`,
    `<stop offset="0%" stop-color="#141a18"/>`,
    `<stop offset="55%" stop-color="#0d1210"/>`,
    `<stop offset="100%" stop-color="#090c0b"/>`,
    `</linearGradient>`,
    `<radialGradient id="halo" cx="50%" cy="38%" r="52%">`,
    `<stop offset="0%" stop-color="${theme.accent}" stop-opacity="0.34"/>`,
    `<stop offset="65%" stop-color="${theme.secondary}" stop-opacity="0.08"/>`,
    `<stop offset="100%" stop-color="#090c0b" stop-opacity="0"/>`,
    `</radialGradient>`,
    `</defs>`,
    `<rect width="240" height="320" fill="url(#bg)"/>`,
    `<rect width="240" height="320" fill="url(#halo)"/>`,
    `<rect x="12" y="12" width="216" height="296" fill="none" stroke="${theme.secondary}" stroke-opacity="0.32" stroke-width="1"/>`,
    `<path d="M12 34 L34 12 M206 12 L228 34 M12 286 L34 308 M206 308 L228 286" stroke="${theme.accent}" stroke-opacity="0.65" stroke-width="1.5"/>`,
    `<polygon points="120,56 178,128 120,200 62,128" fill="none" stroke="${theme.accent}" stroke-opacity="0.45" stroke-width="1.5"/>`,
    `<circle cx="120" cy="128" r="44" fill="#0d1311" stroke="${theme.secondary}" stroke-opacity="0.7" stroke-width="1.5"/>`,
    `<text x="120" y="142" text-anchor="middle" font-family="Cinzel, Georgia, serif" font-size="34" font-weight="600" letter-spacing="3" fill="#f1ece2">${theme.initials}</text>`,
    `<line x1="56" y1="228" x2="184" y2="228" stroke="${theme.secondary}" stroke-opacity="0.35" stroke-width="1"/>`,
    `<text x="120" y="256" text-anchor="middle" font-family="Cormorant Garamond, Georgia, serif" font-size="22" font-weight="600" fill="#f1ece2">${escapeXml(displayName)}</text>`,
    `<text x="120" y="278" text-anchor="middle" font-family="Instrument Sans, sans-serif" font-size="11" letter-spacing="2.4" fill="${theme.accent}">${theme.epithet.toUpperCase()}</text>`,
    `</svg>`,
  ].join('');
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

function nowEpochS(): number {
  return Math.floor(Date.now() / 1000);
}

function clone<T>(value: T): T {
  return structuredClone(value);
}

// ---------------------------------------------------------------------------
// Initial Fixture Builders
// ---------------------------------------------------------------------------

function buildInitialSettings(): GlamourSettings {
  return {
    enabled: true,
    hideNsfw: true,
    streamerSfwOnly: false,
    allowStrangerUploads: false,
    allowStrangerCustomSkins: false,
    allowStrangerCustomAudio: false,
    vanillaWhenPeerUnmodded: false,
    maxDownloadWaitMs: 3500,
    cacheCapMb: 2048,
    serverUrl: 'https://glamour.rndaom.com',
    perHeroShare: {
      ghost: true,
      haze: true,
      inferno: true,
      lash: true,
      chrono: false,
      wraith: true,
    },
    perHeroPreferLocal: {
      chrono: true,
    },
    localSelectedMod: {
      ghost: 'ghost_velvet_oath_v2',
      haze: 'haze_noir_veil',
      inferno: 'inferno_brass_atelier',
    },
    localSelectedSkin: {
      ghost: 'ghost_velvet_oath_v2',
      haze: 'haze_noir_veil',
      inferno: 'inferno_brass_atelier',
      lash: 'lash_gilded_bellhop',
      wraith: 'wraith_crimson_dealer',
      chrono: 'chrono_clockwork_violet',
      gigawatt: 'seven_arc_lamp',
    },
    localSelectedAudio: {
      ghost: 'ghost_cellos_sfx',
      haze: 'haze_noir_veil',
      inferno: 'inferno_jazz_flames_sfx',
      lash: 'lash_brass_whistle_sfx',
    },
    hiddenPeers: [],
    mutedPeers: [],
    trustedPeers: ['peer-9f3a1c8e2b4d', 'peer-4c7e8b12a0f1'],
    trustedPeerNames: {
      'peer-9f3a1c8e2b4d': 'Marrow',
      'peer-4c7e8b12a0f1': 'Bellwether',
    },
    quarantinedHashes: [
      'e41b90f7c23d81a4569e01b7f2c34890d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6',
    ],
  };
}

function buildHeroEntry(
  slug: string,
  displayName: string,
  allMods: ModSlotCard[],
  settings: GlamourSettings,
): HeroWardrobeEntry {
  const skins = allMods.filter((m) => m.hasVisuals);
  const audios = allMods.filter((m) => m.hasAudio);
  return {
    slug,
    displayName,
    hasMods: skins.length > 0 || audios.length > 0,
    activeSkinId: settings.localSelectedSkin[slug] ?? null,
    activeAudioId: settings.localSelectedAudio[slug] ?? null,
    shareMine: settings.perHeroShare[slug] ?? true,
    seeOthers: !(settings.perHeroPreferLocal[slug] ?? false),
    skins,
    audios,
    portraitPath: `/home/player/.cache/glamour/portraits/${slug}.png`,
  };
}

function buildInitialHeroes(settings: GlamourSettings): HeroWardrobeEntry[] {
  return [
    buildHeroEntry(
      'ghost',
      'Lady Geist',
      [
        {
          id: 'ghost_velvet_oath_v2',
          name: 'Velvet Oath Gown',
          sliceSha256:
            'a19c7b34f82e10d94b21c6e8f01234567890abcdef1234567890abcdef123456',
          sliceByteSize: 18_420_000,
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'library',
          sourceFile: 'pak54_geist_velvet_oath.vpk',
          packId: null,
          packHeroCount: 1,
        },
        {
          id: 'ghost_cellos_sfx',
          name: 'Chamber Cello Ability SFX',
          sliceSha256:
            'b28d6a45e91f20c83a12d5e7f12345678901bcdef2345678901bcdef23456789',
          sliceByteSize: 6_240_000,
          hasVisuals: false,
          hasAudio: true,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'library',
          sourceFile: 'pak55_geist_cello_sfx.vpk',
          packId: null,
          packHeroCount: 1,
        },
        {
          id: 'ghost_emerald_masquerade',
          name: 'Emerald Masquerade',
          sliceSha256:
            'c37e5b56d80e31b72f03e4d6a23456789012cdef3456789012cdef3456789012',
          sliceByteSize: 22_910_000,
          hasVisuals: true,
          hasAudio: true,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'addons',
          sourceFile: 'pak12_cursed_apple_noir_dir.vpk',
          packId: 'pack_cursed_apple_noir',
          packHeroCount: 4,
        },
      ],
      settings,
    ),
    buildHeroEntry(
      'haze',
      'Haze',
      [
        {
          id: 'haze_noir_veil',
          name: 'Velvet Phantom + Silenced Foley',
          sliceSha256:
            'd46f4c67c79d42a61e14f3c5b34567890123def4567890123def456789012345',
          sliceByteSize: 15_780_000,
          hasVisuals: true,
          hasAudio: true,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'library',
          sourceFile: 'pak61_haze_velvet_phantom.vpk',
          packId: null,
          packHeroCount: 1,
        },
        {
          id: 'haze_obsidian_blade',
          name: 'Obsidian Dagger Variant',
          sliceSha256:
            'e5503d78b68c53950d25a2b4c45678901234ef5678901234ef56789012345678',
          sliceByteSize: 11_300_000,
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'addons',
          sourceFile: 'pak12_cursed_apple_noir_dir.vpk',
          packId: 'pack_cursed_apple_noir',
          packHeroCount: 4,
        },
      ],
      settings,
    ),
    buildHeroEntry(
      'inferno',
      'Infernus',
      [
        {
          id: 'inferno_brass_atelier',
          name: 'Brass Atelier Bartender',
          sliceSha256:
            'f6412e89a57b64849c36b1a3d56789012345f6789012345f6789012345678901',
          sliceByteSize: 19_650_000,
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'library',
          sourceFile: 'pak40_infernus_brass_atelier.vpk',
          packId: null,
          packHeroCount: 1,
        },
        {
          id: 'inferno_jazz_flames_sfx',
          name: 'Speakeasy Vinyl Flame SFX',
          sliceSha256:
            '07321f90946a75738b47c092e678901234560789012345607890123456789012',
          sliceByteSize: 5_410_000,
          hasVisuals: false,
          hasAudio: true,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'library',
          sourceFile: 'pak41_infernus_vinyl_sfx.vpk',
          packId: 'pack_brass_orchestra_vo',
          packHeroCount: 2,
        },
      ],
      settings,
    ),
    buildHeroEntry(
      'lash',
      'Lash',
      [
        {
          id: 'lash_gilded_bellhop',
          name: 'Gilded Harbor Ringmaster',
          sliceSha256:
            '18230a01835986627a58d981f789012345671890123456718901234567890123',
          sliceByteSize: 16_890_000,
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'library',
          sourceFile: 'pak72_lash_ringmaster.vpk',
          packId: null,
          packHeroCount: 1,
        },
        {
          id: 'lash_brass_whistle_sfx',
          name: 'Harbor Bell Slam Audio',
          sliceSha256:
            '2914fb12724897516969e870a890123456782901234567829012345678901234',
          sliceByteSize: 4_870_000,
          hasVisuals: false,
          hasAudio: true,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'library',
          sourceFile: 'pak73_lash_harbor_bell_sfx.vpk',
          packId: 'pack_brass_orchestra_vo',
          packHeroCount: 2,
        },
      ],
      settings,
    ),
    buildHeroEntry(
      'wraith',
      'Wraith',
      [
        {
          id: 'wraith_crimson_dealer',
          name: 'Crimson Parlour Dealer',
          sliceSha256:
            '3a05ec236137a840587af76fb901234567893a1234567893a123456789012345',
          sliceByteSize: 14_120_000,
          hasVisuals: true,
          hasAudio: true,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'addons',
          sourceFile: 'pak12_cursed_apple_noir_dir.vpk',
          packId: 'pack_cursed_apple_noir',
          packHeroCount: 4,
        },
      ],
      settings,
    ),
    buildHeroEntry(
      'chrono',
      'Paradox',
      [
        {
          id: 'chrono_clockwork_violet',
          name: 'Astral Horologist',
          sliceSha256:
            '4b96dd345026b93f478b065ec0123456789a4b23456789a4b23456789a012345',
          sliceByteSize: 20_340_000,
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'library',
          sourceFile: 'pak33_paradox_horologist.vpk',
          packId: null,
          packHeroCount: 1,
        },
        {
          id: 'chrono_oversized_glow',
          name: 'Neon Prism (Oversized Bounds)',
          sliceSha256:
            '5c87ce454f15ca2e369c154dd123456789ab5c3456789ab5c3456789ab123456',
          sliceByteSize: 9_850_000,
          hasVisuals: true,
          hasAudio: false,
          safetyOk: false,
          skinSafetyOk: false,
          audioSafetyOk: true,
          localOnly: true,
          corrupt: false,
          safetyReason:
            'Model bounding box exceeds 1.35x vanilla silhouette tolerance (kept local-only)',
          nsfw: false,
          sourceKind: 'addons',
          sourceFile: 'pak88_paradox_neon_prism_dir.vpk',
          packId: null,
          packHeroCount: 1,
        },
      ],
      settings,
    ),
    buildHeroEntry(
      'gigawatt',
      'Seven',
      [
        {
          id: 'seven_arc_lamp',
          name: 'Tesla Arc-Lamp Executioner',
          sliceSha256:
            '6d78bf563e04db1d25ad243ce23456789abc6d456789abc6d456789abc234567',
          sliceByteSize: 17_510_000,
          hasVisuals: true,
          hasAudio: true,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'library',
          sourceFile: 'pak29_seven_arc_lamp.vpk',
          packId: null,
          packHeroCount: 1,
        },
      ],
      settings,
    ),
    buildHeroEntry(
      'atlas',
      'Abrams',
      [
        {
          id: 'abrams_private_eye',
          name: 'Raincoat Private Eye',
          sliceSha256:
            '7e69ae672df3ec0c14be332bf3456789abcd7e56789abcd7e56789abcd345678',
          sliceByteSize: 13_400_000,
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: false,
          sourceKind: 'addons',
          sourceFile: 'pak12_cursed_apple_noir_dir.vpk',
          packId: 'pack_cursed_apple_noir',
          packHeroCount: 4,
        },
      ],
      settings,
    ),
    buildHeroEntry(
      'hornet',
      'Vindicta',
      [
        {
          id: 'vindicta_silver_lace',
          name: 'Silver Lace Mourning',
          sliceSha256:
            '8f5a9d781ce2fd9b03cf421ae456789abcde8f6789abcde8f6789abcde456789',
          sliceByteSize: 12_780_000,
          hasVisuals: true,
          hasAudio: false,
          safetyOk: true,
          skinSafetyOk: true,
          audioSafetyOk: true,
          localOnly: false,
          corrupt: false,
          safetyReason: null,
          nsfw: true,
          sourceKind: 'library',
          sourceFile: 'pak79_vindicta_silver_lace.vpk',
          packId: null,
          packHeroCount: 1,
        },
      ],
      settings,
    ),
    buildHeroEntry('shiv', 'Shiv', [], settings),
    buildHeroEntry('synth', 'Pocket', [], settings),
    buildHeroEntry('mirage', 'Mirage', [], settings),
    buildHeroEntry('tengu', 'Ivy', [], settings),
    buildHeroEntry('yamato', 'Yamato', [], settings),
    buildHeroEntry('nano', 'Calico', [], settings),
    buildHeroEntry('punkgoat', 'Billy', [], settings),
  ];
}

interface PackDefinition {
  packId: string;
  name: string;
  sourceKind: 'addons' | 'library';
  nsfw: boolean;
}

const PACK_DEFS: ReadonlyArray<PackDefinition> = [
  {
    packId: 'pack_cursed_apple_noir',
    name: 'Cursed Apple Noir Collection',
    sourceKind: 'addons',
    nsfw: false,
  },
  {
    packId: 'pack_brass_orchestra_vo',
    name: 'Brass & Strings Ultimate Audio Suite',
    sourceKind: 'library',
    nsfw: false,
  },
];

function computeGlobalPacks(heroes: HeroWardrobeEntry[]): GlobalPackCard[] {
  return PACK_DEFS.map((def) => {
    let heroCount = 0;
    let visualHeroCount = 0;
    let audioHeroCount = 0;
    let activeHeroCount = 0;
    let activeSkinCount = 0;
    let activeAudioCount = 0;
    let unsafeHeroCount = 0;

    for (const hero of heroes) {
      const skinMod = hero.skins.find((m) => m.packId === def.packId);
      const audioMod = hero.audios.find((m) => m.packId === def.packId);
      if (!skinMod && !audioMod) continue;

      heroCount += 1;
      if (skinMod) visualHeroCount += 1;
      if (audioMod) audioHeroCount += 1;
      const skinOn = Boolean(skinMod && hero.activeSkinId === skinMod.id);
      const audioOn = Boolean(audioMod && hero.activeAudioId === audioMod.id);
      if (skinOn) activeSkinCount += 1;
      if (audioOn) activeAudioCount += 1;
      if (skinOn || audioOn) activeHeroCount += 1;
      if ((skinMod && !skinMod.safetyOk) || (audioMod && !audioMod.safetyOk)) {
        unsafeHeroCount += 1;
      }
    }

    return {
      packId: def.packId,
      name: def.name,
      heroCount,
      visualHeroCount,
      audioHeroCount,
      activeHeroCount,
      activeSkinCount,
      activeAudioCount,
      hasVisuals: visualHeroCount > 0,
      hasAudio: audioHeroCount > 0,
      safetyOk: unsafeHeroCount === 0,
      unsafeHeroCount,
      nsfw: def.nsfw,
      sourceKind: def.sourceKind,
    };
  });
}

function buildInMatchPeers(): LivePeerEntry[] {
  return [
    {
      peerId: 'peer-9f3a1c8e2b4d',
      heroSlug: 'inferno',
      playerName: 'Marrow',
      modName: 'Brass Atelier Bartender',
      sliceSha256:
        'f6412e89a57b64849c36b1a3d56789012345f6789012345f6789012345678901',
      status: 'Loaded',
      hidden: false,
      muted: false,
      trusted: true,
      nsfw: false,
      missedWindow: false,
      source: 'gamebanana',
      hasVisuals: true,
      hasAudio: false,
      byteSize: 19_650_000,
      reportCount: 0,
      audioPendingApproval: false,
      audioLayerName: null,
      audioLayerBytes: null,
    },
    {
      peerId: 'peer-4c7e8b12a0f1',
      heroSlug: 'lash',
      playerName: 'Bellwether',
      modName: 'Gilded Harbor Ringmaster',
      sliceSha256:
        '18230a01835986627a58d981f789012345671890123456718901234567890123',
      status: 'Loaded',
      hidden: false,
      muted: false,
      trusted: true,
      nsfw: false,
      missedWindow: false,
      source: 'gamebanana',
      hasVisuals: true,
      hasAudio: false,
      byteSize: 16_890_000,
      reportCount: 0,
      audioPendingApproval: false,
      audioLayerName: null,
      audioLayerBytes: null,
    },
    {
      peerId: 'peer-8c19e4b20a3d',
      heroSlug: 'chrono',
      playerName: 'Sable',
      modName: 'Astral Horologist',
      sliceSha256:
        '4b96dd345026b93f478b065ec0123456789a4b23456789a4b23456789a012345',
      status: 'Loaded',
      hidden: false,
      muted: false,
      trusted: false,
      nsfw: false,
      missedWindow: false,
      source: 'gamebanana',
      hasVisuals: true,
      hasAudio: false,
      byteSize: 20_340_000,
      reportCount: 0,
      audioPendingApproval: true,
      audioLayerName: 'Clockwork Chime SFX',
      audioLayerBytes: 2_202_009,
    },
    {
      peerId: 'peer-71d4e2a908bb',
      heroSlug: 'haze',
      playerName: 'Vesper',
      modName: 'Velvet Phantom + Silenced Foley',
      sliceSha256:
        'd46f4c67c79d42a61e14f3c5b34567890123def4567890123def456789012345',
      status: 'Downloading',
      hidden: false,
      muted: false,
      trusted: false,
      nsfw: false,
      missedWindow: false,
      source: 'gamebanana',
      hasVisuals: true,
      hasAudio: true,
      byteSize: 15_780_000,
      reportCount: 0,
      audioPendingApproval: false,
      audioLayerName: null,
      audioLayerBytes: null,
    },
    {
      peerId: 'peer-2e88a01fc550',
      heroSlug: 'wraith',
      playerName: 'Croupier',
      modName: 'Parlour Jazz Ability SFX',
      sliceSha256:
        '9911cc22dd33ee44ff5500112233445566778899aabbccddeeff001122334455',
      status: 'Blocked: Unverified Upload',
      hidden: false,
      muted: false,
      trusted: false,
      nsfw: false,
      missedWindow: false,
      source: 'r2',
      hasVisuals: false,
      hasAudio: true,
      byteSize: 2_202_009,
      reportCount: 0,
      audioPendingApproval: false,
      audioLayerName: null,
      audioLayerBytes: null,
    },
    {
      peerId: 'peer-5a12b7d43109',
      heroSlug: 'atlas',
      playerName: 'Rook',
      modName: 'Vanilla',
      sliceSha256: '',
      status: 'Vanilla fallback',
      hidden: false,
      muted: false,
      trusted: false,
      nsfw: false,
      missedWindow: false,
      source: 'r2',
      hasVisuals: false,
      hasAudio: false,
      byteSize: 0,
      reportCount: 0,
      audioPendingApproval: false,
      audioLayerName: null,
      audioLayerBytes: null,
    },
  ];
}

function summarizeReport(
  checks: HealthCheckItem[],
  platform = 'linux-x86_64',
): HealthCheckReport {
  let pass = 0;
  let warn = 0;
  let fail = 0;
  for (const c of checks) {
    if (c.status === 'pass') pass += 1;
    else if (c.status === 'warn') warn += 1;
    else fail += 1;
  }
  const ok = fail === 0;
  const lines = [`Glamour Diagnostics v0.2.6 (${platform})`, ''];
  for (const c of checks) {
    lines.push(`[${c.status.toUpperCase()}] ${c.id.padEnd(20)} ${c.name}`);
    lines.push(`       ${c.summary}`);
    if (c.detail) lines.push(`       detail: ${c.detail}`);
    if (c.hint) lines.push(`       hint:   ${c.hint}`);
  }
  lines.push(
    '',
    `Result: ${ok ? 'OK' : 'FAILED'} (${pass} passed, ${warn} warnings, ${fail} failed)`,
  );

  return {
    ok,
    appVersion: '0.2.6',
    platform,
    generatedAtEpochS: nowEpochS(),
    summary: { pass, warn, fail, total: checks.length },
    checks,
    redactedText: lines.join('\n'),
  };
}

// ---------------------------------------------------------------------------
// Stateful Interactive Preview Store
// ---------------------------------------------------------------------------

export class MockGlamourStore {
  private scenario: PreviewScenario;
  private appInfo: AppInfo;
  private settings: GlamourSettings;
  private heroes: HeroWardrobeEntry[];
  private cacheBytes: number;
  private steamDiscovery: SteamDiscovery;
  private liveStatus: LiveRuntimeStatus;
  private healthChecks: HealthCheckItem[];
  private logs: string[];
  private importedCounter = 0;

  constructor(scenario: PreviewScenario) {
    this.scenario = scenario;
    const steamConfigured =
      scenario !== 'setup-needed' && scenario !== 'steam-running';
    const steamRunning =
      scenario === 'steam-running' || scenario === 'in-match';
    const expectedLauncherPath =
      '/home/player/.local/share/glamour/glamour-launch.sh';
    const recommendedLaunchOptions = `"${expectedLauncherPath}" %command%`;

    this.appInfo = {
      name: 'Glamour',
      version: '0.2.6',
      platform: 'linux',
      arch: 'x86_64',
      repoUrl: 'https://github.com/rndaom/glamour',
      signpathPolicyUrl:
        'https://github.com/rndaom/glamour/blob/main/CODE_SIGNING_POLICY.md',
      configDir: '/home/player/.config/glamour',
      cacheDir: '/home/player/.cache/glamour',
      runtimePrefix: '/home/player/.local/share/glamour',
      runtimeStateDir: '/home/player/.local/state/glamour',
      agentLogPath: '/home/player/.local/state/glamour/glamour-agent.log',
      citadelDir:
        '/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel',
      softwareRenderer: false,
      deviceId:
        '9f3a1c8e2b4d5a6f7e8d9c0b1a2f3e4d5c6b7a8990a1b2c3d4e5f60718293a4b',
    };

    this.settings = buildInitialSettings();
    this.heroes = buildInitialHeroes(this.settings);
    this.cacheBytes = 384 * 1024 * 1024;

    this.steamDiscovery = {
      steamRoot: '/home/player/.local/share/Steam',
      steamRunning,
      deadlockCitadelDir: this.appInfo.citadelDir,
      expectedLauncherPath,
      recommendedLaunchOptions,
      accounts: [
        {
          accountId: '104928173',
          steamId64: '76561198065193901',
          personaName: 'rndaom',
          accountName: 'rndaom',
          mostRecent: true,
          localconfigPath:
            '/home/player/.local/share/Steam/userdata/104928173/config/localconfig.vdf',
          currentLaunchOptions: steamConfigured
            ? recommendedLaunchOptions
            : '-novid',
          glamourConfigured: steamConfigured,
        },
        {
          accountId: '284719205',
          steamId64: '76561198244984933',
          personaName: 'MidnightPatron',
          accountName: 'midnight_patron',
          mostRecent: false,
          localconfigPath:
            '/home/player/.local/share/Steam/userdata/284719205/config/localconfig.vdf',
          currentLaunchOptions: '',
          glamourConfigured: false,
        },
      ],
    };

    const inMatch = scenario === 'in-match';
    this.liveStatus = {
      state: !steamConfigured
        ? 'setup_needed'
        : inMatch
          ? 'in_match'
          : 'ready',
      agentRunning: inMatch,
      agentPid: inMatch ? 41892 : null,
      agentVersion: inMatch ? '0.2.6' : null,
      mountMode: inMatch ? 'fuse3' : null,
      bridgePort: inMatch ? 47291 : null,
      steamConfigured,
      deadlockFound: true,
      serverUrl: this.settings.serverUrl,
      activeMatchId: inMatch ? 'match_48291044' : null,
      currentMap: inMatch ? 'dl_midtown' : null,
      localHeroSlug: inMatch ? 'ghost' : null,
      activePeers: inMatch ? buildInMatchPeers() : [],
      syncProgress: inMatch
        ? {
            active: true,
            completed: 4,
            total: 5,
            label: 'Fetching Haze — Velvet Phantom (14.2 MB)',
          }
        : null,
      updatedAtEpochS: nowEpochS(),
    };

    this.healthChecks = this.buildInitialHealthChecks(
      scenario,
      steamConfigured,
    );
    this.logs = this.buildInitialLogs(inMatch);
  }

  private buildInitialHealthChecks(
    scenario: PreviewScenario,
    steamConfigured: boolean,
  ): HealthCheckItem[] {
    return [
      {
        id: 'deadlock_install',
        name: 'Deadlock installation',
        status: 'pass',
        summary: 'Found Deadlock game/citadel with valid pak01_dir.vpk',
        detail: this.appInfo.citadelDir,
        hint: null,
        fixAction: null,
      },
      {
        id: 'gameinfo_gi',
        name: 'gameinfo.gi mount order',
        status: scenario === 'health-warn' ? 'fail' : 'pass',
        summary:
          scenario === 'health-warn'
            ? 'Stale citadel/glamour entry found in gameinfo.gi after unclean exit'
            : 'gameinfo.gi clean and PGIVersion intact (zero conflict with CompLock HUD++)',
        detail:
          scenario === 'health-warn'
            ? 'Backup file gameinfo.gi.glamour.bak detected.'
            : 'SearchPaths validated cleanly.',
        hint:
          scenario === 'health-warn'
            ? 'Run Repair gameinfo.gi to restore cleanly from backup.'
            : null,
        fixAction: scenario === 'health-warn' ? 'repair_gameinfo' : null,
      },
      {
        id: 'mount_backend',
        name: 'Virtual VPK mount backend',
        status: 'pass',
        summary: 'FUSE3 (/dev/fuse) available for zero-copy virtual VPK mounting',
        detail: 'fusermount3 3.16.2 detected; no root privileges required.',
        hint: null,
        fixAction: null,
      },
      {
        id: 'panorama_ui',
        name: 'In-Game Escape Menu overlay',
        status: 'pass',
        summary: 'Bundled Panorama dist verified (SHA-256 manifest match)',
        detail: 'bridge.html, glamour_ui.js, and host layout patch verified.',
        hint: null,
        fixAction: null,
      },
      {
        id: 'local_mods',
        name: 'Mod Library & Safety Gate',
        status: scenario === 'health-warn' ? 'warn' : 'pass',
        summary:
          scenario === 'health-warn'
            ? '1 auto-quarantined peer hash present and 1 mod kept local-only'
            : '13 hero mods scanned; safety validator active on all shared slices',
        detail:
          scenario === 'health-warn'
            ? 'Paradox — Neon Prism kept local-only; 1 quarantined hash in settings.json.'
            : 'Zero corrupt VPKs detected across addons/ and library/.',
        hint:
          scenario === 'health-warn'
            ? 'Clear quarantined hashes if the upstream mod has been fixed.'
            : null,
        fixAction: scenario === 'health-warn' ? 'clear_quarantine' : null,
      },
      {
        id: 'steam_install',
        name: 'Steam installation',
        status: 'pass',
        summary: this.steamDiscovery.steamRunning
          ? 'Steam found with 2 local account(s) (running)'
          : 'Steam found with 2 local account(s) (not running)',
        detail: 'root=~/.local/share/Steam | accounts=2',
        hint: null,
        fixAction: null,
      },
      {
        id: 'steam_launch_options',
        name: 'Steam Launch Options',
        status: steamConfigured ? 'pass' : 'warn',
        summary: steamConfigured
          ? 'Configured for 1 of 2 Steam account(s)'
          : 'Glamour is not yet enabled in Deadlock Steam Launch Options',
        detail: steamConfigured
          ? `configured=1/2 | expected_launcher=${this.steamDiscovery.expectedLauncherPath}`
          : 'configured=0/2 | account rndaom currently has: -novid',
        hint: steamConfigured
          ? null
          : 'Click Enable in Steam to configure Deadlock automatically.',
        fixAction: steamConfigured ? null : 'setup_steam',
      },
      {
        id: 'runtime_bundle',
        name: 'Glamour runtime bundle',
        status: scenario === 'health-warn' ? 'warn' : 'pass',
        summary:
          scenario === 'health-warn'
            ? 'Installed runtime (0.2.5) differs from Glamour (0.2.6)'
            : 'Installed and up to date (0.2.6)',
        detail:
          'prefix=~/.local/share/glamour | agent=present | launcher=present | panorama=present',
        hint:
          scenario === 'health-warn'
            ? 'Run Sync Runtime Bundle to update installed runtime files.'
            : null,
        fixAction: scenario === 'health-warn' ? 'sync_bundle' : null,
      },
      {
        id: 'network_server',
        name: 'Sync relay connectivity',
        status: 'pass',
        summary: 'Reachable at https://glamour.rndaom.com (34 ms)',
        detail: 'TLS 1.3 handshake OK; Cloudflare Worker health endpoint 200 OK.',
        hint: null,
        fixAction: null,
      },
    ];
  }

  private buildInitialLogs(inMatch: boolean): string[] {
    const base = [
      '2026-12-09T15:39:11Z INFO  glamour_desktop: initialized v0.2.6 (linux/x86_64)',
      '2026-12-09T15:39:11Z INFO  steam_discovery: detected Steam root at ~/.local/share/Steam (2 accounts)',
      '2026-12-09T15:39:11Z INFO  library: scanned 13 installed mods across 9 heroes in 42ms (cache hit 100%)',
      '2026-12-09T15:39:12Z INFO  safety_gate: 12/13 slices verified VAC-safe & silhouette-compliant (1 local-only)',
    ];
    if (inMatch) {
      base.push(
        '2026-12-09T15:44:02Z INFO  glamour_agent: spawned pid=41892 mount=fuse3 bridge=127.0.0.1:47291',
        '2026-12-09T15:44:05Z INFO  vfs: mounted virtual pak01_dir.vpk at game/citadel/glamour (zero-copy VPK v2)',
        '2026-12-09T15:46:19Z INFO  log_tailer: entered match match_48291044 map=dl_midtown local_hero=ghost',
        '2026-12-09T15:46:20Z INFO  sync_client: room joined (5 peers discovered, 2 trusted friends)',
        '2026-12-09T15:46:21Z INFO  sync_client: loaded peer peer-9f3a1c8e2b4d (Infernus — Brass Atelier Bartender)',
        '2026-12-09T15:46:21Z INFO  sync_client: loaded peer peer-4c7e8b12a0f1 (Lash — Gilded Harbor Ringmaster)',
        '2026-12-09T15:46:22Z WARN  sync_client: blocked peer-2e88a01fc550 (Wraith) — unverified stranger upload policy',
        '2026-12-09T15:46:22Z INFO  sync_client: downloading Haze — Velvet Phantom (14.2 MB, 4/5 complete)',
      );
    } else {
      base.push(
        '2026-12-09T15:41:08Z INFO  runtime_probe: glamour-agent idle (will auto-start when Deadlock launches)',
      );
    }
    return base;
  }

  private computeStats(): WardrobeStats {
    let moddedHeroes = 0;
    const uniqueMods = new Set<string>();
    const addonFiles = new Set<string>();
    const libraryFiles = new Set<string>();

    for (const hero of this.heroes) {
      if (hero.hasMods) moddedHeroes += 1;
      for (const m of [...hero.skins, ...hero.audios]) {
        uniqueMods.add(`${hero.slug}:${m.id}`);
        if (m.sourceKind === 'addons') {
          addonFiles.add(m.sourceFile);
        } else {
          libraryFiles.add(m.sourceFile);
        }
      }
    }

    return {
      totalMods: uniqueMods.size,
      moddedHeroes,
      addonsCount: addonFiles.size,
      libraryCount: libraryFiles.size,
      cacheBytes: this.cacheBytes,
      cacheCapBytes: this.settings.cacheCapMb * 1024 * 1024,
      quarantinedCount: this.settings.quarantinedHashes.length,
      trustedPeersCount: this.settings.trustedPeers.length,
    };
  }

  private buildWardrobeOverview(): WardrobeOverview {
    return clone({
      heroes: this.heroes,
      globalPacks: computeGlobalPacks(this.heroes),
      settings: this.settings,
      stats: this.computeStats(),
    });
  }

  getAppInfo(): AppInfo {
    return clone(this.appInfo);
  }

  getLiveStatus(): LiveRuntimeStatus {
    this.liveStatus.updatedAtEpochS = nowEpochS();
    return clone(this.liveStatus);
  }

  getSteamDiscovery(): SteamDiscovery {
    return clone(this.steamDiscovery);
  }

  setupSteamOneClick(req: SetupSteamRequest): SetupResult {
    if (this.steamDiscovery.steamRunning && !req.autoRestartSteam) {
      return {
        status: 'steam_running',
        message:
          'Steam is currently running. Close Steam first or allow Glamour to restart Steam automatically so localconfig.vdf changes persist.',
        configuredAccounts: [],
        backupPaths: [],
        manualLaunchOptions: this.steamDiscovery.recommendedLaunchOptions,
        steamRestarted: false,
        filesCopied: 0,
      };
    }

    const targets = new Set(
      req.accountIds.length > 0
        ? req.accountIds
        : this.steamDiscovery.accounts
            .filter((a) => a.mostRecent)
            .map((a) => a.accountId),
    );
    const configuredAccounts: string[] = [];
    const backupPaths: string[] = [];

    for (const acc of this.steamDiscovery.accounts) {
      if (targets.has(acc.accountId)) {
        acc.glamourConfigured = true;
        acc.currentLaunchOptions = this.steamDiscovery.recommendedLaunchOptions;
        configuredAccounts.push(acc.accountId);
        backupPaths.push(`${acc.localconfigPath}.glamour.bak`);
      }
    }

    const steamRestarted =
      this.steamDiscovery.steamRunning && req.autoRestartSteam;
    this.steamDiscovery.steamRunning = steamRestarted;
    this.liveStatus.steamConfigured = configuredAccounts.length > 0;
    if (
      this.liveStatus.state === 'setup_needed' &&
      this.liveStatus.steamConfigured
    ) {
      this.liveStatus.state = 'ready';
    }

    const steamCheck = this.healthChecks.find(
      (c) => c.id === 'steam_launch_options',
    );
    if (steamCheck && configuredAccounts.length > 0) {
      steamCheck.status = 'pass';
      steamCheck.summary = `Configured for ${configuredAccounts.length} Steam account(s)`;
      steamCheck.hint = null;
      steamCheck.fixAction = null;
    }

    this.logs.push(
      `${new Date().toISOString()} INFO  setup: configured Steam launch options for accounts [${configuredAccounts.join(', ')}]`,
    );

    return {
      status: 'installed',
      message: steamRestarted
        ? 'Steam was restarted and Deadlock launch options are now configured for Glamour.'
        : 'Deadlock launch options are configured. Launch Deadlock from Steam whenever you are ready.',
      configuredAccounts,
      backupPaths,
      manualLaunchOptions: this.steamDiscovery.recommendedLaunchOptions,
      steamRestarted,
      filesCopied: 14,
    };
  }

  uninstallOneClick(req: UninstallRequest): UninstallResult {
    if (this.steamDiscovery.steamRunning && !req.autoRestartSteam) {
      return {
        status: 'steam_running',
        message:
          'Close Steam or enable automatic Steam restart before restoring localconfig.vdf.',
        restoredAccounts: [],
        removedPaths: [],
        gameinfoCleaned: false,
        prefixRemoved: false,
        userDataPurged: false,
        steamRestarted: false,
      };
    }

    const targets = new Set(
      req.accountIds.length > 0
        ? req.accountIds
        : this.steamDiscovery.accounts.map((a) => a.accountId),
    );
    const restoredAccounts: string[] = [];
    for (const acc of this.steamDiscovery.accounts) {
      if (targets.has(acc.accountId) && acc.glamourConfigured) {
        acc.glamourConfigured = false;
        acc.currentLaunchOptions = '';
        restoredAccounts.push(acc.accountId);
      }
    }

    const removedPaths: string[] = [];
    if (req.removeRuntimeFiles) {
      removedPaths.push(this.appInfo.runtimePrefix);
    }
    if (req.purgeUserData) {
      removedPaths.push(this.appInfo.configDir, this.appInfo.cacheDir);
    }

    this.liveStatus.steamConfigured = false;
    this.liveStatus.state = 'setup_needed';
    this.logs.push(
      `${new Date().toISOString()} INFO  uninstall: restored ${restoredAccounts.length} Steam account(s)`,
    );

    return {
      status: 'uninstalled',
      message: 'Glamour launch options were cleanly removed from Steam.',
      restoredAccounts,
      removedPaths,
      gameinfoCleaned: true,
      prefixRemoved: req.removeRuntimeFiles,
      userDataPurged: req.purgeUserData,
      steamRestarted: this.steamDiscovery.steamRunning && req.autoRestartSteam,
    };
  }

  launchDeadlock(): void {
    this.logs.push(
      `${new Date().toISOString()} INFO  launcher: requested steam://rungameid/1422450 (preview no-op)`,
    );
  }

  getWardrobeOverview(_forceRescan: boolean): WardrobeOverview {
    return this.buildWardrobeOverview();
  }

  getHeroPortraitDataUrl(heroSlug: string): string | null {
    const hero = this.heroes.find((h) => h.slug === heroSlug);
    const displayName = hero?.displayName ?? heroSlug;
    return buildPortraitDataUrl(heroSlug, displayName);
  }

  selectHeroSlot(
    heroSlug: string,
    slot: ModSlot,
    modId: string | null,
  ): WardrobeOverview {
    const hero = this.heroes.find((h) => h.slug === heroSlug);
    if (hero) {
      if (slot === 'skin' || slot === 'both') {
        hero.activeSkinId = modId;
        this.settings.localSelectedSkin[heroSlug] = modId;
      }
      if (slot === 'audio' || slot === 'both') {
        hero.activeAudioId = modId;
        this.settings.localSelectedAudio[heroSlug] = modId;
      }
      this.settings.localSelectedMod[heroSlug] =
        hero.activeSkinId ?? hero.activeAudioId;
    }
    return this.buildWardrobeOverview();
  }

  selectGlobalPack(
    packId: string,
    enabled: boolean,
    slot: ModSlot = 'both',
    overrideCustom = false,
  ): WardrobeOverview {
    const wantSkin = slot !== 'audio';
    const wantAudio = slot !== 'skin';
    const affectedCount = this.heroes.filter(
      (h) =>
        h.skins.some((m) => m.packId === packId) ||
        h.audios.some((m) => m.packId === packId),
    ).length;
    const isBroadPack = affectedCount >= 10;

    for (const hero of this.heroes) {
      if (wantSkin) {
        const skinMod = hero.skins.find((m) => m.packId === packId);
        if (skinMod && !skinMod.corrupt) {
          if (enabled) {
            const currentCustom =
              hero.activeSkinId &&
              hero.activeSkinId !== skinMod.id &&
              hero.skins.find((m) => m.id === hero.activeSkinId)?.packHeroCount ===
                1;
            if (!isBroadPack || overrideCustom || !currentCustom) {
              hero.activeSkinId = skinMod.id;
              this.settings.localSelectedSkin[hero.slug] = skinMod.id;
            }
          } else if (hero.activeSkinId === skinMod.id) {
            hero.activeSkinId = null;
            this.settings.localSelectedSkin[hero.slug] = null;
          }
        }
      }
      if (wantAudio) {
        const audioMod = hero.audios.find((m) => m.packId === packId);
        if (audioMod && !audioMod.corrupt) {
          if (enabled) {
            const currentCustom =
              hero.activeAudioId &&
              hero.activeAudioId !== audioMod.id &&
              hero.audios.find((m) => m.id === hero.activeAudioId)
                ?.packHeroCount === 1;
            if (!isBroadPack || overrideCustom || !currentCustom) {
              hero.activeAudioId = audioMod.id;
              this.settings.localSelectedAudio[hero.slug] = audioMod.id;
            }
          } else if (hero.activeAudioId === audioMod.id) {
            hero.activeAudioId = null;
            this.settings.localSelectedAudio[hero.slug] = null;
          }
        }
      }
    }
    return this.buildWardrobeOverview();
  }

  setHeroSharing(
    heroSlug: string,
    shareMine?: boolean,
    seeOthers?: boolean,
  ): WardrobeOverview {
    const hero = this.heroes.find((h) => h.slug === heroSlug);
    if (hero) {
      if (typeof shareMine === 'boolean') {
        hero.shareMine = shareMine;
        this.settings.perHeroShare[heroSlug] = shareMine;
      }
      if (typeof seeOthers === 'boolean') {
        hero.seeOthers = seeOthers;
        this.settings.perHeroPreferLocal[heroSlug] = !seeOthers;
      }
    }
    return this.buildWardrobeOverview();
  }

  setPeerOverride(
    peerId: string,
    override: PeerOverrideRequest,
  ): GlamourSettings {
    const toggle = (list: string[], val: boolean | undefined) => {
      if (typeof val !== 'boolean') return list;
      return val
        ? [...list.filter((x) => x !== peerId), peerId]
        : list.filter((x) => x !== peerId);
    };
    this.settings.hiddenPeers = toggle(
      this.settings.hiddenPeers,
      override.hidden,
    );
    this.settings.mutedPeers = toggle(this.settings.mutedPeers, override.muted);
    this.settings.trustedPeers = toggle(
      this.settings.trustedPeers,
      override.trusted,
    );
    for (const peer of this.liveStatus.activePeers) {
      if (peer.peerId === peerId) {
        if (typeof override.hidden === 'boolean') {
          peer.hidden = override.hidden;
          peer.status = override.hidden ? 'Hidden' : 'Loaded';
        }
        if (typeof override.muted === 'boolean') {
          peer.muted = override.muted;
        }
        if (typeof override.trusted === 'boolean') {
          peer.trusted = override.trusted;
          if (override.trusted && peer.status === 'Blocked: Unverified Upload') {
            peer.status = 'Loaded';
          } else if (
            !override.trusted &&
            peer.status === 'Loaded' &&
            peer.source !== 'gamebanana'
          ) {
            peer.status = 'Blocked: Unverified Upload';
          }
          if (override.trusted && peer.audioPendingApproval) {
            peer.audioPendingApproval = false;
          }
        }
      }
    }
    return clone(this.settings);
  }

  updateSettings(patch: GlamourSettingsPatch): GlamourSettings {
    const hasSplit =
      patch.allowStrangerCustomSkins !== undefined ||
      patch.allowStrangerCustomAudio !== undefined;
    const allowStrangerCustomSkins = hasSplit
      ? (patch.allowStrangerCustomSkins ??
        this.settings.allowStrangerCustomSkins)
      : (patch.allowStrangerUploads ?? this.settings.allowStrangerCustomSkins);
    const allowStrangerCustomAudio = hasSplit
      ? (patch.allowStrangerCustomAudio ??
        this.settings.allowStrangerCustomAudio)
      : (patch.allowStrangerUploads ?? this.settings.allowStrangerCustomAudio);
    const allowStrangerUploads = hasSplit
      ? allowStrangerCustomSkins && allowStrangerCustomAudio
      : (patch.allowStrangerUploads ?? this.settings.allowStrangerUploads);

    this.settings = {
      ...this.settings,
      ...patch,
      allowStrangerCustomSkins,
      allowStrangerCustomAudio,
      allowStrangerUploads,
      maxDownloadWaitMs: Math.min(
        10000,
        Math.max(
          1000,
          patch.maxDownloadWaitMs ?? this.settings.maxDownloadWaitMs,
        ),
      ),
      cacheCapMb: Math.min(
        32768,
        Math.max(256, patch.cacheCapMb ?? this.settings.cacheCapMb),
      ),
    };
    this.liveStatus.serverUrl = this.settings.serverUrl;
    return clone(this.settings);
  }

  importVpkFile(sourcePath: string): ImportVpkResult {
    this.importedCounter += 1;
    const parts = sourcePath.split(/[/\\]/);
    const fileName =
      parts[parts.length - 1] || `imported_mod_${this.importedCounter}.vpk`;
    const stem = fileName.replace(/\.vpk$/i, '').replace(/[_-]+/g, ' ');
    const prettyName = stem.replace(/\b\w/g, (ch) => ch.toUpperCase());

    const targetHero =
      this.heroes.find((h) =>
        fileName.toLowerCase().includes(h.slug.toLowerCase()),
      ) ?? this.heroes[0];

    const byteSize = 12_450_000;
    const card: ModSlotCard = {
      id: `imported_${targetHero.slug}_${this.importedCounter}`,
      name: prettyName,
      sliceSha256: `${String(this.importedCounter).padStart(4, '0')}9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b9c8d7e6f5a4b3c2d1e0f`,
      sliceByteSize: byteSize,
      hasVisuals: true,
      hasAudio: false,
      safetyOk: true,
      skinSafetyOk: true,
      audioSafetyOk: true,
      localOnly: false,
      corrupt: false,
      safetyReason: null,
      nsfw: false,
      sourceKind: 'library',
      sourceFile: fileName,
      packId: null,
      packHeroCount: 1,
    };

    targetHero.skins.unshift(card);
    targetHero.hasMods = true;

    const importedPath = `${this.appInfo.configDir}/library/${fileName}`;
    this.logs.push(
      `${new Date().toISOString()} INFO  library: imported ${fileName} for hero ${targetHero.displayName}`,
    );

    return {
      importedPath,
      fileName,
      byteSize,
      renamed: false,
      overview: this.buildWardrobeOverview(),
    };
  }

  clearPeerCache(): ClearPeerCacheResult {
    const freedBytes = this.cacheBytes;
    const removedFiles = freedBytes > 0 ? 19 : 0;
    this.cacheBytes = 0;
    this.logs.push(
      `${new Date().toISOString()} INFO  cache: cleared ${(freedBytes / (1024 * 1024)).toFixed(1)} MB of peer slices`,
    );
    return {
      removedFiles,
      freedBytes,
      stats: this.computeStats(),
    };
  }

  unquarantineHash(hash: string): GlamourSettings {
    this.settings.quarantinedHashes = this.settings.quarantinedHashes.filter(
      (h) => h !== hash,
    );
    return clone(this.settings);
  }

  addTrustedPeer(peerId: string, nickname?: string): GlamourSettings {
    const normalized = peerId.trim().toLowerCase();
    if (!/^[0-9a-f]{64}$/.test(normalized)) {
      throw new Error('Friend code must be a 64-character hex ID.');
    }
    if (!this.settings.trustedPeers.includes(normalized)) {
      this.settings.trustedPeers = [...this.settings.trustedPeers, normalized];
    }
    const cleanName = nickname?.trim();
    if (cleanName) {
      this.settings.trustedPeerNames = {
        ...(this.settings.trustedPeerNames ?? {}),
        [normalized]: cleanName,
      };
    }
    for (const peer of this.liveStatus.activePeers) {
      if (peer.peerId.toLowerCase() === normalized) {
        peer.trusted = true;
        if (peer.status === 'Blocked: Unverified Upload') {
          peer.status = 'Loaded';
        }
        if (peer.audioPendingApproval) {
          peer.audioPendingApproval = false;
        }
      }
    }
    return clone(this.settings);
  }

  removeTrustedPeer(peerId: string): GlamourSettings {
    this.settings.trustedPeers = this.settings.trustedPeers.filter(
      (p) => p !== peerId,
    );
    if (this.settings.trustedPeerNames && peerId in this.settings.trustedPeerNames) {
      const nextNames = { ...this.settings.trustedPeerNames };
      delete nextNames[peerId];
      this.settings.trustedPeerNames = nextNames;
    }
    return clone(this.settings);
  }

  runHealthCheck(checkNetwork: boolean): HealthCheckReport {
    const checks = clone(this.healthChecks).filter(
      (c) =>
        checkNetwork ||
        (c.id !== 'sync_relay' &&
          c.id !== 'network_server' &&
          c.id !== 'network_bridge'),
    );
    return summarizeReport(checks);
  }

  runHealthRemediation(
    actionId: string,
    autoRestartSteam = false,
    checkNetwork = true,
  ): HealthRemediationResult {
    if (actionId === 'repair_gameinfo') {
      const check = this.healthChecks.find((c) => c.id === 'gameinfo_gi');
      if (check) {
        check.status = 'pass';
        check.summary =
          'Recovered gameinfo.gi from backup and removed stale citadel/glamour entry.';
        check.detail = 'SearchPaths validated cleanly.';
        check.hint = null;
        check.fixAction = null;
      }
      return {
        actionId,
        ok: true,
        needsSteamRestart: false,
        message: 'Recovered gameinfo.gi from backup cleanly.',
        report: this.runHealthCheck(checkNetwork),
      };
    }

    if (actionId === 'clear_quarantine') {
      const cleared = this.settings.quarantinedHashes.length;
      this.settings.quarantinedHashes = [];
      const check = this.healthChecks.find((c) => c.id === 'local_mods');
      if (check) {
        check.status = 'pass';
        check.summary = 'All quarantined hashes cleared; library safety gate active';
        check.hint = null;
        check.fixAction = null;
      }
      return {
        actionId,
        ok: true,
        needsSteamRestart: false,
        message: `Cleared ${cleared} auto-quarantined peer hash(es).`,
        report: this.runHealthCheck(checkNetwork),
      };
    }

    if (actionId === 'sync_bundle') {
      const check = this.healthChecks.find((c) => c.id === 'runtime_bundle');
      if (check) {
        check.status = 'pass';
        check.summary = 'Installed and up to date (0.2.6)';
        check.hint = null;
        check.fixAction = null;
      }
      return {
        actionId,
        ok: true,
        needsSteamRestart: false,
        message: 'Synced 14 runtime file(s) (v0.2.6) to ~/.local/share/glamour.',
        report: this.runHealthCheck(checkNetwork),
      };
    }

    if (actionId === 'install_winfsp') {
      const check = this.healthChecks.find((c) => c.id === 'mount_backend');
      if (check) {
        check.status = 'pass';
        check.summary = 'WinFsp driver installed and ready.';
        check.hint = null;
        check.fixAction = null;
      }
      return {
        actionId,
        ok: true,
        needsSteamRestart: false,
        message: 'WinFsp installed cleanly.',
        report: this.runHealthCheck(checkNetwork),
      };
    }

    if (actionId === 'setup_steam') {
      const res = this.setupSteamOneClick({
        accountIds: [],
        autoRestartSteam,
      });
      return {
        actionId,
        ok: res.status === 'installed',
        needsSteamRestart: res.status === 'steam_running',
        message: res.message,
        report: this.runHealthCheck(checkNetwork),
      };
    }

    return {
      actionId,
      ok: false,
      needsSteamRestart: false,
      message: `Unknown remediation action: ${actionId}`,
      report: this.runHealthCheck(checkNetwork),
    };
  }

  checkForUpdates(): UpdateCheckResult {
    const updateAvailable = this.scenario === 'update-available';
    const linuxAsset = {
      name: 'Glamour_0.2.7_amd64.AppImage',
      downloadUrl:
        'https://github.com/rndaom/glamour/releases/download/v0.2.7/Glamour_0.2.7_amd64.AppImage',
      sizeBytes: 24_810_496,
      contentType: 'application/octet-stream',
    };
    return {
      currentVersion: this.appInfo.version,
      latestVersion: updateAvailable ? '0.2.7' : this.appInfo.version,
      updateAvailable,
      releaseName: updateAvailable ? 'Glamour v0.2.7' : 'Glamour v0.2.6',
      releaseUrl: updateAvailable
        ? 'https://github.com/rndaom/glamour/releases/tag/v0.2.7'
        : 'https://github.com/rndaom/glamour/releases/tag/v0.2.6',
      releaseNotes: updateAvailable
        ? 'Glamour v0.2.7 improves live peer sync reliability, Steam setup diagnostics, and multi-match stability.'
        : 'You are running the latest release of Glamour.',
      publishedAt: updateAvailable
        ? '2026-12-10T14:00:00Z'
        : '2026-12-10T09:00:00Z',
      recommendedAsset: updateAvailable ? linuxAsset : null,
      allAssets: updateAvailable ? [linuxAsset] : [],
      checksumsUrl: updateAvailable
        ? 'https://github.com/rndaom/glamour/releases/download/v0.2.7/SHA256SUMS.txt'
        : null,
      checkedAtEpochS: nowEpochS(),
    };
  }

  getRecentLogs(maxLines: number): string[] {
    const clamped = Math.max(1, Math.min(2000, maxLines));
    return this.logs.slice(-clamped);
  }

  openFolder(target: OpenFolderTarget): void {
    this.logs.push(
      `${new Date().toISOString()} INFO  shell: open folder requested (${target})`,
    );
  }
}
