//! Transitive per-hero Deadlock mod remapper with tiered rotating virtual VPK slots.
//!
//! Takes any existing Deadlock `.vpk` mod (model+texture hybrid like `swedish-calico`,
//! pure texture recolor, material swap, or multi-hero raw SFX pack like `ed-edd-n-eddy-sfx`)
//! and produces self-contained, rewritten bytes targeting a Synclock rotating hero slot
//! generation (`models/synclock/<hero>/r<gen>/...`, `sounds/synclock/<hero>/r<gen>/...`)
//! without needing `resourcecompiler.exe`.

use std::collections::{BTreeMap, HashMap};

use crate::vpk::{VpkArchive, normalize_path};
use crate::vrf::VrfResource;
use crate::{Error, Result};

/// Tiered slot sizes & counts per hero generation (single source of truth shared with `synclock-vfs`).
pub const NUM_VO_ROTATING_GENS: u8 = 2;

pub const SLOT_MAT_SIZE: u32 = 64 * 1024; // 64 KiB
pub const SLOT_MAT_COUNT: usize = 16;

pub const SLOT_TEX_SM_SIZE: u32 = 2 * 1024 * 1024; // 2 MiB
pub const SLOT_TEX_SM_COUNT: usize = 16;

pub const SLOT_TEX_LG_SIZE: u32 = 8 * 1024 * 1024; // 8 MiB
pub const SLOT_TEX_LG_COUNT: usize = 12;

pub const SLOT_TEX_XL_SIZE: u32 = 16 * 1024 * 1024; // 16 MiB
pub const SLOT_TEX_XL_COUNT: usize = 2;

pub const SLOT_SFX_SM_SIZE: u32 = 512 * 1024; // 512 KiB
pub const SLOT_SFX_SM_COUNT: usize = 112;

pub const SLOT_SFX_LG_SIZE: u32 = 8 * 1024 * 1024; // 8 MiB
pub const SLOT_SFX_LG_COUNT: usize = 16;

pub const SLOT_VO_SM_SIZE: u32 = 128 * 1024; // 128 KiB
pub const SLOT_VO_SM_COUNT: usize = 560;

pub const SLOT_VO_LG_SIZE: u32 = 512 * 1024; // 512 KiB
pub const SLOT_VO_LG_COUNT: usize = 16;

pub const SLOT_ROOT_MODEL_MIN_SIZE: u32 = 36 * 1024 * 1024; // 36 MiB
pub const SLOT_ROOT_SE_SIZE: u32 = 256 * 1024; // 256 KiB
pub const SLOT_ROOT_VO_SE_SIZE: u32 = 512 * 1024; // 512 KiB

#[derive(Debug, Clone)]
pub struct HeroRootPaths {
    /// Canonical slug used in `models/synclock/<slug>/r<gen>/...` and `sounds/synclock/<slug>/r<gen>/...`.
    pub slug: String,
    /// Root hero model compiled VPK path (e.g. `models/heroes_staging/nano/nano_v2/nano.vmdl_c`).
    pub model_vmdl_c: Option<String>,
    /// Root hero ability/weapon soundevent path (e.g. `soundevents/hero/abrams.vsndevts_c`).
    pub hero_soundevents_c: Option<String>,
    /// Root hero VO soundevent path (e.g. `soundevents/vo/generated_vo_hero_atlas.vsndevts_c`).
    pub vo_soundevents_c: Option<String>,
}

