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
use crate::remap::{
    NUM_SFX_ROTATING_GENS, SLOT_SFX_LG_COUNT, SLOT_SFX_LG_SIZE, SLOT_SFX_SM_COUNT,
    SLOT_SFX_SM_SIZE, VRF_ALIGN_HEADROOM,
};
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

    // Idempotency guard: if ConVar switching operators were already injected, return as-is.
    if operators
        .iter()
        .any(|op| op.get("name").and_then(Kv3Node::as_str) == Some("get_gen_convar"))
    {
        return vrf.serialize();
    }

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
    let mut original_track1_field: Option<String> = None;
    if let Some(entries) = track1_op.as_object_mut() {
        for (k, v) in entries.iter_mut() {
            if k == "vsnd_files_field_name" {
                if original_track1_field.is_none() {
                    original_track1_field = v.as_str().map(str::to_string);
                }
                *v = Kv3Node::string("@final_track1_field_name.output");
                updated_field = true;
            }
            // Also check nested `operator_variables` in case track1 wraps it there.
            if k == "operator_variables"
                && let Some(ov) = v.get_mut("vsnd_files_field_name")
            {
                if let Some(val_field) = ov.get_mut("value") {
                    if original_track1_field.is_none() {
                        original_track1_field = val_field.as_str().map(str::to_string);
                    }
                    *val_field = Kv3Node::string("@final_track1_field_name.output");
                } else {
                    if original_track1_field.is_none() {
                        original_track1_field = ov.as_str().map(str::to_string);
                    }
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
    let orig_field_ref = original_track1_field
        .as_deref()
        .unwrap_or("@public.vsnd_files_field_name_track_1");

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
            ("input1", orig_field_ref),
            ("input2", "@pick_rN.output"),
        ]),
    ];

    for (offset, op) in injected_ops.into_iter().enumerate() {
        operators.insert(track1_idx + offset, op);
    }

    data_blk.data = doc.serialize(true)?;
    vrf.serialize()
}

/// Detailed output of materializing modded sound overrides for one rotating generation.
#[derive(Debug, Clone, Default)]
pub struct MaterializedSoundOverrides {
    pub files: BTreeMap<String, Vec<u8>>,
    pub modded_count: usize,
    /// `(stock_vsnd_c, actual_bytes, max_slot_bytes)` for modded cues that exceeded their slot size.
    pub skipped_oversized: Vec<(String, usize, usize)>,
}

/// Maps every unique stock `.vsnd` referenced by a hero's soundevent file to a stable
/// slot suffix (`sfx_sm_XXX.vsnd_c` or `sfx_lg_XX.vsnd_c`) replicated across generations `r0..rN`.
#[derive(Debug, Clone)]
pub struct HeroSoundSlotPlan {
    pub slug: String,
    pub soundevents_path_c: String,
    /// Number of rotating SFX slot generations (`1..=NUM_SFX_ROTATING_GENS`) baked into `compiled_soundevents`.
    pub num_gens: u8,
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
        if num_gens == 0 || num_gens > NUM_SFX_ROTATING_GENS {
            return Err(Error::InvalidKv3(format!(
                "invalid sound generation count {num_gens} (expected 1..={NUM_SFX_ROTATING_GENS})"
            )));
        }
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

        // First pass: collect unique existing stock `.vsnd` paths referenced in `vsnd_files`
        // (or `vsnd_files_track_01` fallback).
        let mut unique_cues: Vec<(String, String, usize)> = Vec::new();
        let mut seen_cues: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut collect_cue = |logical_vsnd: &str| {
            let raw_norm = normalize_path(logical_vsnd);
            let norm = raw_norm.strip_suffix("_c").unwrap_or(&raw_norm).to_string();
            if !norm.ends_with(".vsnd") || !seen_cues.insert(norm.clone()) {
                return;
            }
            let compiled = format!("{norm}_c");
            if let Some(entry) = stock.get(&compiled) {
                let stock_len = entry.preload.len() + entry.entry_length as usize;
                unique_cues.push((norm, compiled, stock_len));
            }
        };

