//! Transitive per-hero Deadlock mod remapper with tiered rotating virtual VPK slots.
//!
//! Takes any existing Deadlock `.vpk` mod (model+texture hybrid like `swedish-calico`,
//! pure texture recolor, material swap, or multi-hero raw SFX pack like `ed-edd-n-eddy-sfx`)
//! and produces self-contained, rewritten bytes targeting a Glamour rotating hero slot
//! generation (`models/glamour/<hero>/r<gen>/...`, `sounds/glamour/<hero>/r<gen>/...`)
//! without needing `resourcecompiler.exe`.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::vpk::{VpkArchive, normalize_path};
use crate::vrf::VrfResource;
use crate::{Error, Result};

/// Tiered slot sizes & counts per hero generation (single source of truth shared with `glamour-vfs`).
///
/// Total virtual chunk footprint per hero across 4 SFX gens + 2 visual gens + 2 VO gens:
/// - Root model (~36 MiB) + Root VO SE (1 MiB)
/// - Visuals (`r0..r1`): 2 × (2×6M + 24×64K + 20×2M + 10×8M + 8×24M) = 651 MiB (handles external `.vmesh_c` + 4K BC7 PBR sets)
/// - Ability/weapon SFX (`r0..r3`): 4 × (320×1M + 32×8M) = 2,304 MiB, including secondary tracks
/// - Hero VO (`r0..r1`): 2 × (2048×512K + 192×1M) = 2,432 MiB, including long PCM lines
///
/// The VFS splits the virtual layout across archives to keep offsets below `i32::MAX`.
pub const NUM_MODEL_ROTATING_GENS: u8 = 2;
pub const NUM_SFX_ROTATING_GENS: u8 = 4;
pub const NUM_VO_ROTATING_GENS: u8 = 2;

pub const SLOT_MESH_SIZE: u32 = 6 * 1024 * 1024; // 6 MiB
pub const SLOT_MESH_COUNT: usize = 2;

pub const SLOT_MAT_SIZE: u32 = 64 * 1024; // 64 KiB
pub const SLOT_MAT_COUNT: usize = 24;

pub const SLOT_TEX_SM_SIZE: u32 = 2 * 1024 * 1024; // 2 MiB
pub const SLOT_TEX_SM_COUNT: usize = 20;

pub const SLOT_TEX_LG_SIZE: u32 = 8 * 1024 * 1024; // 8 MiB
pub const SLOT_TEX_LG_COUNT: usize = 10;

pub const SLOT_TEX_XL_SIZE: u32 = 24 * 1024 * 1024; // 24 MiB (fits 4096x4096 BC7 + 11 mips = 21.34 MiB)
pub const SLOT_TEX_XL_COUNT: usize = 8;

pub const SLOT_SFX_SM_SIZE: u32 = 1024 * 1024; // 1 MiB
pub const SLOT_SFX_SM_COUNT: usize = 320;

pub const SLOT_SFX_LG_SIZE: u32 = 8 * 1024 * 1024; // 8 MiB
pub const SLOT_SFX_LG_COUNT: usize = 32;

pub const SLOT_VO_SM_SIZE: u32 = 512 * 1024; // 512 KiB
pub const SLOT_VO_SM_COUNT: usize = 2048;

pub const SLOT_VO_LG_SIZE: u32 = 1024 * 1024; // 1 MiB
pub const SLOT_VO_LG_COUNT: usize = 192;

pub const SLOT_ROOT_MODEL_MIN_SIZE: u32 = 36 * 1024 * 1024; // 36 MiB
pub const SLOT_ROOT_SE_SIZE: u32 = 256 * 1024; // 256 KiB
pub const SLOT_ROOT_VO_SE_SIZE: u32 = 1024 * 1024; // 1 MiB