/// Enumerates all pre-declared generic rotating slot paths `(compiled_path_c, entry_length)`
/// for a single hero slug and generation `gen_idx`.
pub fn hero_generation_slots(slug: &str, gen_idx: u8) -> Vec<(String, u32)> {
    let vo_count = if gen_idx < NUM_VO_ROTATING_GENS {
        SLOT_VO_SM_COUNT + SLOT_VO_LG_COUNT
    } else {
        0
    };
    let mut out = Vec::with_capacity(
        SLOT_MAT_COUNT
            + SLOT_TEX_SM_COUNT
            + SLOT_TEX_LG_COUNT
            + SLOT_TEX_XL_COUNT
            + SLOT_SFX_SM_COUNT
            + SLOT_SFX_LG_COUNT
            + vo_count,
    );
    for i in 0..SLOT_MAT_COUNT {
        out.push((
            format!("models/synclock/{slug}/r{gen_idx}/mat_{i:02}.vmat_c"),
            SLOT_MAT_SIZE,
        ));
    }
    for i in 0..SLOT_TEX_SM_COUNT {
        out.push((
            format!("models/synclock/{slug}/r{gen_idx}/tex_sm_{i:02}.vtex_c"),
            SLOT_TEX_SM_SIZE,
        ));
    }
    for i in 0..SLOT_TEX_LG_COUNT {
        out.push((
            format!("models/synclock/{slug}/r{gen_idx}/tex_lg_{i:02}.vtex_c"),
            SLOT_TEX_LG_SIZE,
        ));
    }
    for i in 0..SLOT_TEX_XL_COUNT {
        out.push((
            format!("models/synclock/{slug}/r{gen_idx}/tex_xl_{i:02}.vtex_c"),
            SLOT_TEX_XL_SIZE,
        ));
    }
    for i in 0..SLOT_SFX_SM_COUNT {
        out.push((
            format!("sounds/synclock/{slug}/r{gen_idx}/sfx_sm_{i:03}.vsnd_c"),
            SLOT_SFX_SM_SIZE,
        ));
    }
    for i in 0..SLOT_SFX_LG_COUNT {
        out.push((
            format!("sounds/synclock/{slug}/r{gen_idx}/sfx_lg_{i:02}.vsnd_c"),
            SLOT_SFX_LG_SIZE,
        ));
    }
    if gen_idx < NUM_VO_ROTATING_GENS {
        for i in 0..SLOT_VO_SM_COUNT {
            out.push((
                format!("sounds/synclock/{slug}/r{gen_idx}/vo_sm_{i:03}.vsnd_c"),
                SLOT_VO_SM_SIZE,
            ));
        }
        for i in 0..SLOT_VO_LG_COUNT {
            out.push((
                format!("sounds/synclock/{slug}/r{gen_idx}/vo_lg_{i:02}.vsnd_c"),
                SLOT_VO_LG_SIZE,
            ));
        }
    }
    out
}

/// Output of remapping a single hero's assets into a rotating slot generation `r<gen>`.
#[derive(Debug, Clone)]
pub struct RemappedHeroBundle {
    /// Virtual VPK path (compiled `_c`) -> exact file bytes (before trailing zero-padding).
    pub files: BTreeMap<String, Vec<u8>>,
    pub model_remapped: bool,
    pub materials_slotted: usize,
    pub textures_slotted: usize,
    pub sounds_slotted: usize,
}

/// Remaps a mod VPK for one hero into Synclock rotating slot generation `gen_idx` (`0..8`),
/// using `stock` (`citadel/pak01_dir.vpk`) to supply unmodified parent files (e.g. stock
/// `.vmat_c` for hybrid model+texture mods or stock `.vsndevts_c` for raw `.vsnd_c` packs).
pub fn remap_hero_mod(
    stock: &VpkArchive,
    mod_vpk: &VpkArchive,
    hero: &HeroRootPaths,
    gen_idx: u8,
) -> Result<RemappedHeroBundle> {
    let mut bundle = RemappedHeroBundle {
        files: BTreeMap::new(),
        model_remapped: false,
        materials_slotted: 0,
        textures_slotted: 0,
        sounds_slotted: 0,
    };

    if let Some(model_path_c) = &hero.model_vmdl_c {
        remap_hero_model_tree(stock, mod_vpk, &hero.slug, model_path_c, gen_idx, &mut bundle)?;
    }

    if let Some(se_path_c) = &hero.hero_soundevents_c {
        remap_hero_soundevents(
            stock,
            mod_vpk,
            &hero.slug,
            se_path_c,
            gen_idx,
            false,
            &mut bundle,
        )?;
    }

    if let Some(vo_path_c) = &hero.vo_soundevents_c {
        remap_hero_soundevents(
            stock,
            mod_vpk,
            &hero.slug,
            vo_path_c,
            gen_idx,
            true,
            &mut bundle,
        )?;
    }

    Ok(bundle)
}

