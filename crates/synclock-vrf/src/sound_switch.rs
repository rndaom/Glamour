//! Dynamic ConVar-driven Source 2 Sound Operator Stack & multi-generation hero soundevent builder.
//!
//! Patches `soundstacks/soundstack_citadel_8track_parameters.vsndstck_c` to read an unused,
//! non-cheat numeric ConVar (`citadel_fake_number_of_games_played`) via `convar_get` and switch
//! `track1_parameters.vsnd_files_field_name` between `vsnd_files_r0`..`vsnd_files_r3` whenever
//! an event sets `vsnd_convar_enable = true`.
//!
//! Because `soundsystem.dll` loads `.vsnd_c` files strictly lazily on play (`CSosOperatorStartVoice`),
//! bumping the ConVar (`0 -> 1 -> 2 -> 3`) switches a hero's SFX live mid-game with zero restart
//! and zero `CAudioCache` staleness.

use std::collections::{BTreeMap, HashMap};

use crate::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use crate::remap::{SLOT_SFX_LG_COUNT, SLOT_SFX_LG_SIZE, SLOT_SFX_SM_COUNT, SLOT_SFX_SM_SIZE};
use crate::vpk::{VpkArchive, normalize_path};
use crate::vrf::VrfResource;
use crate::{Error, Result};

pub const EIGHT_TRACK_SOUNDSTACK_PATH: &str =
    "soundstacks/soundstack_citadel_8track_parameters.vsndstck_c";
pub const SOUND_GEN_CONVAR: &str = "citadel_fake_number_of_games_played";

/// Patches stock `soundstacks/soundstack_citadel_8track_parameters.vsndstck_c` to support
/// ConVar-selected `vsnd_files_r0..r3` (gated by `vsnd_convar_enable = false` by default
/// so all unmodded stock soundevents remain 100% unchanged).
pub fn build_convar_8track_soundstack(stock: &VpkArchive) -> Result<Vec<u8>> {
    let raw = stock.read_entry(EIGHT_TRACK_SOUNDSTACK_PATH)?;
    let mut vrf = VrfResource::parse(&raw)?;
    let data_blk = vrf
        .blocks
        .iter_mut()
        .find(|b| &b.tag == b"DATA")
        .ok_or_else(|| Error::InvalidVrf("soundstack missing DATA block".into()))?;

    let mut doc = Kv3Document::parse(&data_blk.data)?;

    // Root structure: { "citadel_8track_parameters": { "operators": [ ... ] } }
    let stack_obj = doc
        .root
        .get_mut("citadel_8track_parameters")
        .ok_or_else(|| Error::InvalidKv3("missing citadel_8track_parameters root".into()))?;
    let operators = stack_obj
        .get_mut("operators")
        .and_then(Kv3Node::as_array_mut)
        .ok_or_else(|| Error::InvalidKv3("missing operators array".into()))?;

    // 1. Extend `public.operator_variables` with `vsnd_convar_enable` and `vsnd_files_r0..r3`.
    let public_op = operators
        .iter_mut()
        .find(|op| op.get("name").and_then(Kv3Node::as_str) == Some("public"))
        .ok_or_else(|| Error::InvalidKv3("missing public operator".into()))?;
    let pub_vars = public_op
        .get_mut("operator_variables")
        .ok_or_else(|| Error::InvalidKv3("missing public.operator_variables".into()))?;

    pub_vars.set_field(
        "vsnd_convar_enable",
        Kv3Node::object(vec![
            ("data_type".into(), Kv3Node::string("bool")),
            ("value".into(), Kv3Node::string("false")),
        ]),
    )?;
    for gen_idx in 0..4u8 {
        pub_vars.set_field(
            format!("vsnd_files_r{gen_idx}"),
            Kv3Node::object(vec![
                ("data_type".into(), Kv3Node::string("vsnd")),
                ("soundevent_data".into(), Kv3Node::string("true")),
                (
                    "value".into(),
                    Kv3Node::array(vec![Kv3Node::string("sounds/common/null.vsnd")]),
                ),
            ]),
        )?;
    }

    // 2. Locate `track1_parameters` and redirect its `vsnd_files_field_name` to `@final_track1_field_name.output`.
    let track1_idx = operators
        .iter()
        .position(|op| op.get("name").and_then(Kv3Node::as_str) == Some("track1_parameters"))
        .ok_or_else(|| Error::InvalidKv3("missing track1_parameters operator".into()))?;

    let track1_op = &mut operators[track1_idx];
    let mut updated_field = false;
    if let Some(entries) = track1_op.as_object_mut() {
        for (k, v) in entries.iter_mut() {
            if k == "vsnd_files_field_name" {
                *v = Kv3Node::string("@final_track1_field_name.output");
                updated_field = true;
            }
            // Also check nested `operator_variables` in case track1 wraps it there.
            if k == "operator_variables"
                && let Some(ov) = v.get_mut("vsnd_files_field_name")
            {
                if let Some(val_field) = ov.get_mut("value") {
                    *val_field = Kv3Node::string("@final_track1_field_name.output");
                } else {
                    *ov = Kv3Node::string("@final_track1_field_name.output");
                }
                updated_field = true;
            }
        }
    }
    if !updated_field {
        return Err(Error::InvalidKv3(
            "could not locate vsnd_files_field_name inside track1_parameters".into(),
        ));
    }

    // 3. Insert ConVar selector operators immediately before `track1_parameters`.
    let injected_ops = vec![
        kv3_op(&[
            ("name", "get_gen_convar"),
            ("operator", "convar_get"),
            ("execute_once", "true"),
            ("convar", SOUND_GEN_CONVAR),
        ]),
        kv3_op(&[
            ("name", "clamp_gen"),
            ("operator", "math_remap_float"),
            ("execute_once", "true"),
            ("input", "@get_gen_convar.output"),
            ("input_min", "0.0"),
            ("input_max", "3.0"),
            ("input_map_min", "0.0"),
            ("input_map_max", "3.0"),
            ("clamp_range", "true"),
        ]),
        kv3_op(&[
            ("name", "pick_012"),
            ("operator", "ctrl_switch3_string"),
            ("execute_once", "true"),
            ("input_index", "@clamp_gen.output"),
            ("input1", "vsnd_files_r0"),
            ("input2", "vsnd_files_r1"),
            ("input3", "vsnd_files_r2"),
        ]),
        kv3_op(&[
            ("name", "gt_2"),
            ("operator", "math_float"),
            ("execute_once", "true"),
            ("apply", "greater_than"),
            ("input1", "@clamp_gen.output"),
            ("input2", "2.5"),
        ]),
        kv3_op(&[
            ("name", "pick_rN"),
            ("operator", "ctrl_switch_string"),
            ("execute_once", "true"),
            ("input_switch", "@gt_2.output"),
            ("input1", "@pick_012.output"),
            ("input2", "vsnd_files_r3"),
        ]),
        kv3_op(&[
            ("name", "final_track1_field_name"),
            ("operator", "ctrl_switch_string"),
            ("execute_once", "true"),
            ("input_switch", "@public.vsnd_convar_enable"),
            ("input1", "@public.vsnd_files_field_name_track_1"),
            ("input2", "@pick_rN.output"),
        ]),
    ];

    for (offset, op) in injected_ops.into_iter().enumerate() {
        operators.insert(track1_idx + offset, op);
    }

    data_blk.data = doc.serialize(true)?;
    vrf.serialize()
}

