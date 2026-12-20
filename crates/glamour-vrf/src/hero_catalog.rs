//! Dynamic Deadlock hero catalog parsed directly from stock `scripts/heroes.vdata_c`.
//!
//! Avoids hardcoding hero names, IDs, or model/soundevent paths so Glamour survives
//! Valve patches and new hero releases automatically.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use crate::remap::HeroRootPaths;
use crate::vpk::{VpkArchive, normalize_path};
use crate::vrf::VrfResource;
use crate::{Error, Result};

const HEROES_VDATA_PATH: &str = "scripts/heroes.vdata_c";

#[derive(Debug, Clone)]
pub struct HeroInfo {
    pub hero_id: u32,
    /// Valve vdata key, e.g. `"hero_atlas"`, `"hero_nano"`.
    pub key: String,
    /// Canonical Glamour slug without `hero_` prefix, e.g. `"atlas"`, `"nano"`.
    pub slug: String,
    /// Official localized English Deadlock display name (e.g. `"Abrams"`, `"Calico"`, `"Paradox"`).
    pub display_name: String,
    /// Verified Panorama `s2r://panorama/images/heroes/..._card_psd.vtex` portrait path.
    pub portrait_image: Option<String>,
    pub dev_state: String,
    pub roots: HeroRootPaths,
    /// Directory prefixes belonging to this hero (e.g. `models/heroes_staging/nano/`,
    /// `sounds/abilities/abrams/`, `sounds/vo/atlas/`).
    pub dir_prefixes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct HeroCatalog {
    pub heroes: BTreeMap<String, HeroInfo>, // keyed by slug (e.g. "atlas", "nano")
    pub by_id: HashMap<u32, String>,
    /// Exact compiled stock asset path (`.vmdl_c`, `.vmat_c`, `.vtex_c`, `.vsndevts_c`, `.vsnd_c`)
    /// -> set of hero slugs that reference it.
    pub asset_owners: HashMap<String, BTreeSet<String>>,
}

impl HeroCatalog {
    /// Parses `scripts/heroes.vdata_c` from stock `citadel/pak01_dir.vpk` and indexes
    /// every playable hero's root models, materials, textures, and soundevents.
    pub fn from_stock_vpk(stock: &VpkArchive) -> Result<Self> {
        let raw = stock.read_entry(HEROES_VDATA_PATH)?;
        let vrf = VrfResource::parse(&raw)?;
        let data_blk = vrf
            .blocks
            .iter()
            .find(|b| &b.tag == b"DATA")
            .ok_or_else(|| Error::InvalidVrf("heroes.vdata_c missing DATA block".into()))?;
        let doc = Kv3Document::parse(&data_blk.data)?;
        let entries = doc
            .root
            .as_object()
            .ok_or_else(|| Error::InvalidKv3("heroes.vdata_c root is not an object".into()))?;

        // Collect all active hero slugs up front so a Valve copy-paste bug in `heroes.vdata_c`
        // (e.g. `hero_frank` / `hero_priest` inheriting `soundevents/hero/warden.vsndevts`) can
        // never steal another hero's soundevents or directory aliases, and so localization loading
        // can accept hero slugs containing `_` that are actual active heroes.
        let mut active_slugs = BTreeSet::new();
        for (key, node) in entries {
            if !key.starts_with("hero_") || key == "hero_base" {
                continue;
            }
            if node
                .get("m_bDisabled")
                .and_then(kv3_as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            if node
                .get("m_HeroID")
                .and_then(kv3_as_u32)
                .is_some_and(|id| id > 0)
            {
                let slug = key.strip_prefix("hero_").unwrap_or(key).to_ascii_lowercase();
                active_slugs.insert(slug);
            }
        }

        let localized_names = stock
            .dir_path
            .parent()
            .map(|dir| load_localized_hero_names(dir, &active_slugs))
            .unwrap_or_default();

        let mut heroes = BTreeMap::new();
        let mut by_id = HashMap::new();
        let mut asset_owners: HashMap<String, BTreeSet<String>> = HashMap::new();

        for (key, node) in entries {
            if !key.starts_with("hero_") || key == "hero_base" {
                continue;
            }
            let disabled = node
                .get("m_bDisabled")
                .and_then(kv3_as_bool)
                .unwrap_or(false);
            if disabled {
                continue;
            }
            let Some(hero_id) = node.get("m_HeroID").and_then(kv3_as_u32) else {
                continue;
            };
            if hero_id == 0 {
                continue;
            }
            let slug = key.strip_prefix("hero_").unwrap_or(key).to_ascii_lowercase();
            let dev_state = node
                .get("m_eHeroDevelopmentState")
                .and_then(Kv3Node::as_str)
                .unwrap_or("")
                .to_string();
            // Skip placeholder/unreleased stub heroes whose model isn't in stock VPK.
            let model_vmdl_c = node
                .get("m_strModelName")
                .and_then(Kv3Node::as_str)
                .map(|s| ensure_compiled_suffix(&normalize_path(s)))
                .filter(|p| stock.contains(p));

            // Prefer `soundevents/hero/<slug>.vsndevts_c` when present in stock VPK so newer
            // heroes whose `m_hGameSoundEventScript` is omitted or copy-pasted from another hero
            // (e.g. `drifter`, `frank`, `priest`) still bind to their own soundevent file.
            let direct_hero_se = format!("soundevents/hero/{slug}.vsndevts_c");
            let vdata_hero_se = node
                .get("m_hGameSoundEventScript")
                .and_then(Kv3Node::as_str)
                .map(|s| ensure_compiled_suffix(&normalize_path(s)))
                .filter(|p| stock.contains(p))
                .filter(|p| {
                    let stem = p
                        .strip_prefix("soundevents/hero/")
                        .and_then(|s| s.strip_suffix(".vsndevts_c"));
                    !stem.is_some_and(|st| st != slug && active_slugs.contains(st))
                });
            let hero_soundevents_c = if stock.contains(&direct_hero_se) {
                Some(direct_hero_se)
            } else {
                vdata_hero_se
            };

            let direct_vo_se = format!("soundevents/vo/generated_vo_hero_{slug}.vsndevts_c");
            let vdata_vo_se = node
                .get("m_hGeneratedVOEventScript")
                .and_then(Kv3Node::as_str)
                .map(|s| ensure_compiled_suffix(&normalize_path(s)))
                .filter(|p| stock.contains(p))
                .filter(|p| {
                    let stem = p
                        .strip_prefix("soundevents/vo/generated_vo_hero_")
                        .and_then(|s| s.strip_suffix(".vsndevts_c"));
                    !stem.is_some_and(|st| st != slug && active_slugs.contains(st))
                });
            let vo_soundevents_c = if stock.contains(&direct_vo_se) {
                Some(direct_vo_se)
            } else {
                vdata_vo_se
            };

            if model_vmdl_c.is_none() && hero_soundevents_c.is_none() {
                continue;
            }

            let display_name = localized_names
                .get(&slug)
                .cloned()
                .unwrap_or_else(|| title_case_slug(&slug));
            let portrait_image = resolve_hero_portrait(stock, node, &slug);

            let info = HeroInfo {
                hero_id,
                key: key.clone(),
                slug: slug.clone(),
                display_name,
                portrait_image,
                dev_state,
                roots: HeroRootPaths {
                    slug: slug.clone(),
                    model_vmdl_c,
                    hero_soundevents_c,
                    vo_soundevents_c,
                },
                dir_prefixes: Vec::new(),
            };
            by_id.insert(hero_id, slug.clone());
            heroes.insert(slug, info);
        }

        // Ensure no two heroes claim the exact same root VPK path (e.g. `genericperson` and
        // `targetdummy` both pointing at `models/heroes_wip/gen_man/gen_man.vmdl_c`) BEFORE
        // walking model/soundevent assets or building `dir_prefixes`, so losing duplicates
        // never pollute `dir_prefixes` or `asset_owners`.
        deduplicate_root_field(&mut heroes, |r| &r.model_vmdl_c, |r| &mut r.model_vmdl_c);
        deduplicate_root_field(
            &mut heroes,
            |r| &r.hero_soundevents_c,
            |r| &mut r.hero_soundevents_c,
        );
        deduplicate_root_field(
            &mut heroes,
            |r| &r.vo_soundevents_c,
            |r| &mut r.vo_soundevents_c,
        );

        fn walk_model_or_mesh_refs(
            stock: &VpkArchive,
            path_c: &str,
            slug: &str,
            depth: u8,
            visited_meshes: &mut BTreeSet<String>,
            asset_owners: &mut HashMap<String, BTreeSet<String>>,
        ) {
            if depth > 3 {
                return;
            }
            let Ok(raw) = stock.read_entry(path_c) else {
                return;
            };
            let Ok(vrf) = VrfResource::parse(&raw) else {
                return;
            };
            let Ok(refs) = vrf.rerl_entries() else {
                return;
            };
            for r in refs {
                let ref_c = ensure_compiled_suffix(&normalize_path(&r.path));
                if ref_c.ends_with(".vmesh_c") {
                    if !is_shared_global_asset(&ref_c) {
                        asset_owners
                            .entry(ref_c.clone())
                            .or_default()
                            .insert(slug.to_string());
                    }
                    if visited_meshes.insert(ref_c.clone()) {
                        walk_model_or_mesh_refs(
                            stock,
                            &ref_c,
                            slug,
                            depth + 1,
                            visited_meshes,
                            asset_owners,
                        );
                    }
                } else if ref_c.ends_with(".vmat_c") {
                    if !is_shared_global_asset(&ref_c) {
                        asset_owners
                            .entry(ref_c.clone())
                            .or_default()
                            .insert(slug.to_string());
                    }
                    if let Ok(mat_raw) = stock.read_entry(&ref_c)
                        && let Ok(mat_vrf) = VrfResource::parse(&mat_raw)
                        && let Ok(mat_refs) = mat_vrf.rerl_entries()
                    {
                        for tr in mat_refs {
                            let tex_c = ensure_compiled_suffix(&normalize_path(&tr.path));
                            if tex_c.ends_with(".vtex_c") && !is_shared_global_asset(&tex_c) {
                                asset_owners
                                    .entry(tex_c)
                                    .or_default()
                                    .insert(slug.to_string());
                            }
                        }
                    }
                }
            }
        }

        for (slug, info) in &mut heroes {
            let mut prefixes = BTreeSet::new();

            // Walk deduplicated root model -> external meshes / materials -> textures.
            if let Some(m_path) = info.roots.model_vmdl_c.clone() {
                if !is_shared_global_asset(&m_path) {
                    asset_owners
                        .entry(m_path.clone())
                        .or_default()
                        .insert(slug.clone());
                }
                if let Some(hero_dir) = hero_root_dir(&m_path) {
                    let parts: Vec<&str> = m_path.split('/').collect();
                    if parts.len() >= 3 && (parts[2] == slug.as_str() || !active_slugs.contains(parts[2])) {
                        prefixes.insert(hero_dir);
                    }
                }
                let mut visited_meshes = BTreeSet::new();
                walk_model_or_mesh_refs(
                    stock,
                    &m_path,
                    slug,
                    0,
                    &mut visited_meshes,
                    &mut asset_owners,
                );
            }

            // Walk deduplicated hero soundevents -> `.vsnd_c`.
            for se_path in [&info.roots.hero_soundevents_c, &info.roots.vo_soundevents_c]
                .into_iter()
                .flatten()
            {
                if !is_shared_global_asset(se_path) {
                    asset_owners
                        .entry(se_path.clone())
                        .or_default()
                        .insert(slug.clone());
                }
                if let Ok(se_raw) = stock.read_entry(se_path)
                    && let Ok(se_vrf) = VrfResource::parse(&se_raw)
                    && let Ok(strings) = se_vrf.kv3_strings_in(b"DATA")
                {
                    for s in strings {
                        let norm = normalize_path(&s);
                        let logical = norm.strip_suffix("_c").unwrap_or(&norm);
                        if logical.ends_with(".vsnd") {
                            let vsnd_c = format!("{logical}_c");
                            if !is_shared_global_asset(&vsnd_c) {
                                asset_owners
                                    .entry(vsnd_c)
                                    .or_default()
                                    .insert(slug.clone());
                            }
                        }
                    }
                }
            }

            // Add canonical alias prefixes for ability/weapon/vo/particle folders,
            // never stealing another active hero's canonical slug.
            let mut aliases = BTreeSet::new();
            aliases.insert(slug.clone());
            if let Some(se_path) = &info.roots.hero_soundevents_c
                && let Some(stem) = se_path
                    .strip_prefix("soundevents/hero/")
                    .and_then(|s| s.strip_suffix(".vsndevts_c"))
                && (stem == slug.as_str() || !active_slugs.contains(stem))
            {
                aliases.insert(stem.to_string());
            }
            if let Some(vo_path) = &info.roots.vo_soundevents_c
                && let Some(stem) = vo_path
                    .strip_prefix("soundevents/vo/generated_vo_hero_")
                    .and_then(|s| s.strip_suffix(".vsndevts_c"))
                && (stem == slug.as_str() || !active_slugs.contains(stem))
            {
                aliases.insert(stem.to_string());
            }
            if let Some(m_path) = &info.roots.model_vmdl_c {
                let parts: Vec<&str> = m_path.split('/').collect();
                if parts.len() >= 3
                    && (parts[1] == "heroes"
                        || parts[1] == "heroes_wip"
                        || parts[1] == "heroes_staging")
                    && (parts[2] == slug.as_str() || !active_slugs.contains(parts[2]))
                {
                    aliases.insert(parts[2].to_string());
                }
            }
            for alias in aliases {
                prefixes.insert(format!("models/abilities/{alias}/"));
                prefixes.insert(format!("models/weapons/{alias}/"));
                prefixes.insert(format!("models/heroes/{alias}/"));
                prefixes.insert(format!("models/heroes_wip/{alias}/"));
                prefixes.insert(format!("models/heroes_staging/{alias}/"));
                prefixes.insert(format!("sounds/abilities/{alias}/"));
                prefixes.insert(format!("sounds/weapons/{alias}/"));
                prefixes.insert(format!("sounds/vo/{alias}/"));
                prefixes.insert(format!("sounds/player/footsteps/{alias}/"));
                prefixes.insert(format!("sounds/player/movement/{alias}/"));
                prefixes.insert(format!("particles/abilities/{alias}/"));
                prefixes.insert(format!("particles/weapon_fx/{alias}/"));
                prefixes.insert(format!("materials/particle/abilities/{alias}/"));
            }

            info.dir_prefixes = prefixes.into_iter().collect();
        }

        // Prevent cross-hero ownership bleed when hero B's stock soundevent or model happens to
        // reuse a file living inside hero A's dedicated hero folder (even if hero A did not
        // reference that specific file in its own root, so `owners.len() == 1`).
        for (asset_path, owners) in &mut asset_owners {
            let dir_owners: BTreeSet<String> = heroes
                .iter()
                .filter(|(_, info)| {
                    info.dir_prefixes
                        .iter()
                        .any(|prefix| asset_path.starts_with(prefix))
                })
                .map(|(slug, _)| slug.clone())
                .collect();
            if !dir_owners.is_empty() {
                let overlap: BTreeSet<String> = owners.intersection(&dir_owners).cloned().collect();
                if !overlap.is_empty() && overlap.len() < owners.len() {
                    *owners = overlap;
                } else if overlap.is_empty() {
                    *owners = dir_owners;
                }
            }
        }

        Ok(Self {
            heroes,
            by_id,
            asset_owners,
        })
    }

    pub fn get(&self, slug: &str) -> Option<&HeroInfo> {
        self.heroes.get(&slug.to_ascii_lowercase())
    }

    /// Resolves which hero slug(s) own a given compiled VPK asset path.
    pub fn owners_of(&self, path_c: &str) -> Vec<String> {
        let norm = normalize_path(path_c);
        if is_shared_global_asset(&norm) {
            return Vec::new();
        }
        if let Some(owners) = self.asset_owners.get(&norm) {
            return owners.iter().cloned().collect();
        }
        let mut matched = BTreeSet::new();
        for (slug, info) in &self.heroes {
            if info.dir_prefixes.iter().any(|p| norm.starts_with(p)) {
                matched.insert(slug.clone());
            }
        }
        matched.into_iter().collect()
    }
}

fn deduplicate_root_field(
    heroes: &mut BTreeMap<String, HeroInfo>,
    get_ref: impl Fn(&HeroRootPaths) -> &Option<String>,
    get_mut: impl Fn(&mut HeroRootPaths) -> &mut Option<String>,
) {
    let mut by_path: HashMap<String, Vec<String>> = HashMap::new();
    for (slug, info) in heroes.iter() {
        if let Some(p) = get_ref(&info.roots) {
            by_path.entry(p.clone()).or_default().push(slug.clone());
        }
    }
    for (path, mut claimants) in by_path {
        if claimants.len() <= 1 {
            continue;
        }
        claimants.sort_by(|a, b| {
            let key = |s: &str| {
                let is_debug = heroes
                    .get(s)
                    .is_some_and(|h| h.dev_state.contains("DebugOnly"));
                let matches_slug = path.contains(&format!("/{s}/"))
                    || path.contains(&format!("/{s}."))
                    || path.contains(&format!("_{s}."));
                (is_debug, !matches_slug)
            };
            key(a).cmp(&key(b)).then_with(|| a.cmp(b))
        });
        for loser in &claimants[1..] {
            if let Some(info) = heroes.get_mut(loser) {
                *get_mut(&mut info.roots) = None;
            }
        }
    }
}

fn kv3_as_bool(node: &Kv3Node) -> Option<bool> {
    match node.value {
        Kv3Value::Bool(b) => Some(b),
        _ => None,
    }
}

fn kv3_as_u32(node: &Kv3Node) -> Option<u32> {
    match node.value {
        Kv3Value::Int32(v) if v >= 0 => Some(v as u32),
        Kv3Value::UInt32(v) => Some(v),
        Kv3Value::Int64(v) if v >= 0 && v <= u32::MAX as i64 => Some(v as u32),
        Kv3Value::UInt64(v) if v <= u32::MAX as u64 => Some(v as u32),
        _ => None,
    }
}

fn read_text_with_bom(path: &std::path::Path) -> Option<String> {
    let raw = std::fs::read(path).ok()?;
    if raw.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    if raw.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    let slice = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);
    Some(String::from_utf8_lossy(slice).into_owned())
}

fn load_localized_hero_names(
    citadel_dir: &std::path::Path,
    active_slugs: &BTreeSet<String>,
) -> HashMap<String, String> {
    let mut names = HashMap::new();
    let candidates = [
        citadel_dir
            .join("resource/localization/citadel_gc_hero_names/citadel_gc_hero_names_english.txt"),
        citadel_dir.join("resource/localization/citadel_heroes/citadel_heroes_english.txt"),
    ];
    for path in candidates {
        let Some(raw) = read_text_with_bom(&path) else {
            continue;
        };
        for line in raw.lines() {
            let trimmed = line.trim();
            if !trimmed.starts_with("\"hero_") {
                continue;
            }
            let Some((key, value)) = parse_kv_pair(trimmed) else {
                continue;
            };
            let key_clean = key.strip_suffix(":n").unwrap_or(&key);
            let Some(slug_raw) = key_clean.strip_prefix("hero_") else {
                continue;
            };
            let slug_lower = slug_raw.to_ascii_lowercase();
            // Skip secondary localization tokens like hero_atlas_search, hero_atlas_lore, hero_atlas_sort,
            // while allowing real active hero slugs that contain underscores.
            if slug_lower.is_empty()
                || (slug_lower.contains('_') && !active_slugs.contains(&slug_lower))
            {
                continue;
            }
            names.entry(slug_lower).or_insert(value);
        }
    }
    names
}

fn parse_quoted_token(input: &str) -> Option<(String, &str)> {
    let mut chars = input.char_indices();
    if chars.next()?.1 != '"' {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for (idx, ch) in chars {
        if escaped {
            match ch {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                other => out.push(other),
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some((out, &input[idx + 1..]));
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_kv_pair(line: &str) -> Option<(String, String)> {
    let (key, rest) = parse_quoted_token(line)?;
    let (val, _) = parse_quoted_token(rest.trim_start())?;
    Some((key, val))
}

fn title_case_slug(slug: &str) -> String {
    let mut chars = slug.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Extracts and verifies the hero's Panorama portrait texture path from its `heroes.vdata_c`
/// KV3 node (preferring `*_card_psd.vtex`, then `*_vertical_psd.vtex`, then `*_sm_psd.vtex`).
fn resolve_hero_portrait(stock: &VpkArchive, node: &Kv3Node, slug: &str) -> Option<String> {
    let mut raw_strings = Vec::new();
    collect_kv3_strings(node, &mut raw_strings);

    let mut candidates: Vec<(u8, usize, String)> = Vec::new();
    for raw in raw_strings {
        let norm = normalize_path(&raw);
        let stripped = norm.strip_prefix("s2r://").unwrap_or(&norm);
        let path_no_c = if let Some(rest) = norm.strip_prefix("file://{images}/") {
            let clean = rest.trim_start_matches('/').strip_suffix("_c").unwrap_or(rest.trim_start_matches('/'));
            if let Some(stem) = clean.strip_suffix(".psd") {
                format!("panorama/images/{stem}_psd.vtex")
            } else if let Some(stem) = clean.strip_suffix(".png") {
                format!("panorama/images/{stem}_png.vtex")
            } else if clean.ends_with(".vtex") {
                format!("panorama/images/{clean}")
            } else {
                continue;
            }
        } else {
            let clean = stripped.strip_suffix("_c").unwrap_or(stripped);
            if !clean.starts_with("panorama/images/heroes/") {
                continue;
            }
            if let Some(stem) = clean.strip_suffix(".psd") {
                format!("{stem}_psd.vtex")
            } else if let Some(stem) = clean.strip_suffix(".png") {
                format!("{stem}_png.vtex")
            } else if clean.ends_with(".vtex") {
                clean.to_string()
            } else {
                continue;
            }
        };

        if !path_no_c.starts_with("panorama/images/heroes/")
            || path_no_c.contains("/backgrounds/")
            || path_no_c.contains("/guns/")
            || path_no_c.contains("/hero_names/")
            || path_no_c.contains("_critical_")
            || path_no_c.contains("_gloat_")
        {
            continue;
        }
        let compiled = format!("{path_no_c}_c");
        if !stock.contains(&compiled) {
            continue;
        }

        let filename = path_no_c.rsplit('/').next().unwrap_or("");
        let rank = if filename == format!("{slug}_card_psd.vtex") {
            0
        } else if filename.ends_with("_card_psd.vtex") {
            1
        } else if filename == format!("{slug}_vertical_psd.vtex") {
            2
        } else if filename.ends_with("_vertical_psd.vtex") {
            3
        } else if filename.ends_with("_sm_psd.vtex") {
            4
        } else {
            continue;
        };
        candidates.push((rank, filename.len(), path_no_c));
    }

    // Fallback: check direct slug texture in stock VPK if vdata omitted an explicit string.
    if candidates.is_empty() {
        for suffix in ["_card_psd.vtex", "_vertical_psd.vtex", "_sm_psd.vtex"] {
            let p = format!("panorama/images/heroes/{slug}{suffix}");
            if stock.contains(&format!("{p}_c")) {
                return Some(format!("s2r://{p}"));
            }
        }
        return None;
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    Some(format!("s2r://{}", candidates[0].2))
}

fn collect_kv3_strings(node: &Kv3Node, out: &mut Vec<String>) {
    match &node.value {
        Kv3Value::String(s) => out.push(s.clone()),
        Kv3Value::Array(items) => {
            for item in items {
                collect_kv3_strings(item, out);
            }
        }
        Kv3Value::Object(entries) => {
            for (_, v) in entries {
                collect_kv3_strings(v, out);
            }
        }
        _ => {}
    }
}

fn ensure_compiled_suffix(path: &str) -> String {
    if path.ends_with("_c") {
        path.to_string()
    } else {
        format!("{path}_c")
    }
}

fn hero_root_dir(model_path: &str) -> Option<String> {
    let parts: Vec<&str> = model_path.split('/').collect();
    if parts.len() >= 4
        && (parts[1] == "heroes" || parts[1] == "heroes_wip" || parts[1] == "heroes_staging")
    {
        return Some(format!("{}/{}/{}/", parts[0], parts[1], parts[2]));
    }
    None
}

/// Returns true for paths that are shared globally across heroes or belong strictly to
/// world/HUD/trooper/item/UI systems (never attributed to a single hero).
pub fn is_shared_global_asset(norm: &str) -> bool {
    norm.starts_with("panorama/")
        || norm.starts_with("maps/")
        || norm.starts_with("postprocessing/")
        || norm.starts_with("resource/")
        || norm.starts_with("scripts/")
        || norm.starts_with("cfg/")
        || norm.starts_with("shaders/")
        || norm.starts_with("soundstacks/")
        || norm.starts_with("soundevents/music/")
        || norm.starts_with("soundevents/npc/")
        || norm.starts_with("soundevents/items/")
        || norm.starts_with("materials/default/")
        || norm.starts_with("materials/abstract/")
        || norm.starts_with("materials/dev/")
        || norm.starts_with("materials/environment/")
        || norm.starts_with("materials/blends/")
        || norm.starts_with("materials/brick/")
        || norm.starts_with("materials/concrete/")
        || norm.starts_with("materials/decaltests/")
        || norm.starts_with("materials/fx/")
        || norm.starts_with("materials/glass/")
        || norm.starts_with("materials/marble/")
        || norm.starts_with("materials/megascans/")
        || norm.starts_with("materials/metal/")
        || norm.starts_with("materials/models/npc/")
        || norm.starts_with("materials/models/props/")
        || norm.starts_with("materials/overlays/")
        || norm.starts_with("materials/signage/")
        || norm.starts_with("materials/simple/")
        || norm.starts_with("materials/stone/")
        || norm.starts_with("materials/tile/")
        || norm.starts_with("materials/ui/")
        || norm.starts_with("materials/window/")
        || norm.starts_with("materials/wood/")
        || norm.starts_with("materials/particle/shield/")
        || norm.starts_with("sounds/common/")
        || norm.starts_with("sounds/items/")
        || norm.starts_with("sounds/upgrades/")
        || norm.starts_with("sounds/ambient/")
        || norm.starts_with("sounds/ui/")
        || norm.starts_with("sounds/npc/")
        || norm.starts_with("sounds/mods/")
        || norm.starts_with("sounds/hit_indicators/")
        || norm.starts_with("sounds/music/")
        || norm.starts_with("sounds/world/")
        || norm.starts_with("sounds/gameplay/")
        || norm.starts_with("sounds/physics/")
        || norm.starts_with("sounds/environmental_hazard/")
        || norm.starts_with("sounds/weapons/shared/")
        || norm.starts_with("sounds/player/footsteps/shared/")
        || norm.starts_with("sounds/player/movement/generic/")
        || norm.starts_with("sounds/player/melee/shared/")
        || norm.starts_with("sounds/vo/announcer/")
        || norm.starts_with("sounds/vo/shopkeeper/")
        || norm.starts_with("sounds/vo/newscaster/")
        || norm.starts_with("models/architecture/")
        || norm.starts_with("models/foliage/")
        || norm.starts_with("models/npc/")
        || norm.starts_with("models/npc_units/")
        || norm.starts_with("models/props/")
        || norm.starts_with("models/test/")
        || norm.starts_with("particles/upgrades/")
        || norm.starts_with("particles/items/")
        || norm.starts_with("particles/npc/")
        || norm.starts_with("particles/environment/")
        || norm.starts_with("particles/gameplay/")
        || norm.starts_with("particles/ui/")
}