fn allocate_tex_slot(
    slug: &str,
    gen_idx: u8,
    size: usize,
    next_sm: &mut usize,
    next_lg: &mut usize,
    next_xl: &mut usize,
) -> Result<String> {
    if size <= SLOT_TEX_SM_SIZE as usize && *next_sm < SLOT_TEX_SM_COUNT {
        let s = format!("models/synclock/{slug}/r{gen_idx}/tex_sm_{:02}.vtex", *next_sm);
        *next_sm += 1;
        return Ok(s);
    }
    if size <= SLOT_TEX_LG_SIZE as usize && *next_lg < SLOT_TEX_LG_COUNT {
        let s = format!("models/synclock/{slug}/r{gen_idx}/tex_lg_{:02}.vtex", *next_lg);
        *next_lg += 1;
        return Ok(s);
    }
    if size <= SLOT_TEX_XL_SIZE as usize && *next_xl < SLOT_TEX_XL_COUNT {
        let s = format!("models/synclock/{slug}/r{gen_idx}/tex_xl_{:02}.vtex", *next_xl);
        *next_xl += 1;
        return Ok(s);
    }
    Err(Error::InvalidVpk(format!(
        "texture size {size} bytes exceeds remaining virtual texture slots for hero '{slug}'"
    )))
}

fn allocate_sfx_slot(
    slug: &str,
    gen_idx: u8,
    size: usize,
    is_vo: bool,
    next_sm: &mut usize,
    next_lg: &mut usize,
) -> Option<String> {
    if is_vo {
        let eff_gen = gen_idx % NUM_VO_ROTATING_GENS;
        if size <= SLOT_VO_SM_SIZE as usize && *next_sm < SLOT_VO_SM_COUNT {
            let s = format!("sounds/synclock/{slug}/r{eff_gen}/vo_sm_{:03}.vsnd", *next_sm);
            *next_sm += 1;
            return Some(s);
        }
        if size <= SLOT_VO_LG_SIZE as usize && *next_lg < SLOT_VO_LG_COUNT {
            let s = format!("sounds/synclock/{slug}/r{eff_gen}/vo_lg_{:02}.vsnd", *next_lg);
            *next_lg += 1;
            return Some(s);
        }
        return None;
    }
    if size <= SLOT_SFX_SM_SIZE as usize && *next_sm < SLOT_SFX_SM_COUNT {
        let s = format!("sounds/synclock/{slug}/r{gen_idx}/sfx_sm_{:03}.vsnd", *next_sm);
        *next_sm += 1;
        return Some(s);
    }
    if size <= SLOT_SFX_LG_SIZE as usize && *next_lg < SLOT_SFX_LG_COUNT {
        let s = format!("sounds/synclock/{slug}/r{gen_idx}/sfx_lg_{:02}.vsnd", *next_lg);
        *next_lg += 1;
        return Some(s);
    }
    None
}