/// Maps every unique stock `.vsnd` referenced by a hero's soundevent file to a stable
/// slot suffix (`sfx_sm_XXX.vsnd_c` or `sfx_lg_XX.vsnd_c`) replicated across generations `r0..rN`.
#[derive(Debug, Clone)]
pub struct HeroSoundSlotPlan {
    pub slug: String,
    pub soundevents_path_c: String,
    /// Multi-generation `.vsndevts_c` loaded once at startup (`vsnd_convar_enable = true`, `vsnd_files_r0..rN`).
    pub compiled_soundevents: Vec<u8>,
    /// `stock_vsnd_logical` (e.g. `sounds/abilities/abrams/foo.vsnd`) -> slot stem (`sfx_sm_000.vsnd`).
    pub stock_to_slot_stem: BTreeMap<String, String>,
    /// Reverse lookup: `slot_stem` -> `stock_vsnd_c` path for lazy vanilla fallback reads.
    pub stem_to_stock_c: HashMap<String, String>,
    /// Optional eager vanilla bytes cache (populated lazily or on demand).
    pub vanilla_by_stem: HashMap<String, Vec<u8>>,
}

impl HeroSoundSlotPlan {
    /// Builds a multi-generation `.vsndevts_c` for one hero without eagerly loading all stock
    /// `.vsnd_c` payloads into RAM (uses `VpkEntry` sizes for tiering; reads vanilla bytes lazily).
    pub fn build_lazy(
        stock: &VpkArchive,
        slug: &str,
        se_path_c: &str,
        num_gens: u8,
    ) -> Result<Self> {
        Self::build_internal(stock, slug, se_path_c, num_gens, false)
    }

    /// Builds a multi-generation `.vsndevts_c` for one hero and eagerly extracts vanilla fallback
    /// bytes for every `.vsnd_c` slot.
    pub fn build(
        stock: &VpkArchive,
        slug: &str,
        se_path_c: &str,
        num_gens: u8,
    ) -> Result<Self> {
        Self::build_internal(stock, slug, se_path_c, num_gens, true)
    }

