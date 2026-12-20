//! Dynamic ConVar-driven Source 2 Sound Operator Stack & multi-generation hero soundevent builder.
//!
//! Patches `soundstacks/soundstack_citadel_8track_parameters.vsndstck_c` to read an unused,
//! non-cheat numeric ConVar (`citadel_fake_number_of_games_played`) via `convar_get` and switch
//! the enabled tracks between four paths, so cached clips from a previous generation can be
//! replaced without changing the event script mid-match.

use std::collections::{BTreeMap, HashMap};

use crate::hero_catalog::{HeroCatalog, is_shared_global_asset};
use crate::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use crate::remap::{
    NUM_SFX_ROTATING_GENS, NUM_VO_ROTATING_GENS, SLOT_SFX_LG_COUNT, SLOT_SFX_LG_SIZE,
    SLOT_SFX_SM_COUNT, SLOT_SFX_SM_SIZE, SLOT_VO_LG_COUNT, SLOT_VO_LG_SIZE, SLOT_VO_SM_COUNT,
    SLOT_VO_SM_SIZE, VRF_ALIGN_HEADROOM,
};
use crate::vpk::{MAX_UNTRUSTED_VPK_BYTES, VpkArchive, normalize_path};
use crate::vrf::VrfResource;
use crate::{Error, Result};

pub const EIGHT_TRACK_SOUNDSTACK_PATH: &str =
    "soundstacks/soundstack_citadel_8track_parameters.vsndstck_c";
pub const SOUND_GEN_CONVAR: &str = "citadel_fake_number_of_games_played";