fn remap_hero_model_tree(
    stock: &VpkArchive,
    mod_vpk: &VpkArchive,
    slug: &str,
    model_path_c: &str,
    gen_idx: u8,
    bundle: &mut RemappedHeroBundle,
) -> Result<()> {
    let model_norm_c = normalize_path(model_path_c);
    let mod_has_model = mod_vpk.contains(&model_norm_c);

    let model_raw = if mod_has_model {
        mod_vpk.read_entry(&model_norm_c)?
    } else if stock.contains(&model_norm_c) {
        stock.read_entry(&model_norm_c)?
    } else {
        return Err(Error::EntryNotFound(model_norm_c));
    };

    let mut model_vrf = VrfResource::parse(&model_raw)?;
    let model_refs = model_vrf.rerl_entries()?;

    let mut tex_slots: HashMap<String, String> = HashMap::new();
    let mut mat_slots: HashMap<String, String> = HashMap::new();
    let mut next_tex_sm = 0usize;
    let mut next_tex_lg = 0usize;
    let mut next_tex_xl = 0usize;
    let mut next_mat = 0usize;

    for r in &model_refs {
        let mat_logical = normalize_path(&r.path);
        if !mat_logical.ends_with(".vmat") || mat_slots.contains_key(&mat_logical) {
            continue;
        }
        let mat_c = format!("{mat_logical}_c");
        let mod_has_mat = mod_vpk.contains(&mat_c);
        let mat_raw = if mod_has_mat {
            mod_vpk.read_entry(&mat_c)?
        } else if stock.contains(&mat_c) {
            stock.read_entry(&mat_c)?
        } else {
            continue;
        };

        let mut mat_vrf = VrfResource::parse(&mat_raw)?;
        let mat_refs = mat_vrf.rerl_entries()?;

        let mut this_mat_tex_map: HashMap<String, String> = HashMap::new();
        for tr in &mat_refs {
            let tex_logical = normalize_path(&tr.path);
            if !tex_logical.ends_with(".vtex") {
                continue;
            }
            let tex_c = format!("{tex_logical}_c");
            if !mod_vpk.contains(&tex_c) {
                continue;
            }
            let slot_logical = if let Some(existing) = tex_slots.get(&tex_logical) {
                existing.clone()
            } else {
                let tex_bytes = mod_vpk.read_entry(&tex_c)?;
                let s = allocate_tex_slot(
                    slug,
                    gen_idx,
                    tex_bytes.len(),
                    &mut next_tex_sm,
                    &mut next_tex_lg,
                    &mut next_tex_xl,
                )?;
                bundle.files.insert(format!("{s}_c"), tex_bytes);
                tex_slots.insert(tex_logical.clone(), s.clone());
                s
            };
            this_mat_tex_map.insert(tex_logical, slot_logical);
        }

        if mod_has_mat || !this_mat_tex_map.is_empty() {
            if next_mat >= SLOT_MAT_COUNT {
                return Err(Error::InvalidVpk(format!(
                    "material count exceeds {SLOT_MAT_COUNT} virtual slots for hero '{slug}'"
                )));
            }
            if !this_mat_tex_map.is_empty() {
                mat_vrf.rewrite_resource_paths(&this_mat_tex_map)?;
            }
            let mat_slot_logical =
                format!("models/synclock/{slug}/r{gen_idx}/mat_{next_mat:02}.vmat");
            next_mat += 1;
            let mat_bytes = mat_vrf.serialize()?;
            if mat_bytes.len() > SLOT_MAT_SIZE as usize {
                return Err(Error::InvalidVpk(format!(
                    "material {mat_c} ({} bytes) exceeds {SLOT_MAT_SIZE}-byte slot",
                    mat_bytes.len()
                )));
            }
            bundle.files.insert(format!("{mat_slot_logical}_c"), mat_bytes);
            mat_slots.insert(mat_logical, mat_slot_logical);
        }
    }

    if mod_has_model || !mat_slots.is_empty() {
        if !mat_slots.is_empty() {
            model_vrf.rewrite_resource_paths(&mat_slots)?;
        }
        let final_model = model_vrf.serialize()?;
        bundle.files.insert(model_norm_c, final_model);
        bundle.model_remapped = true;
        bundle.materials_slotted = next_mat;
        bundle.textures_slotted = next_tex_sm + next_tex_lg + next_tex_xl;
    }

    Ok(())
}

fn remap_hero_soundevents(
    stock: &VpkArchive,
    mod_vpk: &VpkArchive,
    slug: &str,
    se_path_c: &str,
    gen_idx: u8,
    is_vo: bool,
    bundle: &mut RemappedHeroBundle,
) -> Result<()> {
    let se_norm_c = normalize_path(se_path_c);
    let mod_has_se = mod_vpk.contains(&se_norm_c);

    let se_raw = if mod_has_se {
        mod_vpk.read_entry(&se_norm_c)?
    } else if stock.contains(&se_norm_c) {
        stock.read_entry(&se_norm_c)?
    } else {
        return Ok(());
    };

    let mut se_vrf = VrfResource::parse(&se_raw)?;
    let data_strings = se_vrf.kv3_strings_in(b"DATA")?;

    let mut sound_map: HashMap<String, String> = HashMap::new();
    let mut next_sm = 0usize;
    let mut next_lg = 0usize;

    for s in data_strings {
        let norm = normalize_path(&s);
        if !norm.ends_with(".vsnd") || sound_map.contains_key(&norm) {
            continue;
        }
        let vsnd_c = format!("{norm}_c");
        if !mod_vpk.contains(&vsnd_c) {
            continue;
        }
        let vsnd_bytes = mod_vpk.read_entry(&vsnd_c)?;
        let Some(slot_logical) = allocate_sfx_slot(
            slug,
            gen_idx,
            vsnd_bytes.len(),
            is_vo,
            &mut next_sm,
            &mut next_lg,
        ) else {
            continue;
        };
        bundle.files.insert(format!("{slot_logical}_c"), vsnd_bytes);
        sound_map.insert(norm, slot_logical);
    }

    if mod_has_se || !sound_map.is_empty() {
        if !sound_map.is_empty() {
            se_vrf.rewrite_resource_paths(&sound_map)?;
        }
        let final_se = se_vrf.serialize()?;
        bundle.files.insert(se_norm_c, final_se);
        bundle.sounds_slotted += next_sm + next_lg;
    }

    Ok(())
}