    fn build_internal(
        stock: &VpkArchive,
        slug: &str,
        se_path_c: &str,
        num_gens: u8,
        eager_vanilla: bool,
    ) -> Result<Self> {
        let se_norm_c = normalize_path(se_path_c);
        let raw = stock.read_entry(&se_norm_c)?;
        let mut vrf = VrfResource::parse(&raw)?;
        let data_blk = vrf
            .blocks
            .iter_mut()
            .find(|b| &b.tag == b"DATA")
            .ok_or_else(|| Error::InvalidVrf(format!("{se_norm_c} missing DATA block")))?;

        let mut doc = Kv3Document::parse(&data_blk.data)?;

        let mut stock_to_slot_stem: BTreeMap<String, String> = BTreeMap::new();
        let mut stem_to_stock_c: HashMap<String, String> = HashMap::new();
        let mut vanilla_by_stem: HashMap<String, Vec<u8>> = HashMap::new();
        let mut next_sm = 0usize;
        let mut next_lg = 0usize;

        let mut assign_stem = |logical_vsnd: &str| -> Result<Option<String>> {
            let norm = normalize_path(logical_vsnd);
            if !norm.ends_with(".vsnd") {
                return Ok(None);
            }
            if let Some(existing) = stock_to_slot_stem.get(&norm) {
                return Ok(Some(existing.clone()));
            }
            let compiled = format!("{norm}_c");
            let Some(entry) = stock.get(&compiled) else {
                return Ok(None);
            };
            let stock_len = entry.preload.len() + entry.entry_length as usize;
            let prefer_large = stock_len > SLOT_SFX_SM_SIZE as usize
                || (norm.contains("_lp") && next_lg < SLOT_SFX_LG_COUNT);
            let stem = if !prefer_large && next_sm < SLOT_SFX_SM_COUNT {
                let s = format!("sfx_sm_{next_sm:03}.vsnd");
                next_sm += 1;
                s
            } else if stock_len <= SLOT_SFX_LG_SIZE as usize && next_lg < SLOT_SFX_LG_COUNT {
                let s = format!("sfx_lg_{next_lg:02}.vsnd");
                next_lg += 1;
                s
            } else if stock_len <= SLOT_SFX_SM_SIZE as usize && next_sm < SLOT_SFX_SM_COUNT {
                let s = format!("sfx_sm_{next_sm:03}.vsnd");
                next_sm += 1;
                s
            } else {
                return Ok(None);
            };
            stock_to_slot_stem.insert(norm, stem.clone());
            stem_to_stock_c.insert(stem.clone(), compiled.clone());
            if eager_vanilla {
                vanilla_by_stem.insert(stem.clone(), stock.read_entry(&compiled)?);
            }
            Ok(Some(stem))
        };

        // First pass: collect all stock `.vsnd` paths referenced in `vsnd_files` across all events.
        if let Some(events) = doc.root.as_object_mut() {
            for (_ev_name, ev_node) in events.iter_mut() {
                let Some(vsnd_field) = ev_node.get("vsnd_files").cloned() else {
                    continue;
                };
                match &vsnd_field.value {
                    Kv3Value::String(s) => {
                        let _ = assign_stem(s)?;
                    }
                    Kv3Value::Array(items) => {
                        for item in items {
                            if let Some(s) = item.as_str() {
                                let _ = assign_stem(s)?;
                            }
                        }
                    }
                    _ => {}
                }
            }

            // Second pass: add `vsnd_convar_enable = true` and `vsnd_files_r0..r<num_gens-1>`
            // to every event that had mapped `vsnd_files`.
            for (_ev_name, ev_node) in events.iter_mut() {
                let Some(vsnd_field) = ev_node.get("vsnd_files").cloned() else {
                    continue;
                };
                let mut any_mapped = false;
                let mut gen_nodes: Vec<(String, Kv3Node)> = Vec::new();

                for g in 0..num_gens {
                    let mapped_node = match &vsnd_field.value {
                        Kv3Value::String(s) => {
                            let norm = normalize_path(s);
                            if let Some(stem) = stock_to_slot_stem.get(&norm) {
                                any_mapped = true;
                                Kv3Node::string(format!("sounds/synclock/{slug}/r{g}/{stem}"))
                            } else {
                                Kv3Node::string(s.clone())
                            }
                        }
                        Kv3Value::Array(items) => {
                            let mut out_items = Vec::with_capacity(items.len());
                            for item in items {
                                if let Some(s) = item.as_str() {
                                    let norm = normalize_path(s);
                                    if let Some(stem) = stock_to_slot_stem.get(&norm) {
                                        any_mapped = true;
                                        out_items.push(Kv3Node::string(format!(
                                            "sounds/synclock/{slug}/r{g}/{stem}"
                                        )));
                                        continue;
                                    }
                                }
                                out_items.push(item.clone());
                            }
                            Kv3Node::array(out_items)
                        }
                        _ => continue,
                    };
                    gen_nodes.push((format!("vsnd_files_r{g}"), mapped_node));
                }

                if any_mapped {
                    ev_node.set_field("vsnd_convar_enable", Kv3Node::bool(true))?;
                    for (k, v) in gen_nodes {
                        ev_node.set_field(k, v)?;
                    }
                }
            }
        }

        data_blk.data = doc.serialize(true)?;
        let compiled_soundevents = vrf.serialize()?;
        Ok(Self {
            slug: slug.to_string(),
            soundevents_path_c: se_norm_c,
            compiled_soundevents,
            stock_to_slot_stem,
            stem_to_stock_c,
            vanilla_by_stem,
        })
    }