#[derive(Debug, Clone)]
pub struct HeroRootPaths {
    /// Canonical slug used in `models/glamour/<slug>/r<gen>/...` and `sounds/glamour/<slug>/r<gen>/...`.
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
    let vis_count = if gen_idx < NUM_MODEL_ROTATING_GENS {
        SLOT_MESH_COUNT
            + SLOT_MAT_COUNT
            + SLOT_TEX_SM_COUNT
            + SLOT_TEX_LG_COUNT
            + SLOT_TEX_XL_COUNT
    } else {
        0
    };
    let vo_count = if gen_idx < NUM_VO_ROTATING_GENS {
        SLOT_VO_SM_COUNT + SLOT_VO_LG_COUNT
    } else {
        0
    };
    let mut out = Vec::with_capacity(vis_count + SLOT_SFX_SM_COUNT + SLOT_SFX_LG_COUNT + vo_count);
    if gen_idx < NUM_MODEL_ROTATING_GENS {
        for i in 0..SLOT_MAT_COUNT {
            out.push((
                format!("models/glamour/{slug}/r{gen_idx}/mat_{i:02}.vmat_c"),
                SLOT_MAT_SIZE,
            ));
        }
        for i in 0..SLOT_TEX_SM_COUNT {
            out.push((
                format!("models/glamour/{slug}/r{gen_idx}/tex_sm_{i:02}.vtex_c"),
                SLOT_TEX_SM_SIZE,
            ));
        }
        for i in 0..SLOT_TEX_LG_COUNT {
            out.push((
                format!("models/glamour/{slug}/r{gen_idx}/tex_lg_{i:02}.vtex_c"),
                SLOT_TEX_LG_SIZE,
            ));
        }
        for i in 0..SLOT_TEX_XL_COUNT {
            out.push((
                format!("models/glamour/{slug}/r{gen_idx}/tex_xl_{i:02}.vtex_c"),
                SLOT_TEX_XL_SIZE,
            ));
        }
        for i in 0..SLOT_MESH_COUNT {
            out.push((
                format!("models/glamour/{slug}/r{gen_idx}/mesh_{i:02}.vmesh_c"),
                SLOT_MESH_SIZE,
            ));
        }
    }
    if gen_idx < NUM_SFX_ROTATING_GENS {
        for i in 0..SLOT_SFX_SM_COUNT {
            out.push((
                format!("sounds/glamour/{slug}/r{gen_idx}/sfx_sm_{i:03}.vsnd_c"),
                SLOT_SFX_SM_SIZE,
            ));
        }
        for i in 0..SLOT_SFX_LG_COUNT {
            out.push((
                format!("sounds/glamour/{slug}/r{gen_idx}/sfx_lg_{i:02}.vsnd_c"),
                SLOT_SFX_LG_SIZE,
            ));
        }
    }
    if gen_idx < NUM_VO_ROTATING_GENS {
        for i in 0..SLOT_VO_SM_COUNT {
            out.push((
                format!("sounds/glamour/{slug}/r{gen_idx}/vo_sm_{i:03}.vsnd_c"),
                SLOT_VO_SM_SIZE,
            ));
        }
        for i in 0..SLOT_VO_LG_COUNT {
            out.push((
                format!("sounds/glamour/{slug}/r{gen_idx}/vo_lg_{i:02}.vsnd_c"),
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
    /// Compiled virtual VO slot path (e.g. `sounds/glamour/<slug>/r0/vo_sm_000.vsnd_c`) ->
    /// stock VPK compiled `.vsnd_c` path, so `VirtualVpkBank` can fall back to vanilla stock
    /// audio instead of zero-filled bytes if a VO mod is unloaded mid-match after Deadlock
    /// already cached `generated_vo_hero_<slug>.vsndevts_c`.
    pub slot_stock_fallbacks: BTreeMap<String, String>,
    pub model_remapped: bool,
    pub dropped_visuals: Vec<String>,
    pub meshes_slotted: usize,
    pub materials_slotted: usize,
    pub textures_slotted: usize,
    pub sounds_slotted: usize,
    /// Sound cue paths dropped because all tiered SFX/VO slots were full or exceeded slot capacity.
    pub dropped_sounds: Vec<String>,
}

/// Remaps a mod VPK for one hero into Glamour rotating slot generation `gen_idx`,
/// using `stock` (`citadel/pak01_dir.vpk`) to supply unmodified parent files (e.g. stock
/// `.vmat_c` for hybrid model+texture mods or stock `.vsndevts_c` for raw `.vsnd_c` packs).
pub fn remap_hero_mod(
    stock: &VpkArchive,
    mod_vpk: &VpkArchive,
    hero: &HeroRootPaths,
    gen_idx: u8,
) -> Result<RemappedHeroBundle> {
    remap_with_catalog(stock, mod_vpk, hero, gen_idx, None)
}

pub fn remap_with_catalog(
    stock: &VpkArchive,
    mod_vpk: &VpkArchive,
    hero: &HeroRootPaths,
    gen_idx: u8,
    catalog: Option<&crate::hero_catalog::HeroCatalog>,
) -> Result<RemappedHeroBundle> {
    let mut bundle = RemappedHeroBundle {
        files: BTreeMap::new(),
        slot_stock_fallbacks: BTreeMap::new(),
        model_remapped: false,
        dropped_visuals: Vec::new(),
        meshes_slotted: 0,
        materials_slotted: 0,
        textures_slotted: 0,
        sounds_slotted: 0,
        dropped_sounds: Vec::new(),
    };

    if let Some(model_path_c) = &hero.model_vmdl_c {
        remap_hero_model_tree(stock, mod_vpk, &hero.slug, model_path_c, gen_idx, &mut bundle)?;
    }

    if hero.model_vmdl_c.is_some() && mod_vpk.entries.keys().any(|p| accessory_path(p)) {
        let owned = if catalog.is_none() {
            crate::hero_catalog::HeroCatalog::from_stock_vpk(stock).ok()
        } else {
            None
        };
        let paths = accessory_roots(stock, &hero.slug, catalog.or(owned.as_ref()));
        remap_accessories(stock, mod_vpk, &hero.slug, &paths, gen_idx, &mut bundle)?;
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

/// Maximum zero padding inserted before streaming data by `align_vrf_file_size_256` (<= 255 bytes).
pub const VRF_ALIGN_HEADROOM: usize = 256;

fn allocate_tex_slot(
    slug: &str,
    gen_idx: u8,
    size: usize,
    next_sm: &mut usize,
    next_lg: &mut usize,
    next_xl: &mut usize,
) -> Result<String> {
    let padded_size = size.saturating_add(VRF_ALIGN_HEADROOM);
    if padded_size <= SLOT_TEX_SM_SIZE as usize && *next_sm < SLOT_TEX_SM_COUNT {
        let s = format!("models/glamour/{slug}/r{gen_idx}/tex_sm_{:02}.vtex", *next_sm);
        *next_sm += 1;
        return Ok(s);
    }
    if padded_size <= SLOT_TEX_LG_SIZE as usize && *next_lg < SLOT_TEX_LG_COUNT {
        let s = format!("models/glamour/{slug}/r{gen_idx}/tex_lg_{:02}.vtex", *next_lg);
        *next_lg += 1;
        return Ok(s);
    }
    if padded_size <= SLOT_TEX_XL_SIZE as usize && *next_xl < SLOT_TEX_XL_COUNT {
        let s = format!("models/glamour/{slug}/r{gen_idx}/tex_xl_{:02}.vtex", *next_xl);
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
    let padded_size = size.saturating_add(VRF_ALIGN_HEADROOM);
    if is_vo {
        let eff_gen = gen_idx % NUM_VO_ROTATING_GENS;
        if padded_size <= SLOT_VO_SM_SIZE as usize && *next_sm < SLOT_VO_SM_COUNT {
            let s = format!("sounds/glamour/{slug}/r{eff_gen}/vo_sm_{:03}.vsnd", *next_sm);
            *next_sm += 1;
            return Some(s);
        }
        if padded_size <= SLOT_VO_LG_SIZE as usize && *next_lg < SLOT_VO_LG_COUNT {
            let s = format!("sounds/glamour/{slug}/r{eff_gen}/vo_lg_{:02}.vsnd", *next_lg);
            *next_lg += 1;
            return Some(s);
        }
        return None;
    }
    let eff_gen = gen_idx % NUM_SFX_ROTATING_GENS;
    if padded_size <= SLOT_SFX_SM_SIZE as usize && *next_sm < SLOT_SFX_SM_COUNT {
        let s = format!("sounds/glamour/{slug}/r{eff_gen}/sfx_sm_{:03}.vsnd", *next_sm);
        *next_sm += 1;
        return Some(s);
    }
    if padded_size <= SLOT_SFX_LG_SIZE as usize && *next_lg < SLOT_SFX_LG_COUNT {
        let s = format!("sounds/glamour/{slug}/r{eff_gen}/sfx_lg_{:02}.vsnd", *next_lg);
        *next_lg += 1;
        return Some(s);
    }
    None
}

struct PendingMaterial {
    mat_c: String,
    mat_slot_logical: String,
    mat_vrf: VrfResource,
    mod_tex_logicals: Vec<String>,
}

struct VisualSlotAlloc<'a> {
    slug: &'a str,
    eff_gen: u8,
    tex_slots: HashMap<String, String>,
    pending_texs: BTreeMap<String, Vec<u8>>,
    pending_mats: Vec<PendingMaterial>,
    mat_slots: HashMap<String, String>,
    mesh_slots: HashMap<String, String>,
    visited_meshes: HashSet<String>,
    next_tex_sm: usize,
    next_tex_lg: usize,
    next_tex_xl: usize,
    next_mat: usize,
    next_mesh: usize,
}

impl<'a> VisualSlotAlloc<'a> {
    fn remap_material(
        &mut self,
        stock: &VpkArchive,
        mod_vpk: &VpkArchive,
        mat_logical: &str,
        _bundle: &mut RemappedHeroBundle,
    ) -> Result<Option<String>> {
        if let Some(existing) = self.mat_slots.get(mat_logical) {
            return Ok(Some(existing.clone()));
        }
        let mat_c = format!("{mat_logical}_c");
        let mod_has_mat = mod_vpk.contains(&mat_c);
        let mat_raw = if mod_has_mat {
            mod_vpk.read_entry(&mat_c)?
        } else if stock.contains(&mat_c) {
            stock.read_entry(&mat_c)?
        } else {
            return Ok(None);
        };

        let mat_vrf = VrfResource::parse(&mat_raw)?;
        let mat_refs = mat_vrf.rerl_entries()?;

        let mut mod_tex_logicals: Vec<String> = Vec::new();
        for tr in &mat_refs {
            let raw_norm = normalize_path(&tr.path);
            let tex_logical = raw_norm.strip_suffix("_c").unwrap_or(&raw_norm).to_string();
            if !tex_logical.ends_with(".vtex") {
                continue;
            }
            let tex_c = format!("{tex_logical}_c");
            if !mod_vpk.contains(&tex_c) {
                continue;
            }
            if !self.pending_texs.contains_key(&tex_logical) {
                let tex_bytes = mod_vpk.read_entry(&tex_c)?;
                self.pending_texs.insert(tex_logical.clone(), tex_bytes);
            }
            if !mod_tex_logicals.contains(&tex_logical) {
                mod_tex_logicals.push(tex_logical);
            }
        }

        if mod_has_mat || !mod_tex_logicals.is_empty() {
            if self.next_mat >= SLOT_MAT_COUNT {
                return Err(Error::InvalidVpk(format!(
                    "material count exceeds {SLOT_MAT_COUNT} virtual slots for hero '{}'",
                    self.slug
                )));
            }
            let mat_slot_logical = format!(
                "models/glamour/{}/r{}/mat_{:02}.vmat",
                self.slug, self.eff_gen, self.next_mat
            );
            self.next_mat += 1;
            self.mat_slots
                .insert(mat_logical.to_string(), mat_slot_logical.clone());
            self.pending_mats.push(PendingMaterial {
                mat_c,
                mat_slot_logical: mat_slot_logical.clone(),
                mat_vrf,
                mod_tex_logicals,
            });
            return Ok(Some(mat_slot_logical));
        }

        Ok(None)
    }

    /// Allocates virtual texture slots largest-first (XL -> LG -> SM) across all materials so
    /// small textures never spill into XL/LG slots before larger textures are placed, then
    /// finalizes and serializes every pending material.
    fn finalize_materials_and_textures(&mut self, bundle: &mut RemappedHeroBundle) -> Result<()> {
        let mut tex_entries: Vec<(String, Vec<u8>)> =
            std::mem::take(&mut self.pending_texs).into_iter().collect();
        tex_entries.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

        for (tex_logical, tex_bytes) in tex_entries {
            let s = allocate_tex_slot(
                self.slug,
                self.eff_gen,
                tex_bytes.len(),
                &mut self.next_tex_sm,
                &mut self.next_tex_lg,
                &mut self.next_tex_xl,
            )?;
            bundle.files.insert(format!("{s}_c"), tex_bytes);
            self.tex_slots.insert(tex_logical, s);
        }

        let max_mat_bytes = (SLOT_MAT_SIZE as usize).saturating_sub(VRF_ALIGN_HEADROOM);
        for mut pm in std::mem::take(&mut self.pending_mats) {
            let mut this_mat_tex_map: HashMap<String, String> = HashMap::new();
            for tex_logical in pm.mod_tex_logicals {
                if let Some(slot_logical) = self.tex_slots.get(&tex_logical) {
                    this_mat_tex_map.insert(tex_logical, slot_logical.clone());
                }
            }
            if !this_mat_tex_map.is_empty() {
                pm.mat_vrf.rewrite_resource_paths(&this_mat_tex_map)?;
            }
            let mat_bytes = pm.mat_vrf.serialize()?;
            if mat_bytes.len() > max_mat_bytes {
                return Err(Error::InvalidVpk(format!(
                    "material {} ({} bytes) exceeds {max_mat_bytes}-byte aligned slot cap ({SLOT_MAT_SIZE}-byte slot)",
                    pm.mat_c,
                    mat_bytes.len()
                )));
            }
            bundle
                .files
                .insert(format!("{}_c", pm.mat_slot_logical), mat_bytes);
        }
        Ok(())
    }

    fn remap_external_mesh(
        &mut self,
        stock: &VpkArchive,
        mod_vpk: &VpkArchive,
        mesh_logical: &str,
        depth: u8,
        bundle: &mut RemappedHeroBundle,
    ) -> Result<Option<String>> {
        const MAX_MESH_DEPTH: u8 = 3;
        if let Some(existing) = self.mesh_slots.get(mesh_logical) {
            return Ok(Some(existing.clone()));
        }
        if depth >= MAX_MESH_DEPTH || !self.visited_meshes.insert(mesh_logical.to_string()) {
            return Ok(None);
        }

        let mesh_c = format!("{mesh_logical}_c");
        let mod_has_mesh = mod_vpk.contains(&mesh_c);
        let mesh_raw = if mod_has_mesh {
            mod_vpk.read_entry(&mesh_c)?
        } else if stock.contains(&mesh_c) {
            stock.read_entry(&mesh_c)?
        } else {
            return Ok(None);
        };

        let mut mesh_vrf = VrfResource::parse(&mesh_raw)?;
        let mesh_refs = mesh_vrf.rerl_entries()?;
        let mut child_map: HashMap<String, String> = HashMap::new();

        for r in &mesh_refs {
            let raw_norm = normalize_path(&r.path);
            let ref_logical = raw_norm.strip_suffix("_c").unwrap_or(&raw_norm).to_string();
            if ref_logical.ends_with(".vmat") {
                if let Some(slot) = self.remap_material(stock, mod_vpk, &ref_logical, bundle)? {
                    child_map.insert(ref_logical, slot);
                }
            } else if ref_logical.ends_with(".vmesh")
                && let Some(slot) =
                    self.remap_external_mesh(stock, mod_vpk, &ref_logical, depth + 1, bundle)?
            {
                child_map.insert(ref_logical, slot);
            }
        }

        if mod_has_mesh || !child_map.is_empty() {
            if self.next_mesh >= SLOT_MESH_COUNT {
                return Err(Error::InvalidVpk(format!(
                    "external mesh count exceeds {SLOT_MESH_COUNT} virtual slots for hero '{}'",
                    self.slug
                )));
            }
            if !child_map.is_empty() {
                mesh_vrf.rewrite_resource_paths(&child_map)?;
            }
            let mesh_slot_logical = format!(
                "models/glamour/{}/r{}/mesh_{:02}.vmesh",
                self.slug, self.eff_gen, self.next_mesh
            );
            self.next_mesh += 1;
            let mesh_bytes = mesh_vrf.serialize()?;
            let max_mesh_bytes = (SLOT_MESH_SIZE as usize).saturating_sub(VRF_ALIGN_HEADROOM);
            if mesh_bytes.len() > max_mesh_bytes {
                return Err(Error::InvalidVpk(format!(
                    "external mesh {mesh_c} ({} bytes) exceeds {max_mesh_bytes}-byte aligned slot cap ({SLOT_MESH_SIZE}-byte slot)",
                    mesh_bytes.len()
                )));
            }
            bundle
                .files
                .insert(format!("{mesh_slot_logical}_c"), mesh_bytes);
            self.mesh_slots
                .insert(mesh_logical.to_string(), mesh_slot_logical.clone());
            return Ok(Some(mesh_slot_logical));
        }

        Ok(None)
    }
}

fn remap_hero_model_tree(
    stock: &VpkArchive,
    mod_vpk: &VpkArchive,
    slug: &str,
    model_path_c: &str,
    gen_idx: u8,
    bundle: &mut RemappedHeroBundle,
) -> Result<()> {
    let eff_gen = gen_idx % NUM_MODEL_ROTATING_GENS;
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

    let mut alloc = VisualSlotAlloc {
        slug,
        eff_gen,
        tex_slots: HashMap::new(),
        pending_texs: BTreeMap::new(),
        pending_mats: Vec::new(),
        mat_slots: HashMap::new(),
        mesh_slots: HashMap::new(),
        visited_meshes: HashSet::new(),
        next_tex_sm: 0,
        next_tex_lg: 0,
        next_tex_xl: 0,
        next_mat: 0,
        next_mesh: 0,
    };

    let mut model_rewrite_map: HashMap<String, String> = HashMap::new();
    for r in &model_refs {
        let raw_norm = normalize_path(&r.path);
        let ref_logical = raw_norm.strip_suffix("_c").unwrap_or(&raw_norm).to_string();
        if ref_logical.ends_with(".vmat") {
            if let Some(slot) = alloc.remap_material(stock, mod_vpk, &ref_logical, bundle)? {
                model_rewrite_map.insert(ref_logical, slot);
            }
        } else if ref_logical.ends_with(".vmesh")
            && let Some(slot) = alloc.remap_external_mesh(stock, mod_vpk, &ref_logical, 0, bundle)?
        {
            model_rewrite_map.insert(ref_logical, slot);
        }
    }
    alloc.finalize_materials_and_textures(bundle)?;

    if mod_has_model || !model_rewrite_map.is_empty() {
        if !model_rewrite_map.is_empty() {
            model_vrf.rewrite_resource_paths(&model_rewrite_map)?;
        }
        let final_model = model_vrf.serialize()?;
        let stock_model_len = stock
            .get(&model_norm_c)
            .map(|e| e.preload.len().saturating_add(e.entry_length as usize))
            .unwrap_or(0);
        let max_root_model_slot = stock_model_len
            .saturating_add(4 * 1024 * 1024)
            .max(SLOT_ROOT_MODEL_MIN_SIZE as usize);
        let max_root_model_aligned = max_root_model_slot.saturating_sub(VRF_ALIGN_HEADROOM);
        if final_model.len() > max_root_model_aligned {
            return Err(Error::InvalidVpk(format!(
                "remapped root model '{model_norm_c}' ({} bytes) exceeds aligned slot capacity {max_root_model_aligned} bytes",
                final_model.len()
            )));
        }
        bundle.files.insert(model_norm_c, final_model);
        bundle.model_remapped = true;
        bundle.meshes_slotted = alloc.next_mesh;
        bundle.materials_slotted = alloc.next_mat;
        bundle.textures_slotted = alloc.next_tex_sm + alloc.next_tex_lg + alloc.next_tex_xl;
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

    // Collect unique modded cues first and sort largest-first so large cues (> small slot cap)
    // claim large slots before small-slot overflow can starve them.
    let mut seen_norms: HashSet<String> = HashSet::new();
    let mut candidate_cues: Vec<(String, String, Vec<u8>)> = Vec::new();
    for s in data_strings {
        let raw_norm = normalize_path(&s);
        let norm = raw_norm.strip_suffix("_c").unwrap_or(&raw_norm).to_string();
        if !norm.ends_with(".vsnd") || !seen_norms.insert(norm.clone()) {
            continue;
        }
        let vsnd_c = format!("{norm}_c");
        if !mod_vpk.contains(&vsnd_c) {
            continue;
        }
        let vsnd_bytes = mod_vpk.read_entry(&vsnd_c)?;
        candidate_cues.push((norm, vsnd_c, vsnd_bytes));
    }
    let sm_cap = (if is_vo {
        SLOT_VO_SM_SIZE as usize
    } else {
        SLOT_SFX_SM_SIZE as usize
    })
    .saturating_sub(VRF_ALIGN_HEADROOM);
    let vo_lg_cap = (SLOT_VO_LG_SIZE as usize).saturating_sub(VRF_ALIGN_HEADROOM);
    struct SizedCue {
        norm: String,
        vsnd_c: String,
        vsnd_bytes: Vec<u8>,
        stock_len: Option<usize>,
        alloc_len: usize,
    }
    let sized_cues: Vec<SizedCue> = candidate_cues
        .into_iter()
        .map(|(norm, vsnd_c, vsnd_bytes)| {
            let stock_len = if is_vo {
                stock
                    .get(&vsnd_c)
                    .map(|e| e.preload.len().saturating_add(e.entry_length as usize))
            } else {
                None
            };
            // Size VO slots to accommodate the larger of modded bytes and stock vanilla fallback
            // so unloading mid-match never truncates a >512 KiB stock VO clip in a vo_sm slot.
            let alloc_len = match stock_len {
                Some(slen) if slen <= vo_lg_cap => vsnd_bytes.len().max(slen),
                _ => vsnd_bytes.len(),
            };
            SizedCue {
                norm,
                vsnd_c,
                vsnd_bytes,
                stock_len,
                alloc_len,
            }
        })
        .collect();
    // Allocate mandatory-large modded cues (`vsnd_bytes.len() > sm_cap`) FIRST so small modded
    // cues that merely prefer `vo_lg` for an untruncated stock fallback can never starve genuinely
    // large modded clips out of `vo_lg` slots.
    let (mut mandatory_large, rest): (Vec<_>, Vec<_>) = sized_cues
        .into_iter()
        .partition(|c| c.vsnd_bytes.len() > sm_cap);
    let (mut stock_prefers_large, small_cues): (Vec<_>, Vec<_>) =
        rest.into_iter().partition(|c| c.alloc_len > sm_cap);
    mandatory_large
        .sort_by(|a, b| b.alloc_len.cmp(&a.alloc_len).then_with(|| a.norm.cmp(&b.norm)));
    stock_prefers_large
        .sort_by(|a, b| b.alloc_len.cmp(&a.alloc_len).then_with(|| a.norm.cmp(&b.norm)));

    for cue in mandatory_large
        .into_iter()
        .chain(stock_prefers_large)
        .chain(small_cues)
    {
        let SizedCue {
            norm,
            vsnd_c,
            vsnd_bytes,
            stock_len,
            alloc_len,
        } = cue;
        let slot_logical = allocate_sfx_slot(
            slug,
            gen_idx,
            alloc_len,
            is_vo,
            &mut next_sm,
            &mut next_lg,
        )
        .or_else(|| {
            if alloc_len != vsnd_bytes.len() {
                allocate_sfx_slot(
                    slug,
                    gen_idx,
                    vsnd_bytes.len(),
                    is_vo,
                    &mut next_sm,
                    &mut next_lg,
                )
            } else {
                None
            }
        });
        let Some(slot_logical) = slot_logical else {
            bundle.dropped_sounds.push(vsnd_c);
            continue;
        };
        let slot_c = format!("{slot_logical}_c");
        let slot_cap = if slot_logical.contains("vo_lg_") {
            vo_lg_cap
        } else {
            sm_cap
        };
        if is_vo && stock_len.is_some_and(|slen| slen <= slot_cap) {
            bundle.slot_stock_fallbacks.insert(slot_c.clone(), vsnd_c);
        }
        bundle.files.insert(slot_c, vsnd_bytes);
        sound_map.insert(norm, slot_logical);
    }

    if mod_has_se || !sound_map.is_empty() {
        if !sound_map.is_empty() {
            se_vrf.rewrite_resource_paths(&sound_map)?;
        }
        let final_se = se_vrf.serialize()?;
        let stock_se_len = stock
            .get(&se_norm_c)
            .map(|e| e.preload.len().saturating_add(e.entry_length as usize))
            .unwrap_or(0);
        let min_se_slot = if is_vo {
            SLOT_ROOT_VO_SE_SIZE as usize
        } else {
            SLOT_ROOT_SE_SIZE as usize
        };
        let max_root_se_slot = stock_se_len.saturating_add(64 * 1024).max(min_se_slot);
        let max_root_se_aligned = max_root_se_slot.saturating_sub(VRF_ALIGN_HEADROOM);
        if final_se.len() > max_root_se_aligned {
            return Err(Error::InvalidVpk(format!(
                "remapped soundevent '{se_norm_c}' ({} bytes) exceeds aligned slot capacity {max_root_se_aligned} bytes",
                final_se.len()
            )));
        }
        bundle.files.insert(se_norm_c, final_se);
        bundle.sounds_slotted += next_sm + next_lg;
    }

    Ok(())
}

pub const BANK_LAYOUT_VERSION: u32 = 2;
pub const ACCESSORY_MODEL_SIZE: u32 = 8 * 1024 * 1024;
const ACCESSORY_TEXTURE_COUNT: usize = 32;
const ACCESSORY_MESH_COUNT: usize = 4;

fn accessory_path(path: &str) -> bool {
    path.starts_with("models/abilities/") || path.starts_with("models/weapons/")
}

pub fn accessory_roots(
    stock: &VpkArchive,
    slug: &str,
    catalog: Option<&crate::hero_catalog::HeroCatalog>,
) -> BTreeMap<String, u32> {
    let prefixes = catalog.and_then(|c| c.get(slug)).map(|h| h.dir_prefixes.clone())
        .unwrap_or_else(|| vec![format!("models/abilities/{slug}/"), format!("models/weapons/{slug}/")]);
    let mut roots = BTreeMap::new();
    for prefix in prefixes.into_iter().filter(|p| accessory_path(p)) {
        for (path, entry) in stock.entries.range(prefix.clone()..).take_while(|(p, _)| p.starts_with(&prefix)) {
            let cap = if path.ends_with(".vmdl_c") {
                ACCESSORY_MODEL_SIZE
            } else if path.ends_with(".vmat_c") {
                SLOT_MAT_SIZE
            } else {
                continue;
            };
            if catalog.is_some_and(|c| c.owners_of(path) != [slug]) {
                continue;
            }
            let len = entry.entry_length.saturating_add(entry.preload.len() as u32);
            roots.insert(path.clone(), cap.max(len.saturating_add(VRF_ALIGN_HEADROOM as u32)));
        }
    }
    roots
}

pub fn accessory_slots(slug: &str, generation: u8) -> Vec<(String, u32)> {
    let prefix = format!("models/glamour/{slug}/r{generation}/aux");
    let mut slots = Vec::new();
    for i in 0..ACCESSORY_TEXTURE_COUNT {
        slots.push((format!("{prefix}_tex_{i:02}.vtex_c"), SLOT_TEX_LG_SIZE));
    }
    for i in 0..ACCESSORY_MESH_COUNT {
        slots.push((format!("{prefix}_mesh_{i:02}.vmesh_c"), SLOT_MESH_SIZE));
    }
    slots
}

fn remap_accessories(
    stock: &VpkArchive,
    peer: &VpkArchive,
    slug: &str,
    roots: &BTreeMap<String, u32>,
    generation: u8,
    bundle: &mut RemappedHeroBundle,
) -> Result<()> {
    let mut slots = accessory_slots(slug, generation % NUM_MODEL_ROTATING_GENS);
    let mut replacements = HashMap::new();
    let mut pending = Vec::new();
    for (path, cap) in roots {
        let supplied = peer.contains(path);
        let source = if supplied { peer } else { stock };
        let bytes = source.read_entry(path)?;
        if bytes.len() + VRF_ALIGN_HEADROOM > *cap as usize {
            bundle.dropped_visuals.push(path.clone());
            continue;
        }
        let resource = VrfResource::parse(&bytes)?;
        let refs = resource.rerl_entries()?;
        if !supplied && !refs.iter().any(|r| {
            let p = normalize_path(&r.path);
            peer.contains(&format!("{}_c", p.trim_end_matches("_c")))
        }) {
            continue;
        }
        pending.push((path.clone(), *cap, resource, supplied));
    }

    // Dependencies are private to the hero even when their original path was shared.
    while let Some((path, cap, mut resource, supplied)) = pending.pop() {
        let mut rewrite = HashMap::new();
        for r in resource.rerl_entries()? {
            let norm = normalize_path(&r.path);
            let logical = norm.trim_end_matches("_c");
            let ext = if logical.ends_with(".vtex") { ".vtex_c" }
                else if logical.ends_with(".vmesh") { ".vmesh_c" }
                else { continue };
            if let Some(existing) = replacements.get(logical) {
                rewrite.insert(logical.to_string(), String::clone(existing));
                continue;
            }
            let file = format!("{logical}_c");
            let source = if peer.contains(&file) { peer } else { stock };
            let Some(entry) = source.get(&file) else { continue };
            let size = entry.entry_length as usize + entry.preload.len() + VRF_ALIGN_HEADROOM;
            let Some(idx) = slots.iter().position(|(p, len)| p.ends_with(ext) && size <= *len as usize) else {
                bundle.dropped_visuals.push(file);
                continue;
            };
            let (slot, capacity) = slots.remove(idx);
            let target = slot.trim_end_matches("_c").to_owned();
            let bytes = source.read_entry(&file)?;
            if ext == ".vmesh_c" {
                pending.push((slot, capacity, VrfResource::parse(&bytes)?, true));
                bundle.meshes_slotted += 1;
            } else {
                bundle.files.insert(slot, bytes);
                bundle.textures_slotted += 1;
            }
            replacements.insert(logical.to_owned(), target.clone());
            rewrite.insert(logical.to_owned(), target);
        }
        if !supplied && rewrite.is_empty() {
            continue;
        }
        if !rewrite.is_empty() {
            resource.rewrite_resource_paths(&rewrite)?;
        }
        let bytes = resource.serialize()?;
        if bytes.len() + VRF_ALIGN_HEADROOM > cap as usize {
            bundle.dropped_visuals.push(path);
            continue;
        }
        bundle.files.insert(path, bytes);
        bundle.model_remapped = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
    use crate::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};
    use crate::vrf::{RESOURCE_HEADER_VERSION, VrfBlock};

    fn mk_kv3(root: Kv3Node) -> Vec<u8> {
        Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root,
        }
        .serialize(false)
        .unwrap()
    }

    fn mk_se_vrf(events: &[(&str, &str)]) -> Vec<u8> {
        let fields = events
            .iter()
            .map(|(ev_name, vsnd_path)| {
                (
                    (*ev_name).to_string(),
                    Kv3Node::object(vec![(
                        "vsnd_files".into(),
                        Kv3Node {
                            flag: 0,
                            value: Kv3Value::Array(vec![Kv3Node::string(*vsnd_path)]),
                        },
                    )]),
                )
            })
            .collect();
        VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"DATA",
                data: mk_kv3(Kv3Node::object(fields)),
            }],
            trailing_data: Vec::new(),
        }
        .serialize()
        .unwrap()
    }

    fn mk_vpk(files: &[(&str, &[u8])]) -> VpkArchive {
        let mut inline = Vec::new();
        let mut specs = Vec::new();
        for &(path, bytes) in files {
            let off = inline.len() as u32;
            inline.extend_from_slice(bytes);
            specs.push(VpkDirSpec {
                path: path.into(),
                crc32: crc32(bytes),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: off,
                entry_length: bytes.len() as u32,
            });
        }
        VpkArchive::from_bytes(build_vpk_v2_dir(&specs, &inline).unwrap()).unwrap()
    }

    #[test]
    fn oversized_accessory_stays_stock_even_with_peer_texture() {
        use crate::vrf::{RerEntry, serialize_rerl};
        let root = "models/heroes/atlas/atlas.vmdl_c";
        let mat = "models/weapons/atlas/key.vmat_c";
        let other = "models/abilities/atlas/key.vmdl_c";
        let texture = "models/weapons/atlas/key.vtex";
        let base = mk_se_vrf(&[]);
        let mut resource = VrfResource::parse(&base).unwrap();
        resource.blocks.push(VrfBlock {
            tag: *b"RERL",
            data: serialize_rerl(&[RerEntry {
                resource_id: crate::hash::resource_id_hash(texture),
                path: texture.into(),
                flags: 0,
            }]).unwrap(),
        });
        let material = resource.serialize().unwrap();
        let stock = mk_vpk(&[(root, &base), (mat, &material), (other, &base)]);
        let hero = HeroRootPaths {
            slug: "atlas".into(),
            model_vmdl_c: Some(root.into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let remap = |bytes: &[u8]| {
            let peer = mk_vpk(&[(mat, bytes), (other, &base), (&format!("{texture}_c"), &base)]);
            remap_hero_mod(&stock, &peer, &hero, 0)
        };
        let partial = remap(&vec![0; SLOT_MAT_SIZE as usize + 1]).unwrap();
        assert_eq!(partial.dropped_visuals, [mat]);
        assert!(!partial.files.contains_key(mat));
        assert!(partial.files.contains_key(other));

        let full = remap(&material).unwrap();
        let rewritten = VrfResource::parse(&full.files[mat]).unwrap();
        let refs = rewritten.rerl_entries().unwrap();
        assert_eq!(refs.len(), 1);
        for dependency in refs {
            let path = format!("{}_c", dependency.path);
            assert!(accessory_slots("atlas", 0).iter().any(|(slot, _)| slot == &path));
            assert_eq!(full.files[&path], base);
        }
        for len in 0..material.len() {
            assert!(remap(&material[..len]).is_err());
        }
        for offset in [0, 8, 12] {
            let mut invalid = material.clone();
            invalid[offset..offset + 4].fill(255);
            assert!(remap(&invalid).is_err());
        }
    }

    #[test]
    fn vo_remap_records_stock_fallbacks_only_for_stock_backed_vo_slots() {
        let sfx_se = mk_se_vrf(&[("hero.ability", "sounds/abilities/atlas/cast.vsnd")]);
        let stock_vo_se = mk_se_vrf(&[
            ("atlas.vo.small", "sounds/vo/atlas/line_sm.vsnd"),
            ("atlas.vo.large", "sounds/vo/atlas/line_lg.vsnd"),
            ("atlas.vo.untouched", "sounds/vo/atlas/line_stock_only.vsnd"),
        ]);
        let mod_vo_se = mk_se_vrf(&[
            ("atlas.vo.small", "sounds/vo/atlas/line_sm.vsnd"),
            ("atlas.vo.large", "sounds/vo/atlas/line_lg.vsnd"),
            ("atlas.vo.custom", "sounds/vo/atlas/custom_only.vsnd"),
            ("atlas.vo.untouched", "sounds/vo/atlas/line_stock_only.vsnd"),
        ]);

        let stock_bytes = vec![0xAAu8; 128];
        let mod_sm_bytes = vec![0x11u8; 256];
        let mod_lg_bytes = vec![0x22u8; SLOT_VO_SM_SIZE as usize + 64];
        let mod_custom_bytes = vec![0x33u8; 256];

        let stock = mk_vpk(&[
            ("soundevents/hero/abrams.vsndevts_c", &sfx_se),
            ("sounds/abilities/atlas/cast.vsnd_c", &stock_bytes),
            ("soundevents/vo/generated_vo_hero_atlas.vsndevts_c", &stock_vo_se),
            ("sounds/vo/atlas/line_sm.vsnd_c", &stock_bytes),
            ("sounds/vo/atlas/line_lg.vsnd_c", &stock_bytes),
            ("sounds/vo/atlas/line_stock_only.vsnd_c", &stock_bytes),
        ]);
        let mod_vpk = mk_vpk(&[
            ("sounds/abilities/atlas/cast.vsnd_c", &mod_sm_bytes),
            ("soundevents/vo/generated_vo_hero_atlas.vsndevts_c", &mod_vo_se),
            ("sounds/vo/atlas/line_sm.vsnd_c", &mod_sm_bytes),
            ("sounds/vo/atlas/line_lg.vsnd_c", &mod_lg_bytes),
            ("sounds/vo/atlas/custom_only.vsnd_c", &mod_custom_bytes),
        ]);

        let roots = HeroRootPaths {
            slug: "atlas".into(),
            model_vmdl_c: None,
            hero_soundevents_c: Some("soundevents/hero/abrams.vsndevts_c".into()),
            vo_soundevents_c: Some("soundevents/vo/generated_vo_hero_atlas.vsndevts_c".into()),
        };

        // gen_idx = 3 -> VO wraps modulo NUM_VO_ROTATING_GENS (2) to r1; SFX wraps modulo 4 to r3.
        let bundle = remap_hero_mod(&stock, &mod_vpk, &roots, 3).unwrap();

        assert_eq!(bundle.sounds_slotted, 4);
        assert!(bundle.files.contains_key("sounds/glamour/atlas/r3/sfx_sm_000.vsnd_c"));
        assert!(bundle.files.contains_key("sounds/glamour/atlas/r1/vo_sm_000.vsnd_c"));
        assert!(bundle.files.contains_key("sounds/glamour/atlas/r1/vo_lg_00.vsnd_c"));
        assert!(bundle.files.contains_key("sounds/glamour/atlas/r1/vo_sm_001.vsnd_c"));

        // Stock-backed VO slots (both small and large tiers) map back to stock `.vsnd_c` paths.
        assert_eq!(
            bundle
                .slot_stock_fallbacks
                .get("sounds/glamour/atlas/r1/vo_sm_000.vsnd_c")
                .map(String::as_str),
            Some("sounds/vo/atlas/line_sm.vsnd_c")
        );
        assert_eq!(
            bundle
                .slot_stock_fallbacks
                .get("sounds/glamour/atlas/r1/vo_lg_00.vsnd_c")
                .map(String::as_str),
            Some("sounds/vo/atlas/line_lg.vsnd_c")
        );
        // Mod-only VO paths (not in stock) and non-VO ability SFX slots are NOT recorded.
        assert!(
            !bundle
                .slot_stock_fallbacks
                .contains_key("sounds/glamour/atlas/r1/vo_sm_001.vsnd_c")
        );
        assert!(
            !bundle
                .slot_stock_fallbacks
                .contains_key("sounds/glamour/atlas/r3/sfx_sm_000.vsnd_c")
        );
        assert_eq!(bundle.slot_stock_fallbacks.len(), 2);
    }

    #[test]
    fn remap_material_enforces_vrf_256_byte_alignment_headroom() {
        use crate::hash::resource_id_hash;
        use crate::vrf::{RerEntry, align_vrf_file_size_256, serialize_rerl};

        let mat_logical = "models/heroes_staging/atlas/materials/atlas_body.vmat";
        let mdl_rerl = serialize_rerl(&[RerEntry {
            resource_id: resource_id_hash(mat_logical),
            path: mat_logical.to_string(),
            flags: 0,
        }])
        .unwrap();
        let stock_mdl = VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![
                VrfBlock {
                    tag: *b"RERL",
                    data: mdl_rerl,
                },
                VrfBlock {
                    tag: *b"DATA",
                    data: mk_kv3(Kv3Node::object(vec![("m_name".into(), Kv3Node::string("atlas"))])),
                },
            ],
            trailing_data: Vec::new(),
        }
        .serialize()
        .unwrap();

        let mk_mat_with_len = |target_len: usize| -> Vec<u8> {
            let mut vrf = VrfResource {
                header_version: RESOURCE_HEADER_VERSION,
                resource_version: 1,
                blocks: vec![VrfBlock {
                    tag: *b"DATA",
                    data: vec![0x41u8; 64],
                }],
                trailing_data: Vec::new(),
            };
            let base_len = vrf.serialize().unwrap().len();
            let extra = target_len.saturating_sub(base_len);
            vrf.blocks[0].data.resize(64 + extra, 0x41);
            let bytes = vrf.serialize().unwrap();
            assert_eq!(bytes.len(), target_len);
            bytes
        };

        let stock_mat = mk_mat_with_len(1024);
        let stock = mk_vpk(&[
            ("models/heroes_staging/atlas/atlas.vmdl_c", &stock_mdl),
            ("models/heroes_staging/atlas/materials/atlas_body.vmat_c", &stock_mat),
        ]);
        let roots = HeroRootPaths {
            slug: "atlas".into(),
            model_vmdl_c: Some("models/heroes_staging/atlas/atlas.vmdl_c".into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };

        // 1. Within 255 bytes of SLOT_MAT_SIZE (would overflow SLOT_MAT_SIZE after 256B alignment) -> rejected!
        let near_cap_mat = mk_mat_with_len(SLOT_MAT_SIZE as usize - 100);
        let mod_near = mk_vpk(&[(
            "models/heroes_staging/atlas/materials/atlas_body.vmat_c",
            &near_cap_mat,
        )]);
        assert!(
            remap_hero_mod(&stock, &mod_near, &roots, 0).is_err(),
            "material within 255B of SLOT_MAT_SIZE must be rejected for VRF alignment headroom"
        );

        // 2. Exactly SLOT_MAT_SIZE - VRF_ALIGN_HEADROOM -> accepted and aligns <= SLOT_MAT_SIZE!
        let safe_mat = mk_mat_with_len(SLOT_MAT_SIZE as usize - VRF_ALIGN_HEADROOM);
        let mod_safe = mk_vpk(&[(
            "models/heroes_staging/atlas/materials/atlas_body.vmat_c",
            &safe_mat,
        )]);
        let bundle = remap_hero_mod(&stock, &mod_safe, &roots, 0).unwrap();
        let mat_slot = bundle
            .files
            .get("models/glamour/atlas/r0/mat_00.vmat_c")
            .expect("slotted mat");
        let aligned = align_vrf_file_size_256(mat_slot).unwrap();
        assert!(aligned.len() <= SLOT_MAT_SIZE as usize);
    }

    #[test]
    fn vo_small_mod_overriding_large_stock_allocates_vo_lg_for_untruncated_fallback() {
        let se_vrf = mk_se_vrf(&[("atlas.vo.big", "sounds/vo/atlas/atlas_big_line.vsnd")]);

        let large_stock_vo = vec![0x11u8; (SLOT_VO_SM_SIZE as usize) + 32 * 1024];
        let small_mod_vo = vec![0x22u8; 16 * 1024];
        let stock = mk_vpk(&[
            ("soundevents/vo/atlas.vsndevts_c", &se_vrf),
            ("sounds/vo/atlas/atlas_big_line.vsnd_c", &large_stock_vo),
        ]);
        let mod_vpk = mk_vpk(&[("sounds/vo/atlas/atlas_big_line.vsnd_c", &small_mod_vo)]);
        let roots = HeroRootPaths {
            slug: "atlas".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: Some("soundevents/vo/atlas.vsndevts_c".into()),
        };

        let bundle = remap_hero_mod(&stock, &mod_vpk, &roots, 0).unwrap();
        assert!(
            bundle
                .files
                .contains_key("sounds/glamour/atlas/r0/vo_lg_00.vsnd_c"),
            "small VO mod overriding >512 KiB stock clip must use vo_lg slot so vanilla fallback fits"
        );
        assert_eq!(
            bundle
                .slot_stock_fallbacks
                .get("sounds/glamour/atlas/r0/vo_lg_00.vsnd_c")
                .map(String::as_str),
            Some("sounds/vo/atlas/atlas_big_line.vsnd_c")
        );
    }
}