// `citadel_weapons` assigns tracks 2–5 to low ammo, tail, interior tail and last shot.
// Other hero events can use the scoped track_2/track_3 fields for movement and abilities.
const TRACK_SUFFIXES: [&str; 5] = ["", "_t2", "_t3", "_t4", "_t5"];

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

    for suffix in TRACK_SUFFIXES {
        pub_vars.set_field(
            format!("vsnd_convar_enable{suffix}"),
            Kv3Node::object(vec![
                ("data_type".into(), Kv3Node::string("bool")),
                ("value".into(), Kv3Node::string("false")),
            ]),
        )?;
        for gen_idx in 0..NUM_SFX_ROTATING_GENS {
            pub_vars.set_field(
                format!("vsnd_files_r{gen_idx}{suffix}"),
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
    let mut injected_ops = vec![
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

    // The stock secondary imports auto-connect to @public.track_N. Keep that binding
    // unless this specific track opted in. Leave unfamiliar/custom imports untouched.
    for (index, suffix) in TRACK_SUFFIXES.into_iter().enumerate().skip(1) {
        let track = index + 1;
        let name = format!("track{track}_parameters");
        let scope = format!("track_{track}");
        let Some(op) = operators.iter_mut().find(|op| {
            op.get("name").and_then(Kv3Node::as_str) == Some(&name)
                && op.get("import_stack").and_then(Kv3Node::as_str)
                    == Some("citadel_track_shared_parameters")
                && op
                    .get("auto_connect_public_fields")
                    .and_then(Kv3Node::as_str)
                    == Some("true")
                && op.get("auto_connect_field_scope").and_then(Kv3Node::as_str) == Some(&scope)
                && op.get("operator_variables").is_none()
        }) else {
            continue;
        };
        let selected = format!("pick_track{track}_field");
        let final_field = format!("final_track{track}_field_name");
        injected_ops.push(kv3_op(&[
            ("name", &selected),
            ("operator", "math_string"),
            ("execute_once", "true"),
            ("apply", "add"),
            ("input1", "@pick_rN.output"),
            ("input2", suffix),
        ]));
        injected_ops.push(kv3_op(&[
            ("name", &final_field),
            ("operator", "ctrl_switch_string"),
            ("execute_once", "true"),
            (
                "input_switch",
                &format!("@public.vsnd_convar_enable{suffix}"),
            ),
            ("input1", &format!("@public.{scope}.vsnd_files_field_name")),
            ("input2", &format!("@{selected}.output_string")),
        ]));
        op.set_field(
            "operator_variables",
            Kv3Node::object(vec![(
                "vsnd_files_field_name".into(),
                kv3_op(&[
                    ("data_type", "string"),
                    ("value", &format!("@{final_field}.output")),
                ]),
            )]),
        )?;
    }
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
    /// Number of backing slot generations. Voice events read the active generation through r0.
    pub num_gens: u8,
    /// Compiled sound events loaded once at startup.
    pub compiled_soundevents: Vec<u8>,
    /// `stock_vsnd_logical` (e.g. `sounds/abilities/abrams/foo.vsnd`) -> slot stem (`sfx_sm_000.vsnd`).
    pub stock_to_slot_stem: BTreeMap<String, String>,
    /// Reverse lookup: `slot_stem` -> `stock_vsnd_c` path for lazy vanilla fallback reads.
    pub stem_to_stock_c: HashMap<String, String>,
    /// Optional eager vanilla bytes cache (populated lazily or on demand).
    pub vanilla_by_stem: HashMap<String, Vec<u8>>,
    /// The separately loaded voice script needs stable slots even before a peer joins.
    pub voice: Option<Box<HeroSoundSlotPlan>>,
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
        Self::build_internal(stock, slug, se_path_c, num_gens, false, None, false)
    }

    /// Leave borrowed cues from another hero's dedicated folder on their original paths.
    pub fn build_lazy_for_catalog(
        stock: &VpkArchive,
        catalog: &HeroCatalog,
        slug: &str,
        se_path_c: &str,
        num_gens: u8,
    ) -> Result<Self> {
        let mut plan = Self::build_internal(
            stock,
            slug,
            se_path_c,
            num_gens,
            false,
            Some(catalog),
            false,
        )?;
        // Keep the dynamic remapper for legacy voice scripts with no usable stock slots.
        if let Some(path) = catalog
            .get(slug)
            .and_then(|h| h.roots.vo_soundevents_c.as_deref())
            && let Ok(voice) = Self::build_internal(
                stock,
                slug,
                path,
                num_gens.min(NUM_VO_ROTATING_GENS),
                false,
                Some(catalog),
                true,
            )
            && !voice.stock_to_slot_stem.is_empty()
        {
            plan.voice = Some(Box::new(voice));
        }
        Ok(plan)
    }

    /// Builds a multi-generation `.vsndevts_c` for one hero and eagerly extracts vanilla fallback
    /// bytes for every `.vsnd_c` slot.
    pub fn build(
        stock: &VpkArchive,
        slug: &str,
        se_path_c: &str,
        num_gens: u8,
    ) -> Result<Self> {
        Self::build_internal(stock, slug, se_path_c, num_gens, true, None, false)
    }

    fn build_internal(
        stock: &VpkArchive,
        slug: &str,
        se_path_c: &str,
        num_gens: u8,
        eager_vanilla: bool,
        catalog: Option<&HeroCatalog>,
        is_voice: bool,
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

        // Pass 1 includes weapon tails, low-ammo/last-shot layers and secondary ability tracks.
        let mut unique_cues: Vec<(String, String, usize)> = Vec::new();
        let mut seen_cues: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut collect_cue = |logical_vsnd: &str| {
            let raw_norm = normalize_path(logical_vsnd);
            let norm = raw_norm.strip_suffix("_c").unwrap_or(&raw_norm).to_string();
            if !norm.ends_with(".vsnd") || !seen_cues.insert(norm.clone()) {
                return;
            }
            let compiled = format!("{norm}_c");
            if is_shared_global_asset(&compiled)
                || catalog
                    .is_some_and(|c| !c.owners_of(&compiled).iter().any(|owner| owner == slug))
            {
                return;
            }
            if let Some(entry) = stock.get(&compiled) {
                let stock_len = entry.preload.len() + entry.entry_length as usize;
                unique_cues.push((norm, compiled, stock_len));
            }
        };

        if let Some(events) = doc.root.as_object_mut() {
            for (_, ev_node) in events.iter() {
                for (key, field) in ev_node.as_object().unwrap_or_default() {
                    if !is_cue_field(key) {
                        continue;
                    }
                    match &field.value {
                        Kv3Value::String(s) => collect_cue(s),
                        Kv3Value::Array(items) => {
                            for s in items.iter().filter_map(Kv3Node::as_str) {
                                collect_cue(s);
                            }
                        }
                        _ => {}
                    }
                }
            }

            // Allocate large slots to oversized stock clips first, then loops and the
            // largest remaining clips. The same cue must keep its slot across mod swaps.
            let mut register_slot = |norm: String, compiled: String, stem: String| -> Result<()> {
                stock_to_slot_stem.insert(norm, stem.clone());
                stem_to_stock_c.insert(stem.clone(), compiled.clone());
                if eager_vanilla {
                    vanilla_by_stem.insert(stem, stock.read_entry(&compiled)?);
                }
                Ok(())
            };

            let (prefix, sm_size, sm_count, lg_size, lg_count) = if is_voice {
                (
                    "vo",
                    SLOT_VO_SM_SIZE,
                    SLOT_VO_SM_COUNT,
                    SLOT_VO_LG_SIZE,
                    SLOT_VO_LG_COUNT,
                )
            } else {
                (
                    "sfx",
                    SLOT_SFX_SM_SIZE,
                    SLOT_SFX_SM_COUNT,
                    SLOT_SFX_LG_SIZE,
                    SLOT_SFX_LG_COUNT,
                )
            };
            let sm_max_aligned = (sm_size as usize).saturating_sub(VRF_ALIGN_HEADROOM);
            let lg_max_aligned = (lg_size as usize).saturating_sub(VRF_ALIGN_HEADROOM);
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

            for (norm, compiled, stock_len) in
                must_large.into_iter().chain(loop_cues).chain(regular_cues)
            {
                let stem = if stock_len <= lg_max_aligned && next_lg < lg_count {
                    let s = format!("{prefix}_lg_{next_lg:02}.vsnd");
                    next_lg += 1;
                    s
                } else if stock_len <= sm_max_aligned && next_sm < sm_count {
                    let s = format!("{prefix}_sm_{next_sm:03}.vsnd");
                    next_sm += 1;
                    s
                } else {
                    continue;
                };
                register_slot(norm, compiled, stem)?;
            }

            // Keep each named field on r0 as a fallback when a stack reads it directly.
            let remap_field = |field: &mut Kv3Node, generation: u8| {
                let items = match &mut field.value {
                    Kv3Value::Array(items) => items.as_mut_slice(),
                    _ => std::slice::from_mut(field),
                };
                let mut mapped = false;
                for item in items {
                    let Kv3Value::String(path) = &mut item.value else {
                        continue;
                    };
                    let norm = normalize_path(path);
                    if let Some(stem) =
                        stock_to_slot_stem.get(norm.strip_suffix("_c").unwrap_or(&norm))
                    {
                        *path = format!("sounds/glamour/{slug}/r{generation}/{stem}");
                        mapped = true;
                    }
                }
                mapped
            };
            for (_, ev_node) in events.iter_mut() {
                let primary = if ev_node.get("vsnd_files").is_some() {
                    "vsnd_files"
                } else {
                    "vsnd_files_track_01"
                };
                let Some(fields) = ev_node.as_object_mut() else {
                    continue;
                };
                let mut tracks: [Option<Kv3Node>; TRACK_SUFFIXES.len()] = Default::default();
                for (name, field) in fields {
                    let track = match name.as_str() {
                        // A second path for every voice line overflows the 131,072-symbol
                        // startup table. The VFS resolves stable r0 slots to the active VO layer.
                        key if is_voice && is_cue_field(key) => {
                            remap_field(field, 0);
                            continue;
                        }
                        key if key == primary => 1,
                        "vsnd_files_low_ammo" | "track_2.track_vsnd_files" => 2,
                        "vsnd_files_tail" | "track_3.track_vsnd_files" => 3,
                        "vsnd_files_tail_interior" => 4,
                        "vsnd_files_last_shot" => 5,
                        key if is_cue_field(key) => {
                            remap_field(field, 0);
                            continue;
                        }
                        _ => continue,
                    };
                    let original = field.clone();
                    if remap_field(field, 0) {
                        tracks[track - 1] = Some(original);
                    }
                }
                for (suffix, original) in TRACK_SUFFIXES.into_iter().zip(tracks) {
                    let Some(original) = original else { continue };
                    ev_node
                        .set_field(format!("vsnd_convar_enable{suffix}"), Kv3Node::bool(true))?;
                    for g in 0..NUM_SFX_ROTATING_GENS {
                        let mut field = original.clone();
                        remap_field(&mut field, g % num_gens);
                        ev_node.set_field(format!("vsnd_files_r{g}{suffix}"), field)?;
                    }
                }
            }
        }

        // Some stock events still name retired cues. Prefer the matching alternate
        // in the same folder, then the stock silent clip for an absent resource.
        if stock.contains("sounds/common/null.vsnd_c") {
            let mut missing = HashMap::new();
            for value in doc.collect_strings() {
                let path = normalize_path(&value);
                let logical = path.trim_end_matches("_c");
                if logical.starts_with("sounds/glamour/") || !logical.ends_with(".vsnd")
                    || stock.contains(&format!("{logical}_c"))
                {
                    continue;
                }
                let alternate = format!("{}_alt_01.vsnd", logical.trim_end_matches(".vsnd"));
                let replacement = if stock.contains(&format!("{alternate}_c")) {
                    alternate
                } else {
                    "sounds/common/null.vsnd".to_owned()
                };
                missing.insert(path, replacement);
            }
            doc.rewrite_strings(&missing)?;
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
            voice: None,
        })
    }

    /// Produces a map of `sounds/glamour/<slug>/r<gen>/<stem>_c` -> `stock_vsnd_c` path
    /// for lazy vanilla fallback across all generations `0..num_gens`.
    pub fn lazy_vanilla_fallback_map(&self, num_gens: u8) -> HashMap<String, String> {
        let mut map = self
            .voice
            .as_ref()
            .map(|voice| voice.lazy_vanilla_fallback_map(num_gens.min(voice.num_gens)))
            .unwrap_or_default();
        map.reserve(self.stem_to_stock_c.len() * num_gens as usize);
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

    /// Resolve only the clips being validated, accounting for VO wrapping every two rotations.
    pub fn stock_sound_lookup(
        &self,
        gen_idx: u8,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> BTreeMap<String, String> {
        let mut lookup = BTreeMap::new();
        for plan in std::iter::once(self).chain(self.voice.as_deref()) {
            let generation = gen_idx % plan.num_gens.max(1);
            let prefix = format!("sounds/glamour/{}/r{generation}/", self.slug);
            for path in files.keys() {
                if let Some(stem) = path
                    .strip_prefix(&prefix)
                    .and_then(|p| p.strip_suffix("_c"))
                    && let Some(stock) = plan.stem_to_stock_c.get(stem)
                {
                    lookup.insert(path.clone(), stock.clone());
                }
            }
        }
        lookup
    }

    /// A mod may supply its own event script and keep its clips under custom filenames.
    /// Only use clips for an existing event and track. The stock event controls playback.
    fn event_clip_paths(&self, vpk: &VpkArchive) -> Result<HashMap<String, String>> {
        fn events(raw: &[u8]) -> Result<Kv3Document> {
            let vrf = VrfResource::parse(raw)?;
            let block = vrf
                .blocks
                .iter()
                .find(|b| &b.tag == b"DATA")
                .ok_or_else(|| Error::InvalidVrf("soundevent missing DATA block".into()))?;
            Kv3Document::parse(&block.data)
        }
        fn cues(field: &Kv3Node) -> &[Kv3Node] {
            match &field.value {
                Kv3Value::Array(items) => items,
                _ => std::slice::from_ref(field),
            }
        }

        let mut paths = HashMap::new();
        if !vpk.contains(&self.soundevents_path_c) {
            return Ok(paths);
        }
        let custom = events(&vpk.read_entry(&self.soundevents_path_c)?)?;
        if custom.has_duplicate_keys() {
            return Err(Error::InvalidKv3("duplicate soundevent keys".into()));
        }
        let stock = events(&self.compiled_soundevents)?;
        let by_name: HashMap<_, _> = stock
            .root
            .as_object()
            .unwrap_or_default()
            .iter()
            .map(|(name, event)| (name.to_ascii_lowercase(), event))
            .collect();
        let prefix = format!("sounds/glamour/{}/r0/", self.slug);
        for (name, event) in custom.root.as_object().unwrap_or_default() {
            let Some(original) = by_name.get(&name.to_ascii_lowercase()) else {
                continue;
            };
            for (key, field) in event.as_object().unwrap_or_default() {
                if !is_cue_field(key) || key.starts_with("vsnd_files_r") {
                    continue;
                }
                let Some(targets) = original.get(key).map(cues) else {
                    continue;
                };
                let sources = cues(field);
                for (index, target) in targets.iter().enumerate() {
                    let Some(stem) = target.as_str().and_then(|s| s.strip_prefix(&prefix)) else {
                        continue;
                    };
                    let source_index = if sources.len() == 1 { 0 } else { index };
                    let Some(source) = sources.get(source_index).and_then(Kv3Node::as_str) else {
                        continue;
                    };
                    let path = normalize_path(source);
                    let logical = path.strip_suffix("_c").unwrap_or(&path);
                    if !logical.starts_with("sounds/")
                        || !logical.ends_with(".vsnd")
                        || logical.starts_with("sounds/glamour/")
                        || is_shared_global_asset(logical)
                        || logical.contains("..")
                        || logical.contains(':')
                    {
                        continue;
                    }
                    let compiled = format!("{logical}_c");
                    if vpk.contains(&compiled) {
                        paths.entry(stem.to_string()).or_insert(compiled);
                    }
                }
            }
        }
        Ok(paths)
    }

    pub fn exportable_paths(&self, vpk: &VpkArchive) -> std::collections::HashSet<String> {
        let mut paths = std::collections::HashSet::new();
        for plan in std::iter::once(self).chain(self.voice.as_deref()) {
            let redirects = plan.event_clip_paths(vpk).unwrap_or_default();
            for (logical, stem) in &plan.stock_to_slot_stem {
                let direct = &plan.stem_to_stock_c[stem];
                if vpk.contains(direct) {
                    paths.insert(direct.clone());
                } else if let Some(path) = redirects.get(stem).filter(|p| vpk.contains(p)) {
                    paths.insert(plan.soundevents_path_c.clone());
                    paths.insert(path.clone());
                } else if let Some(base) = seasonal_base_logical_path(logical)
                    && !plan.stock_to_slot_stem.contains_key(&base)
                {
                    paths.insert(format!("{base}_c"));
                }
            }
        }
        paths
    }

    /// Materialize overridden clips only. Preserve exact-path priority over event redirects
    /// and the legacy base cue fallback for Valve's seasonal variants.
    pub fn materialize_mod_overrides_detailed(
        &self,
        gen_idx: u8,
        mod_vpk: &VpkArchive,
    ) -> Result<MaterializedSoundOverrides> {
        let mut out = MaterializedSoundOverrides::default();
        let mut alias_bytes = 0usize;
        let mut event_error = None;
        for plan in std::iter::once(self).chain(self.voice.as_deref()) {
            let eff_gen = gen_idx % plan.num_gens.max(1);
            // Never serve a mod's script. If it cannot be parsed, direct clip replacements
            // still work against the trusted stock script and get validated independently.
            let redirects = plan.event_clip_paths(mod_vpk).unwrap_or_else(|error| {
                event_error = Some(error);
                HashMap::new()
            });
            for (logical, stem) in &plan.stock_to_slot_stem {
                let stock_c = &plan.stem_to_stock_c[stem];
                let entry = mod_vpk
                    .entries
                    .get(stock_c)
                    .or_else(|| redirects.get(stem).and_then(|p| mod_vpk.entries.get(p)))
                    .or_else(|| {
                        let base = seasonal_base_logical_path(logical)?;
                        if plan.stock_to_slot_stem.contains_key(&base) {
                            return None;
                        }
                        mod_vpk.entries.get(&format!("{base}_c"))
                    });
                let Some(entry) = entry else { continue };
                let size = entry
                    .preload
                    .len()
                    .saturating_add(entry.entry_length as usize);
                let max_allowed = max_sound_slot_payload_bytes(stem);
                if size > max_allowed {
                    out.skipped_oversized
                        .push((entry.path.clone(), size, max_allowed));
                    continue;
                }
                // A tiny script can point thousands of events at a single clip.
                if entry.path != *stock_c {
                    alias_bytes = alias_bytes.saturating_add(size);
                    if alias_bytes > MAX_UNTRUSTED_VPK_BYTES {
                        return Err(Error::InvalidVpk(
                            "expanded soundevent aliases exceed size cap".into(),
                        ));
                    }
                }
                let slot = format!("sounds/glamour/{}/r{eff_gen}/{stem}_c", self.slug);
                out.files.insert(slot, mod_vpk.read_entry(&entry.path)?);
                out.modded_count += 1;
            }
        }
        if out.files.is_empty()
            && let Some(error) = event_error
        {
            return Err(error);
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
        if self.voice.is_some()
            || (!self.stem_to_stock_c.is_empty() && self.vanilla_by_stem.is_empty())
        {
            return Err(Error::InvalidVpk(format!(
                "HeroSoundSlotPlan for '{}' was built lazily without cached vanilla bytes; use build(), materialize_mod_overrides(), or materialize_generation_with_stock()",
                self.slug
            )));
        }
        self.materialize_with_fallback(gen_idx, None, mod_vpk)
    }

    /// Like [`Self::materialize_generation`], but reads unoverridden vanilla bytes on demand from
    /// `stock` when the plan was constructed with [`Self::build_lazy`].
    pub fn materialize_generation_with_stock(
        &self,
        gen_idx: u8,
        stock: &VpkArchive,
        mod_vpk: Option<&VpkArchive>,
    ) -> Result<(BTreeMap<String, Vec<u8>>, usize)> {
        self.materialize_with_fallback(gen_idx, Some(stock), mod_vpk)
    }

    fn materialize_with_fallback(
        &self,
        gen_idx: u8,
        stock: Option<&VpkArchive>,
        mod_vpk: Option<&VpkArchive>,
    ) -> Result<(BTreeMap<String, Vec<u8>>, usize)> {
        let (mut out, modded_count) = if let Some(vpk) = mod_vpk {
            self.materialize_mod_overrides(gen_idx, vpk)?
        } else {
            (BTreeMap::new(), 0)
        };
        for plan in std::iter::once(self).chain(self.voice.as_deref()) {
            let eff_gen = gen_idx % plan.num_gens.max(1);
            for (stem, vanilla_path) in &plan.stem_to_stock_c {
                let slot = format!("sounds/glamour/{}/r{eff_gen}/{stem}_c", self.slug);
                if let std::collections::btree_map::Entry::Vacant(entry) = out.entry(slot) {
                    if let Some(vanilla) = plan.vanilla_by_stem.get(stem) {
                        entry.insert(vanilla.clone());
                    } else if let Some(stock) = stock {
                        entry.insert(stock.read_entry(vanilla_path)?);
                    }
                }
            }
        }
        Ok((out, modded_count))
    }
}

fn is_cue_field(name: &str) -> bool {
    name == "vsnd_files" || name.starts_with("vsnd_files_") || name.ends_with(".track_vsnd_files")
}

/// Maximum raw `.vsnd_c` payload length that fits inside `stem`'s slot tier with room for
/// `align_vrf_file_size_256` (up to 255 bytes of zero padding before streaming audio data).
pub fn max_sound_slot_payload_bytes(path: &str) -> usize {
    let stem = path.rsplit('/').next().unwrap_or(path);
    let slot_cap = if stem.starts_with("vo_sm_") {
        SLOT_VO_SM_SIZE
    } else if stem.starts_with("vo_lg_") {
        SLOT_VO_LG_SIZE
    } else if stem.starts_with("sfx_lg_") {
        SLOT_SFX_LG_SIZE
    } else {
        SLOT_SFX_SM_SIZE
    };
    (slot_cap as usize).saturating_sub(VRF_ALIGN_HEADROOM)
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

    fn event_bytes(root: Kv3Node) -> Vec<u8> {
        VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"DATA",
                data: Kv3Document {
                    format_guid: [0; 16],
                    comp_method: 0,
                    root,
                }
                .serialize(false)
                .unwrap(),
            }],
            trailing_data: Vec::new(),
        }
        .serialize()
        .unwrap()
    }

    #[test]
    fn retired_cues_use_existing_alternate_or_silence_on_every_track() {
        let path = "soundevents/hero/atlas.vsndevts_c";
        let cues = Kv3Node::array(vec![
            Kv3Node::string("sounds/weapons/atlas/fire.vsnd"),
            Kv3Node::string("sounds/weapons/atlas/old.vsnd_c"),
            Kv3Node::string("sounds/weapons/atlas/removed.vsnd"),
        ]);
        let events = event_bytes(Kv3Node::object(vec![(
            "Weapon".into(),
            Kv3Node::object(vec![("vsnd_files".into(), cues)]),
        )]));
        let stock = mk_vpk(&[
            (path, &events),
            ("sounds/weapons/atlas/fire.vsnd_c", b"fire"),
            ("sounds/weapons/atlas/old_alt_01.vsnd_c", b"alternate"),
            ("sounds/common/null.vsnd_c", b"silence"),
        ]);
        let plan = HeroSoundSlotPlan::build_lazy(&stock, "atlas", path, 4).unwrap();
        let fallback = plan.lazy_vanilla_fallback_map(4);
        let vrf = VrfResource::parse(&plan.compiled_soundevents).unwrap();
        let doc = Kv3Document::parse(&vrf.blocks[0].data).unwrap();
        let weapon = doc.root.get("Weapon").unwrap();
        for field in ["vsnd_files", "vsnd_files_r0", "vsnd_files_r1", "vsnd_files_r2", "vsnd_files_r3"] {
            let Kv3Value::Array(items) = &weapon.get(field).unwrap().value else {
                panic!("expected cue list for {field}");
            };
            assert_eq!(items[1].as_str(), Some("sounds/weapons/atlas/old_alt_01.vsnd"));
            assert_eq!(items[2].as_str(), Some("sounds/common/null.vsnd"));
            for item in items {
                let clip = format!("{}_c", item.as_str().unwrap());
                assert!(stock.contains(fallback.get(&clip).unwrap_or(&clip)), "{field} has missing clip {clip}");
            }
        }
    }

    #[test]
    fn secondary_tracks_keep_their_own_cues_and_respect_catalog_ownership() {
        let primary = "sounds/weapons/atlas/fire.vsnd";
        let tail = "sounds/weapons/atlas/tail.vsnd";
        let other = "sounds/weapons/warden/fire.vsnd";
        let global = "sounds/music/theme.vsnd";
        let layer = "sounds/abilities/atlas/secondary.vsnd";
        let mut tails = Kv3Node::array(vec![
            Kv3Node::string(format!("{tail}_c")),
            Kv3Node::string(other),
            Kv3Node::string(global),
        ]);
        tails.flag = 1;
        tails.as_array_mut().unwrap()[0].flag = 2;
        let root = Kv3Node::object(vec![
            (
                "Weapon".into(),
                Kv3Node::object(vec![
                    ("vsnd_files".into(), Kv3Node::string(primary)),
                    ("vsnd_files_tail".into(), tails),
                    ("vsnd_files_tail_interior".into(), Kv3Node::string(tail)),
                    ("vsnd_files_low_ammo".into(), Kv3Node::string(tail)),
                    ("vsnd_files_last_shot".into(), Kv3Node::string(tail)),
                ]),
            ),
            (
                "LayerOnly".into(),
                Kv3Node::object(vec![(
                    "track_2.track_vsnd_files".into(),
                    Kv3Node::string(layer),
                )]),
            ),
        ]);
        let events = event_bytes(root);
        let se_path = "soundevents/hero/atlas.vsndevts_c";
        let stock = mk_vpk(&[
            (se_path, &events),
            (&format!("{primary}_c"), b"fire"),
            (&format!("{tail}_c"), b"tail"),
            (&format!("{layer}_c"), b"layer"),
            (&format!("{other}_c"), b"warden"),
            (&format!("{global}_c"), b"music"),
        ]);
        let catalog = HeroCatalog {
            heroes: BTreeMap::new(),
            by_id: HashMap::new(),
            asset_owners: [primary, tail, layer, global, other]
                .into_iter()
                .map(|cue| {
                    let owner = if cue == other { "warden" } else { "atlas" };
                    (format!("{cue}_c"), [owner.to_owned()].into())
                })
                .collect(),
        };
        let plan = HeroSoundSlotPlan::build_lazy_for_catalog(&stock, &catalog, "atlas", se_path, 4)
            .unwrap();
        assert_eq!(plan.stock_to_slot_stem.len(), 3);
        let path = |cue: &str, g: u8| {
            format!("sounds/glamour/atlas/r{g}/{}", plan.stock_to_slot_stem[cue])
        };
        let vrf = VrfResource::parse(&plan.compiled_soundevents).unwrap();
        let doc = Kv3Document::parse(&vrf.blocks[0].data).unwrap();
        let weapon = doc.root.get("Weapon").unwrap();
        let tails = weapon.get("vsnd_files_tail").unwrap();
        assert_eq!(tails.flag, 1);
        let Kv3Value::Array(items) = &tails.value else {
            panic!("expected tail list")
        };
        assert_eq!(items[0].flag, 2);
        assert_eq!(items[0].as_str().unwrap(), path(tail, 0));
        assert_eq!(items[1].as_str(), Some(other));
        assert_eq!(items[2].as_str(), Some(global));
        for name in ["vsnd_files_low_ammo", "vsnd_files_last_shot"] {
            assert_eq!(weapon.get(name).unwrap().as_str().unwrap(), path(tail, 0));
        }
        let secondary = doc.root.get("LayerOnly").unwrap();
        assert!(secondary.get("vsnd_convar_enable").is_none());
        assert_eq!(
            secondary.get("vsnd_convar_enable_t2"),
            Some(&Kv3Node::bool(true))
        );
        assert!(secondary.get("vsnd_convar_enable_t3").is_none());
        assert_eq!(
            secondary
                .get("track_2.track_vsnd_files")
                .unwrap()
                .as_str()
                .unwrap(),
            path(layer, 0)
        );
        let mods = mk_vpk(&[
            (&format!("{tail}_c"), b"new tail"),
            (&format!("{layer}_c"), b"new layer"),
            (&format!("{other}_c"), b"other"),
            (&format!("{global}_c"), b"global"),
        ]);
        let fallback = plan.lazy_vanilla_fallback_map(4);
        for generation in 0..4 {
            let key = format!("vsnd_files_r{generation}");
            assert_eq!(
                weapon.get(&key).unwrap().as_str().unwrap(),
                path(primary, generation)
            );
            let layer_key = format!("{key}_t2");
            assert_eq!(
                secondary.get(&layer_key).unwrap().as_str().unwrap(),
                path(layer, generation)
            );
            for track in [2, 4, 5] {
                let layer = weapon.get(&format!("{key}_t{track}")).unwrap();
                assert_eq!(layer.as_str().unwrap(), path(tail, generation));
            }
            let tail_layer = weapon.get(&format!("{key}_t3")).unwrap();
            let Kv3Value::Array(items) = &tail_layer.value else {
                panic!("expected tail list")
            };
            assert_eq!(items[0].as_str().unwrap(), path(tail, generation));
            assert_eq!(items[1].as_str(), Some(other));
            assert_eq!(items[2].as_str(), Some(global));
            let (files, count) = plan.materialize_mod_overrides(generation, &mods).unwrap();
            assert_eq!(count, 2);
            let tail_slot = format!("{}_c", path(tail, generation));
            assert_eq!(files[&tail_slot], b"new tail");
            assert_eq!(fallback[&tail_slot], format!("{tail}_c"));
            assert_eq!(
                files[&format!("{}_c", path(layer, generation))],
                b"new layer"
            );
        }
    }

    #[test]
    fn voice_slots_survive_pack_switches_and_follow_custom_event_clips() {
        use crate::hero_catalog::HeroInfo;
        use crate::remap::HeroRootPaths;

        let se_path = "soundevents/hero/atlas.vsndevts_c";
        let vo_path = "soundevents/vo/generated_vo_hero_atlas.vsndevts_c";
        let cast = "sounds/abilities/atlas/cast.vsnd";
        let first = "sounds/vo/atlas/first.vsnd";
        let second = "sounds/vo/atlas/second.vsnd";
        let event = |name: &str, path: &str| {
            (
                name.to_owned(),
                Kv3Node::object(vec![("vsnd_files".into(), Kv3Node::string(path))]),
            )
        };
        let stock = mk_vpk(&[
            (
                se_path,
                &event_bytes(Kv3Node::object(vec![event("Cast", cast)])),
            ),
            (
                vo_path,
                &event_bytes(Kv3Node::object(vec![
                    event("First", first),
                    event("Second", second),
                ])),
            ),
            (&format!("{cast}_c"), b"cast"),
            (&format!("{first}_c"), b"first"),
            (&format!("{second}_c"), b"second"),
        ]);
        let hero = HeroInfo {
            hero_id: 1,
            key: "hero_atlas".into(),
            slug: "atlas".into(),
            display_name: "Abrams".into(),
            portrait_image: None,
            dev_state: String::new(),
            roots: HeroRootPaths {
                slug: "atlas".into(),
                model_vmdl_c: None,
                hero_soundevents_c: Some(se_path.into()),
                vo_soundevents_c: Some(vo_path.into()),
            },
            dir_prefixes: vec!["sounds/abilities/atlas/".into(), "sounds/vo/atlas/".into()],
        };
        let catalog = HeroCatalog {
            heroes: BTreeMap::from([(hero.slug.clone(), hero)]),
            by_id: HashMap::new(),
            asset_owners: HashMap::new(),
        };
        let plan = HeroSoundSlotPlan::build_lazy_for_catalog(&stock, &catalog, "atlas", se_path, 4)
            .unwrap();
        let voice = plan.voice.as_ref().unwrap();
        let stem = &voice.stock_to_slot_stem[second];
        let root = VrfResource::parse(&voice.compiled_soundevents).unwrap();
        let doc = Kv3Document::parse(&root.blocks[0].data).unwrap();
        let line = doc.root.get("Second").unwrap();
        let fallbacks = plan.lazy_vanilla_fallback_map(4);
        let initial = mk_vpk(&[(&format!("{first}_c"), b"first mod")]);
        let broken = mk_vpk(&[(vo_path, b"invalid"), (&format!("{first}_c"), b"first mod")]);
        assert_eq!(
            plan.materialize_mod_overrides(0, &broken).unwrap(),
            plan.materialize_mod_overrides(0, &initial).unwrap()
        );
        assert!(
            plan.materialize_mod_overrides(0, &mk_vpk(&[(vo_path, b"invalid")]))
                .is_err()
        );
        let custom = "sounds/custom_pack/alt.vsnd";
        let edited_events = event_bytes(Kv3Node::object(vec![
            event("FIRST", "sounds/music/forbidden.vsnd"),
            event("second", custom),
            event("Unknown", custom),
        ]));
        let changed = mk_vpk(&[
            (vo_path, &edited_events),
            (&format!("{custom}_c"), b"second mod"),
            ("sounds/music/forbidden.vsnd_c", b"music"),
            (&format!("{cast}_c"), b"cast mod"),
        ]);
        let path = line.get("vsnd_files").unwrap().as_str().unwrap();
        assert_eq!(path, format!("sounds/glamour/atlas/r0/{stem}"));
        for g in 0..4 {
            assert!(line.get(&format!("vsnd_files_r{g}")).is_none());
            let slot = format!("sounds/glamour/atlas/r{}/{stem}_c", g % 2);
            assert_eq!(fallbacks[&slot], format!("{second}_c"));
            let (old, _) = plan.materialize_mod_overrides(g, &initial).unwrap();
            assert!(!old.contains_key(&slot));
            let (files, count) = plan.materialize_mod_overrides(g, &changed).unwrap();
            assert_eq!(count, 2);
            assert_eq!(files[&slot], b"second mod");
            assert!(!files.contains_key(vo_path));
            let lookup = plan.stock_sound_lookup(g, &files);
            assert_eq!(lookup[&slot], format!("{second}_c"));
            assert_eq!(lookup.len(), files.len());
            let (reverted, count) = plan
                .materialize_generation_with_stock(g, &stock, None)
                .unwrap();
            assert_eq!(count, 0);
            assert_eq!(reverted[&slot], b"second");
        }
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

        // Fill all large slots plus 1 extra cue so the smallest cue lands in `sfx_sm_000.vsnd`.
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