    /// Produces a map of `sounds/synclock/<slug>/r<gen>/<stem>_c` -> `stock_vsnd_c` path
    /// for lazy vanilla fallback across all generations `0..num_gens`.
    pub fn lazy_vanilla_fallback_map(&self, num_gens: u8) -> HashMap<String, String> {
        let mut map = HashMap::with_capacity(self.stem_to_stock_c.len() * num_gens as usize);
        for g in 0..num_gens {
            for (stem, stock_c) in &self.stem_to_stock_c {
                map.insert(
                    format!("sounds/synclock/{}/r{g}/{stem}_c", self.slug),
                    stock_c.clone(),
                );
            }
        }
        map
    }

    /// Materializes ONLY the overridden `.vsnd_c` entries for generation `gen_idx` (leaving
    /// unoverridden cues to be served lazily from stock via `lazy_vanilla_fallback_map`).
    pub fn materialize_mod_overrides(
        &self,
        gen_idx: u8,
        mod_vpk: &VpkArchive,
    ) -> Result<(BTreeMap<String, Vec<u8>>, usize)> {
        let mut out = BTreeMap::new();
        let mut modded_count = 0usize;

        for (stock_logical, stem) in &self.stock_to_slot_stem {
            let stock_c = format!("{stock_logical}_c");
            if !mod_vpk.contains(&stock_c) {
                continue;
            }
            let mod_bytes = mod_vpk.read_entry(&stock_c)?;
            let max_allowed = if stem.starts_with("sfx_sm_") {
                SLOT_SFX_SM_SIZE as usize
            } else {
                SLOT_SFX_LG_SIZE as usize
            };
            if mod_bytes.len() <= max_allowed {
                let slot_path_c = format!("sounds/synclock/{}/r{gen_idx}/{stem}_c", self.slug);
                out.insert(slot_path_c, mod_bytes);
                modded_count += 1;
            }
        }
        Ok((out, modded_count))
    }

    /// Produces the full map of `sounds/synclock/<slug>/r<gen>/<stem>_c` -> bytes
    /// for generation `gen_idx`, using `mod_vpk` overrides where present and vanilla bytes elsewhere.
    pub fn materialize_generation(
        &self,
        gen_idx: u8,
        mod_vpk: Option<&VpkArchive>,
    ) -> Result<(BTreeMap<String, Vec<u8>>, usize)> {
        let mut out = BTreeMap::new();
        let mut modded_count = 0usize;

        for (stock_logical, stem) in &self.stock_to_slot_stem {
            let slot_path_c = format!("sounds/synclock/{}/r{gen_idx}/{stem}_c", self.slug);
            let stock_c = format!("{stock_logical}_c");
            if let Some(vpk) = mod_vpk
                && vpk.contains(&stock_c)
            {
                let mod_bytes = vpk.read_entry(&stock_c)?;
                let max_allowed = if stem.starts_with("sfx_sm_") {
                    SLOT_SFX_SM_SIZE as usize
                } else {
                    SLOT_SFX_LG_SIZE as usize
                };
                if mod_bytes.len() <= max_allowed {
                    out.insert(slot_path_c, mod_bytes);
                    modded_count += 1;
                    continue;
                }
            }
            if let Some(vanilla) = self.vanilla_by_stem.get(stem) {
                out.insert(slot_path_c, vanilla.clone());
            }
        }
        Ok((out, modded_count))
    }
}

fn kv3_op(fields: &[(&str, &str)]) -> Kv3Node {
    Kv3Node::object(
        fields
            .iter()
            .map(|(k, v)| ((*k).to_string(), Kv3Node::string(*v)))
            .collect(),
    )
}
