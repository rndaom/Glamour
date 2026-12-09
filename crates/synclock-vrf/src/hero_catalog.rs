//! Dynamic Deadlock hero catalog parsed directly from stock `scripts/heroes.vdata_c`.
//!
//! Avoids hardcoding hero names, IDs, or model/soundevent paths so Synclock survives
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
    /// Canonical Synclock slug without `hero_` prefix, e.g. `"atlas"`, `"nano"`.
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

        let localized_names = stock
            .dir_path
            .parent()
            .map(load_localized_hero_names)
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
            let hero_soundevents_c = node
                .get("m_hGameSoundEventScript")
                .and_then(Kv3Node::as_str)
                .map(|s| ensure_compiled_suffix(&normalize_path(s)))
                .filter(|p| stock.contains(p));
            let vo_soundevents_c = node
                .get("m_hGeneratedVOEventScript")
                .and_then(Kv3Node::as_str)
                .map(|s| ensure_compiled_suffix(&normalize_path(s)))
                .filter(|p| stock.contains(p));

            if model_vmdl_c.is_none() && hero_soundevents_c.is_none() {
                continue;
            }

            let slug = key.trim_start_matches("hero_").to_ascii_lowercase();
            let mut prefixes = BTreeSet::new();
            let mut register_asset = |path_c: &str, slug_name: &str| {
                if is_shared_global_asset(path_c) {
                    return;
                }
                asset_owners
                    .entry(path_c.to_string())
                    .or_default()
                    .insert(slug_name.to_string());
            };

            // Walk root model -> materials -> textures
            if let Some(m_path) = &model_vmdl_c {
                register_asset(m_path, &slug);
                if let Some(hero_dir) = hero_root_dir(m_path) {
                    prefixes.insert(hero_dir);
                }
                if let Ok(m_raw) = stock.read_entry(m_path)
                    && let Ok(m_vrf) = VrfResource::parse(&m_raw)
                    && let Ok(m_refs) = m_vrf.rerl_entries()
                {
                    for r in m_refs {
                        let mat_c = ensure_compiled_suffix(&normalize_path(&r.path));
                        if !mat_c.ends_with(".vmat_c") {
                            continue;
                        }
                        register_asset(&mat_c, &slug);
                        if let Ok(mat_raw) = stock.read_entry(&mat_c)
                            && let Ok(mat_vrf) = VrfResource::parse(&mat_raw)
                            && let Ok(mat_refs) = mat_vrf.rerl_entries()
                        {
                            for tr in mat_refs {
                                let tex_c = ensure_compiled_suffix(&normalize_path(&tr.path));
                                if tex_c.ends_with(".vtex_c") {
                                    register_asset(&tex_c, &slug);
                                }
                            }
                        }
                    }
                }
            }

            // Walk hero soundevents -> `.vsnd_c`
            for se_path in [&hero_soundevents_c, &vo_soundevents_c].into_iter().flatten() {
                register_asset(se_path, &slug);
                if let Ok(se_raw) = stock.read_entry(se_path)
                    && let Ok(se_vrf) = VrfResource::parse(&se_raw)
                    && let Ok(strings) = se_vrf.kv3_strings_in(b"DATA")
                {
                    for s in strings {
                        let norm = normalize_path(&s);
                        if norm.ends_with(".vsnd") {
                            let vsnd_c = format!("{norm}_c");
                            register_asset(&vsnd_c, &slug);
                        }
                    }
                }
            }

            // Add canonical alias prefixes for ability/weapon/vo/particle folders.
            let mut aliases = BTreeSet::new();
            aliases.insert(slug.clone());
            if let Some(se_path) = &hero_soundevents_c
                && let Some(stem) = se_path
                    .strip_prefix("soundevents/hero/")
                    .and_then(|s| s.strip_suffix(".vsndevts_c"))
            {
                aliases.insert(stem.to_string());
            }
            if let Some(m_path) = &model_vmdl_c {
                let parts: Vec<&str> = m_path.split('/').collect();
                if parts.len() >= 3 && (parts[1] == "heroes_wip" || parts[1] == "heroes_staging") {
                    aliases.insert(parts[2].to_string());
                }
            }
            for alias in aliases {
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
                dir_prefixes: prefixes.into_iter().collect(),
            };
            by_id.insert(hero_id, slug.clone());
            heroes.insert(slug, info);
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

fn load_localized_hero_names(citadel_dir: &std::path::Path) -> HashMap<String, String> {
    let mut names = HashMap::new();
    let candidates = [
        citadel_dir.join("resource/localization/citadel_gc_hero_names/citadel_gc_hero_names_english.txt"),
        citadel_dir.join("resource/localization/citadel_heroes/citadel_heroes_english.txt"),
    ];
    for path in candidates {
        let Ok(raw) = std::fs::read_to_string(&path) else {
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
            let key_clean = key.strip_suffix(":n").unwrap_or(key);
            let Some(slug) = key_clean.strip_prefix("hero_") else {
                continue;
            };
            // Skip secondary localization tokens like hero_atlas_search, hero_atlas_lore, hero_atlas_sort.
            if slug.is_empty() || slug.contains('_') {
                continue;
            }
            names
                .entry(slug.to_ascii_lowercase())
                .or_insert_with(|| value.to_string());
        }
    }
    names
}

fn parse_kv_pair(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix('"')?;
    let k_end = rest.find('"')?;
    let key = &rest[..k_end];
    let after_key = rest[k_end + 1..].trim_start();
    let val_rest = after_key.strip_prefix('"')?;
    let v_end = val_rest.find('"')?;
    let val = &val_rest[..v_end];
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
        let stripped = norm
            .strip_prefix("s2r://")
            .or_else(|| norm.strip_prefix("file://{images}/").map(|_| ""))
            .unwrap_or(&norm);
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
    if parts.len() >= 4 && (parts[1] == "heroes_wip" || parts[1] == "heroes_staging") {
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
        || norm.starts_with("soundstacks/")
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
        || norm.starts_with("materials/overlays/")
        || norm.starts_with("materials/signage/")
        || norm.starts_with("materials/simple/")
        || norm.starts_with("materials/stone/")
        || norm.starts_with("materials/tile/")
        || norm.starts_with("materials/ui/")
        || norm.starts_with("materials/window/")
        || norm.starts_with("materials/wood/")
        || norm.starts_with("materials/particle/shield/")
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
        || norm.starts_with("models/props")
        || norm.starts_with("models/test/")
        || norm.starts_with("particles/upgrades/")
        || norm.starts_with("particles/items/")
        || norm.starts_with("particles/npc/")
}