        if let Some(events) = doc.root.as_object_mut() {
            for (_ev_name, ev_node) in events.iter() {
                let Some(vsnd_field) = ev_node
                    .get("vsnd_files")
                    .or_else(|| ev_node.get("vsnd_files_track_01"))
                else {
                    continue;
                };
                match &vsnd_field.value {
                    Kv3Value::String(s) => collect_cue(s),
                    Kv3Value::Array(items) => {
                        for item in items {
                            if let Some(s) = item.as_str() {
                                collect_cue(s);
                            }
                        }
                    }
                    _ => {}
                }
            }

            // Assign large slots deterministically in priority order:
            // 1. Cues whose stock bytes genuinely exceed `SLOT_SFX_SM_SIZE` (largest first).
            // 2. Looping `_lp` cues (largest stock cue first so ult/ability music loops never get
            //    starved by small ambient loops).
            // 3. Largest regular cues absorb any remaining unused `sfx_lg` slots (giving heavy
            //    ability impacts/casts 8 MiB headroom for post-CDR PCM16) and the rest fill `sfx_sm`.
            let mut register_slot = |norm: String, compiled: String, stem: String| -> Result<()> {
                stock_to_slot_stem.insert(norm, stem.clone());
                stem_to_stock_c.insert(stem.clone(), compiled.clone());
                if eager_vanilla {
                    vanilla_by_stem.insert(stem, stock.read_entry(&compiled)?);
                }
                Ok(())
            };

            let sm_max_aligned = (SLOT_SFX_SM_SIZE as usize).saturating_sub(VRF_ALIGN_HEADROOM);
            let lg_max_aligned = (SLOT_SFX_LG_SIZE as usize).saturating_sub(VRF_ALIGN_HEADROOM);
            let mut must_large = Vec::new();
            let mut loop_cues = Vec::new();
            let mut regular_cues = Vec::new();
            for cue in unique_cues {
                if cue.2 > sm_max_aligned {
                    must_large.push(cue);
                } else if cue.0.contains("_lp") {
                    loop_cues.push(cue);
                } else {
                    regular_cues.push(cue);
                }
            }
            let by_desc_size =
                |a: &(String, String, usize), b: &(String, String, usize)| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0));
            must_large.sort_by(by_desc_size);
            loop_cues.sort_by(by_desc_size);
            regular_cues.sort_by(by_desc_size);

            for (norm, compiled, stock_len) in must_large {
                if stock_len <= lg_max_aligned && next_lg < SLOT_SFX_LG_COUNT {
                    let s = format!("sfx_lg_{next_lg:02}.vsnd");
                    next_lg += 1;
                    register_slot(norm, compiled, s)?;
                }
            }
            for (norm, compiled, _stock_len) in loop_cues {
                let stem = if next_lg < SLOT_SFX_LG_COUNT {
                    let s = format!("sfx_lg_{next_lg:02}.vsnd");
                    next_lg += 1;
                    s
                } else if next_sm < SLOT_SFX_SM_COUNT {
                    let s = format!("sfx_sm_{next_sm:03}.vsnd");
                    next_sm += 1;
                    s
                } else {
                    continue;
                };
                register_slot(norm, compiled, stem)?;
            }
            for (norm, compiled, stock_len) in regular_cues {
                let stem = if stock_len <= lg_max_aligned && next_lg < SLOT_SFX_LG_COUNT {
                    let s = format!("sfx_lg_{next_lg:02}.vsnd");
                    next_lg += 1;
                    s
                } else if next_sm < SLOT_SFX_SM_COUNT {
                    let s = format!("sfx_sm_{next_sm:03}.vsnd");
                    next_sm += 1;
                    s
                } else {
                    continue;
                };
                register_slot(norm, compiled, stem)?;
            }

            // Second pass: add `vsnd_convar_enable = true` and `vsnd_files_r0..r3`
            // (covering all 4 ConVar values cleanly without silent `null.vsnd` fallback,
            // and preserving original KV3 node & element flags).
            for (_ev_name, ev_node) in events.iter_mut() {
                let Some(vsnd_field) = ev_node
                    .get("vsnd_files")
                    .or_else(|| ev_node.get("vsnd_files_track_01"))
                    .cloned()
                else {
                    continue;
                };
                let mut any_mapped = false;
                let mut gen_nodes: Vec<(String, Kv3Node)> = Vec::new();

                for g in 0..NUM_SFX_ROTATING_GENS {
                    let slot_g = g % num_gens;
                    let mapped_node = match &vsnd_field.value {
                        Kv3Value::String(s) => {
                            let raw_norm = normalize_path(s);
                            let norm = raw_norm.strip_suffix("_c").unwrap_or(&raw_norm);
                            let val = if let Some(stem) = stock_to_slot_stem.get(norm) {
                                any_mapped = true;
                                format!("sounds/glamour/{slug}/r{slot_g}/{stem}")
                            } else {
                                s.clone()
                            };
                            Kv3Node {
                                flag: vsnd_field.flag,
                                value: Kv3Value::String(val),
                            }
                        }
                        Kv3Value::Array(items) => {
                            let mut out_items = Vec::with_capacity(items.len());
                            for item in items {
                                if let Some(s) = item.as_str() {
                                    let raw_norm = normalize_path(s);
                                    let norm = raw_norm.strip_suffix("_c").unwrap_or(&raw_norm);
                                    if let Some(stem) = stock_to_slot_stem.get(norm) {
                                        any_mapped = true;
                                        out_items.push(Kv3Node {
                                            flag: item.flag,
                                            value: Kv3Value::String(format!(
                                                "sounds/glamour/{slug}/r{slot_g}/{stem}"
                                            )),
                                        });
                                        continue;
                                    }
                                }
                                out_items.push(item.clone());
                            }
                            Kv3Node {
                                flag: vsnd_field.flag,
                                value: Kv3Value::Array(out_items),
                            }
                        }
                        _ => continue,
                    };
                    gen_nodes.push((format!("vsnd_files_r{g}"), mapped_node));
                }

                if any_mapped {
                    // Events using the standard field instead of the 8-track selector
                    // still need a virtual cue. The bank resolves r0 to the live SFX.
                    let field = if ev_node.get("vsnd_files").is_some() {
                        "vsnd_files"
                    } else {
                        "vsnd_files_track_01"
                    };
                    ev_node.set_field(field, gen_nodes[0].1.clone())?;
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
            num_gens,
            compiled_soundevents,
            stock_to_slot_stem,
            stem_to_stock_c,
            vanilla_by_stem,
        })
    }

    /// Produces a map of `sounds/glamour/<slug>/r<gen>/<stem>_c` -> `stock_vsnd_c` path
    /// for lazy vanilla fallback across all generations `0..num_gens`.
    pub fn lazy_vanilla_fallback_map(&self, num_gens: u8) -> HashMap<String, String> {
        let mut map = HashMap::with_capacity(self.stem_to_stock_c.len() * num_gens as usize);
        for g in 0..num_gens {
            for (stem, stock_c) in &self.stem_to_stock_c {
                map.insert(
                    format!("sounds/glamour/{}/r{g}/{stem}_c", self.slug),
                    stock_c.clone(),
                );
            }
        }
        map
    }

    /// Resolves a modded override for `stock_logical` from `mod_vpk`, preferring an exact compiled
    /// path match and falling back to the un-suffixed base cue when Valve temporarily swaps a stock
    /// soundevent to a seasonal variant (e.g. `drifter_terror_victim_mod_lp_holidays_01.vsnd` ->
    /// `drifter_terror_victim_mod_lp.vsnd_c`) and the base cue is not itself an active slot.
    fn resolve_mod_override_bytes(
        &self,
        stock_logical: &str,
        mod_vpk: &VpkArchive,
    ) -> Result<Option<(String, Vec<u8>)>> {
        let stock_c = format!("{stock_logical}_c");
        if mod_vpk.contains(&stock_c) {
            return Ok(Some((stock_c.clone(), mod_vpk.read_entry(&stock_c)?)));
        }
        if let Some(base_logical) = seasonal_base_logical_path(stock_logical)
            && !self.stock_to_slot_stem.contains_key(&base_logical)
        {
            let base_c = format!("{base_logical}_c");
            if mod_vpk.contains(&base_c) {
                return Ok(Some((base_c.clone(), mod_vpk.read_entry(&base_c)?)));
            }
        }
        Ok(None)
    }

    /// Materializes ONLY the overridden `.vsnd_c` entries for generation `gen_idx`, also
    /// reporting any modded cues skipped because their byte length exceeded their slot tier.
    pub fn materialize_mod_overrides_detailed(
        &self,
        gen_idx: u8,
        mod_vpk: &VpkArchive,
    ) -> Result<MaterializedSoundOverrides> {
        let eff_gen = gen_idx % self.num_gens.max(1);
        let mut out = MaterializedSoundOverrides::default();

        for (stock_logical, stem) in &self.stock_to_slot_stem {
            let Some((matched_c, mod_bytes)) =
                self.resolve_mod_override_bytes(stock_logical, mod_vpk)?
            else {
                continue;
            };
            let max_allowed = max_sfx_slot_payload_bytes(stem);
            if mod_bytes.len() <= max_allowed {
                let slot_path_c = format!("sounds/glamour/{}/r{eff_gen}/{stem}_c", self.slug);
                out.files.insert(slot_path_c, mod_bytes);
                out.modded_count += 1;
            } else {
                out.skipped_oversized
                    .push((matched_c, mod_bytes.len(), max_allowed));
            }
        }
        Ok(out)
    }

    /// Materializes ONLY the overridden `.vsnd_c` entries for generation `gen_idx` (leaving
    /// unoverridden cues to be served lazily from stock via `lazy_vanilla_fallback_map`).
    pub fn materialize_mod_overrides(
        &self,
        gen_idx: u8,
        mod_vpk: &VpkArchive,
    ) -> Result<(BTreeMap<String, Vec<u8>>, usize)> {
        let res = self.materialize_mod_overrides_detailed(gen_idx, mod_vpk)?;
        Ok((res.files, res.modded_count))
    }

    /// Produces the full map of `sounds/glamour/<slug>/r<gen>/<stem>_c` -> bytes
    /// for generation `gen_idx`, using `mod_vpk` overrides where present and vanilla bytes elsewhere.
    ///
    /// Returns an error if the plan was created via [`Self::build_lazy`] (no eager vanilla cache);
    /// use [`Self::materialize_generation_with_stock`] or [`Self::materialize_mod_overrides`] for
    /// lazy plans.
    pub fn materialize_generation(
        &self,
        gen_idx: u8,
        mod_vpk: Option<&VpkArchive>,
    ) -> Result<(BTreeMap<String, Vec<u8>>, usize)> {
        if !self.stem_to_stock_c.is_empty() && self.vanilla_by_stem.is_empty() {
            return Err(Error::InvalidVpk(format!(
                "HeroSoundSlotPlan for '{}' was built lazily without cached vanilla bytes; use build(), materialize_mod_overrides(), or materialize_generation_with_stock()",
                self.slug
            )));
        }
        let eff_gen = gen_idx % self.num_gens.max(1);
        let mut out = BTreeMap::new();
        let mut modded_count = 0usize;

        for (stock_logical, stem) in &self.stock_to_slot_stem {
            let slot_path_c = format!("sounds/glamour/{}/r{eff_gen}/{stem}_c", self.slug);
            if let Some(vpk) = mod_vpk
                && let Some((_, mod_bytes)) = self.resolve_mod_override_bytes(stock_logical, vpk)?
            {
                let max_allowed = max_sfx_slot_payload_bytes(stem);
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

    /// Like [`Self::materialize_generation`], but reads unoverridden vanilla bytes on demand from
    /// `stock` when the plan was constructed with [`Self::build_lazy`].
    pub fn materialize_generation_with_stock(
        &self,
        gen_idx: u8,
        stock: &VpkArchive,
        mod_vpk: Option<&VpkArchive>,
    ) -> Result<(BTreeMap<String, Vec<u8>>, usize)> {
        let eff_gen = gen_idx % self.num_gens.max(1);
        let mut out = BTreeMap::new();
        let mut modded_count = 0usize;

        for (stock_logical, stem) in &self.stock_to_slot_stem {
            let slot_path_c = format!("sounds/glamour/{}/r{eff_gen}/{stem}_c", self.slug);
            if let Some(vpk) = mod_vpk
                && let Some((_, mod_bytes)) = self.resolve_mod_override_bytes(stock_logical, vpk)?
            {
                let max_allowed = max_sfx_slot_payload_bytes(stem);
                if mod_bytes.len() <= max_allowed {
                    out.insert(slot_path_c, mod_bytes);
                    modded_count += 1;
                    continue;
                }
            }
            if let Some(vanilla) = self.vanilla_by_stem.get(stem) {
                out.insert(slot_path_c, vanilla.clone());
            } else if let Some(vanilla_path) = self.stem_to_stock_c.get(stem) {
                out.insert(slot_path_c, stock.read_entry(vanilla_path)?);
            }
        }
        Ok((out, modded_count))
    }
}

/// Maximum raw `.vsnd_c` payload length that fits inside `stem`'s slot tier with room for
/// `align_vrf_file_size_256` (up to 255 bytes of zero padding before streaming audio data).
fn max_sfx_slot_payload_bytes(stem: &str) -> usize {
    let slot_cap = if stem.starts_with("sfx_sm_") {
        SLOT_SFX_SM_SIZE as usize
    } else {
        SLOT_SFX_LG_SIZE as usize
    };
    slot_cap.saturating_sub(VRF_ALIGN_HEADROOM)
}

/// Strips a seasonal event suffix (optionally followed by `_NN` digits) from a stock `.vsnd`
/// logical path so legacy hero audio mods overriding the base cue continue to work during
/// Valve holiday events (e.g. `..._lp_holidays_01.vsnd` -> `..._lp.vsnd`).
pub(crate) fn seasonal_base_logical_path(stock_logical: &str) -> Option<String> {
    let stem = stock_logical.strip_suffix(".vsnd")?;
    let trimmed = match stem.rsplit_once('_') {
        Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => stem,
    };
    const SEASONAL_SUFFIXES: &[&str] = &[
        "_holidays",
        "_holiday",
        "_xmas",
        "_christmas",
        "_winter",
        "_halloween",
    ];
    for suffix in SEASONAL_SUFFIXES {
        if let Some(base) = trimmed.strip_suffix(suffix)
            && !base.is_empty()
            && !base.ends_with('/')
        {
            return Some(format!("{base}.vsnd"));
        }
    }
    None
}

fn kv3_op(fields: &[(&str, &str)]) -> Kv3Node {
    Kv3Node::object(
        fields
            .iter()
            .map(|(k, v)| ((*k).to_string(), Kv3Node::string(*v)))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv3_ast::Kv3Document;
    use crate::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};
    use crate::vrf::{RESOURCE_HEADER_VERSION, VrfBlock};

    fn mk_vpk(files: &[(&str, &[u8])]) -> VpkArchive {
        let mut inline = Vec::new();
        let mut specs = Vec::new();
        for &(p, b) in files {
            let off = inline.len() as u32;
            inline.extend_from_slice(b);
            specs.push(VpkDirSpec {
                path: p.into(),
                crc32: crc32(b),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: off,
                entry_length: b.len() as u32,
            });
        }
        VpkArchive::from_bytes(build_vpk_v2_dir(&specs, &inline).unwrap()).unwrap()
    }

    #[test]
    fn seasonal_base_logical_path_parses_holiday_variants() {
        assert_eq!(
            seasonal_base_logical_path(
                "sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp_holidays_01.vsnd"
            )
            .as_deref(),
            Some("sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp.vsnd")
        );
        assert_eq!(
            seasonal_base_logical_path("sounds/abilities/foo/cast_xmas.vsnd").as_deref(),
            Some("sounds/abilities/foo/cast.vsnd")
        );
        assert_eq!(
            seasonal_base_logical_path("sounds/abilities/foo/cast_01.vsnd"),
            None
        );
        assert_eq!(
            seasonal_base_logical_path("sounds/abilities/foo/_holidays_01.vsnd"),
            None
        );
    }

    #[test]
    fn seasonal_holiday_slots_fall_back_to_base_cue_override() {
        let se_doc = Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root: Kv3Node::object(vec![(
                "Drifter.Terror.Victim.Active".into(),
                Kv3Node::object(vec![(
                    "vsnd_files".into(),
                    Kv3Node::array(vec![
                        Kv3Node::string(
                            "sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp_holidays_01.vsnd",
                        ),
                        Kv3Node::string(
                            "sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp_holidays_02.vsnd",
                        ),
                    ]),
                )]),
            )]),
        };
        let se_vrf = VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"DATA",
                data: se_doc.serialize(false).unwrap(),
            }],
            trailing_data: Vec::new(),
        }
        .serialize()
        .unwrap();

        let stock = mk_vpk(&[
            ("soundevents/hero/drifter.vsndevts_c", &se_vrf),
            (
                "sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp_holidays_01.vsnd_c",
                b"STOCK_HOL_1",
            ),
            (
                "sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp_holidays_02.vsnd_c",
                b"STOCK_HOL_2",
            ),
        ]);

        let plan =
            HeroSoundSlotPlan::build(&stock, "drifter", "soundevents/hero/drifter.vsndevts_c", 2)
                .unwrap();

        // Legacy mod overriding only the base non-holiday cue should populate both holiday slots.
        let legacy_mod = mk_vpk(&[(
            "sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp.vsnd_c",
            b"MOD_WHISTLE",
        )]);
        let (overrides, count) = plan.materialize_mod_overrides(0, &legacy_mod).unwrap();
        assert_eq!(count, 2);
        assert_eq!(overrides.len(), 2);
        assert!(overrides.values().all(|v| v.as_slice() == b"MOD_WHISTLE"));

        // Exact seasonal override takes precedence over base cue fallback.
        let mixed_mod = mk_vpk(&[
            (
                "sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp.vsnd_c",
                b"MOD_BASE",
            ),
            (
                "sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp_holidays_01.vsnd_c",
                b"MOD_HOL_1",
            ),
        ]);
        let (mixed, count2) = plan.materialize_mod_overrides(0, &mixed_mod).unwrap();
        assert_eq!(count2, 2);
        let hol1_stem = plan
            .stock_to_slot_stem
            .get("sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp_holidays_01.vsnd")
            .unwrap();
        let hol2_stem = plan
            .stock_to_slot_stem
            .get("sounds/abilities/drifter/a4/drifter_terror_victim_mod_lp_holidays_02.vsnd")
            .unwrap();
        assert_eq!(
            mixed
                .get(&format!("sounds/glamour/drifter/r0/{hol1_stem}_c"))
                .unwrap()
                .as_slice(),
            b"MOD_HOL_1"
        );
        assert_eq!(
            mixed
                .get(&format!("sounds/glamour/drifter/r0/{hol2_stem}_c"))
                .unwrap()
                .as_slice(),
            b"MOD_BASE"
        );
    }

    #[test]
    fn sound_switch_enforces_256_byte_vrf_alignment_headroom() {
        use crate::remap::SLOT_SFX_LG_COUNT;

        // Fill all 16 large slots plus 1 extra cue so the smallest cue lands in `sfx_sm_000.vsnd`.
        let mut events = Vec::new();
        let mut stock_blobs: Vec<(String, Vec<u8>)> = Vec::new();
        for i in 0..=SLOT_SFX_LG_COUNT {
            let logical = format!("sounds/abilities/atlas/cue_{i:02}.vsnd");
            let compiled = format!("{logical}_c");
            events.push((
                format!("Hero_Atlas.Cue{i:02}"),
                Kv3Node::object(vec![("vsnd_files".into(), Kv3Node::string(logical))]),
            ));
            let len = if i < SLOT_SFX_LG_COUNT { 4096 } else { 64 };
            stock_blobs.push((compiled, vec![0x11u8; len]));
        }
        let se_doc = Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root: Kv3Node::object(events),
        };
        let se_vrf = VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"DATA",
                data: se_doc.serialize(false).unwrap(),
            }],
            trailing_data: Vec::new(),
        }
        .serialize()
        .unwrap();

        let mut stock_entries: Vec<(&str, &[u8])> =
            vec![("soundevents/hero/abrams.vsndevts_c", &se_vrf)];
        for (p, b) in &stock_blobs {
            stock_entries.push((p.as_str(), b.as_slice()));
        }
        let stock = mk_vpk(&stock_entries);
        let plan =
            HeroSoundSlotPlan::build(&stock, "atlas", "soundevents/hero/abrams.vsndevts_c", 2)
                .unwrap();

        let sm_logical = format!("sounds/abilities/atlas/cue_{SLOT_SFX_LG_COUNT:02}.vsnd");
        let sm_compiled = format!("{sm_logical}_c");
        let stem = plan.stock_to_slot_stem.get(&sm_logical).unwrap();
        assert!(
            stem.starts_with("sfx_sm_"),
            "expected small SFX slot for smallest cue, got {stem}"
        );

        let sm_max = (SLOT_SFX_SM_SIZE as usize) - VRF_ALIGN_HEADROOM;

        // 1. Within 255 bytes of SLOT_SFX_SM_SIZE -> skipped as oversized (prevents align_vrf_file_size_256 overflow).
        let near_cap_bytes = vec![0xAAu8; SLOT_SFX_SM_SIZE as usize - 100];
        let near_mod = mk_vpk(&[(sm_compiled.as_str(), &near_cap_bytes)]);
        let detailed_near = plan.materialize_mod_overrides_detailed(0, &near_mod).unwrap();
        assert_eq!(detailed_near.modded_count, 0);
        assert_eq!(detailed_near.skipped_oversized.len(), 1);
        assert_eq!(detailed_near.skipped_oversized[0].1, near_cap_bytes.len());
        assert_eq!(detailed_near.skipped_oversized[0].2, sm_max);

        // 2. Exactly SLOT_SFX_SM_SIZE - VRF_ALIGN_HEADROOM -> accepted!
        let exact_fit_bytes = vec![0xBBu8; sm_max];
        let fit_mod = mk_vpk(&[(sm_compiled.as_str(), &exact_fit_bytes)]);
        let detailed_fit = plan.materialize_mod_overrides_detailed(0, &fit_mod).unwrap();
        assert_eq!(detailed_fit.modded_count, 1);
        assert!(detailed_fit.skipped_oversized.is_empty());
    }

    #[test]
    fn sound_slot_plan_normalizes_compiled_vsnd_c_paths() {
        let se_doc = Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root: Kv3Node::object(vec![(
                "Hero.Cast".into(),
                Kv3Node::object(vec![(
                    "vsnd_files".into(),
                    Kv3Node::string("sounds/abilities/atlas/cast.vsnd_c"),
                )]),
            )]),
        };
        let se_vrf = VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"DATA",
                data: se_doc.serialize(false).unwrap(),
            }],
            trailing_data: Vec::new(),
        }
        .serialize()
        .unwrap();
        let stock = mk_vpk(&[
            ("soundevents/hero/abrams.vsndevts_c", &se_vrf),
            ("sounds/abilities/atlas/cast.vsnd_c", &[0x11u8; 256]),
        ]);
        let plan =
            HeroSoundSlotPlan::build(&stock, "atlas", "soundevents/hero/abrams.vsndevts_c", 2)
                .unwrap();
        assert!(
            plan.stock_to_slot_stem
                .contains_key("sounds/abilities/atlas/cast.vsnd")
        );
        let mod_vpk = mk_vpk(&[("sounds/abilities/atlas/cast.vsnd_c", &[0x22u8; 256])]);
        let detailed = plan.materialize_mod_overrides_detailed(0, &mod_vpk).unwrap();
        assert_eq!(detailed.modded_count, 1);
    }
}
