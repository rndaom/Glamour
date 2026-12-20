//! Deterministic binary anti-cheat, anti-invisibility, and anti-ear-rape validator.
//!
//! Runs locally before serving any peer mod AND before uploading personal slices,
//! inspecting compiled Source 2 `.vmdl_c`, `.vmat_c`, `.vtex_c`, and `.vsnd_c` blocks
//! directly without external processes.

use std::collections::{BTreeMap, HashSet};

use glamour_vrf::hash::resource_id_hash;
use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use glamour_vrf::remap::{ACCESSORY_MODEL_SIZE, SLOT_MAT_SIZE, VRF_ALIGN_HEADROOM};
use glamour_vrf::vpk::{MAX_UNTRUSTED_VPK_BYTES, VpkArchive, crc32, normalize_path};
use glamour_vrf::vrf::VrfResource;

use crate::audio_cdr::{decode_and_verify_mp3, pcm16_windowed_peak_rms_dbfs};

#[derive(Debug, Clone)]
pub struct SafetyPolicy {
    /// Maximum total uncompressed size of a single hero bundle.
    pub max_bundle_bytes: usize,
    /// Minimum allowed height ratio vs. stock hero (blocks shrunken / invisible models).
    pub min_model_height_ratio: f32,
    /// Maximum allowed height ratio vs. stock hero (blocks giant wallhack beacons).
    pub max_model_height_ratio: f32,
    /// Maximum horizontal (X/Y) extent ratio vs. stock hero (blocks screen-blocking walls).
    pub max_model_horiz_ratio: f32,
    /// Minimum total vertex count across model draw calls (blocks empty invisible meshes).
    pub min_model_vertices: u64,
    /// Maximum total vertex count across model draw calls (blocks GPU/FPS-bomb crasher skins).
    pub max_model_vertices: u64,
    /// Maximum total draw calls across model scenes (blocks CPU drawcall-bomb crasher skins).
    pub max_model_drawcalls: usize,
    /// Minimum allowed material opacity scale (`g_flOpacityScale1`).
    pub min_material_opacity: f64,
    /// Maximum texture width or height (blocks crash textures).
    pub max_texture_dim: u16,
    /// Maximum estimated RGBA8+mips VRAM across all textures in a single hero bundle.
    pub max_total_vram_bytes: u64,
    /// Maximum allowed audio RMS loudness in dBFS (blocks ear-rape full-scale noise).
    pub max_audio_rms_dbfs: f64,
    /// Maximum allowed duration multiplier vs. stock cue (or absolute cap).
    pub max_audio_duration_ratio: f64,
    pub max_audio_duration_secs: f64,
    /// Maximum allowed duration for matched looping ability/ult cues (`m_nLoopStart >= 0`).
    pub max_loop_audio_duration_secs: f64,
}

impl Default for SafetyPolicy {
    fn default() -> Self {
        Self {
            max_bundle_bytes: MAX_UNTRUSTED_VPK_BYTES, // 160 MiB uncompressed hero slice (supports 4K skins)
            min_model_height_ratio: 0.55,
            max_model_height_ratio: 1.85,
            max_model_horiz_ratio: 2.50,
            min_model_vertices: 50,
            max_model_vertices: 2_500_000,
            max_model_drawcalls: 384,
            min_material_opacity: 0.35,
            max_texture_dim: 4096,
            max_total_vram_bytes: 192 * 1024 * 1024,
            max_audio_rms_dbfs: -2.5,
            max_audio_duration_ratio: 3.0,
            max_audio_duration_secs: 20.0,
            max_loop_audio_duration_secs: 65.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViolationKind {
    OversizedBundle,
    DisallowedAssetType,
    CorruptResource,
    UnexpectedVrfBlock,
    UnsafeRerlReference,
    ModelTooSmall,
    ModelTooLarge,
    ModelEmptyMesh,
    ModelTooComplex,
    ModelInvalidBuffer,
    MaterialNoZBuffer,
    MaterialTooTransparent,
    MaterialDisallowedShader,
    TextureInvalidDim,
    TextureCorruptPayload,
    TextureExcessiveVram,
    AudioInvalidContainer,
    AudioCorruptStream,
    AudioLoopMismatch,
    AudioTooLong,
    AudioTooLoud,
}

/// Safe surface/character shaders allowed on untrusted peer `.vmat_c` materials.
/// Blocks fullscreen/post-process/flashbang/tools/custom shaders.
const ALLOWED_HERO_SHADERS: &[&str] = &[
    "generic.vfx",
    "pbr.vfx",
    "citadel_character.vfx",
    "citadel_model.vfx",
    "citadel_hero.vfx",
    "citadel_hair.vfx",
    "citadel_eye.vfx",
    "citadel_glass.vfx",
    "citadel_overlay.vfx",
    "cosmic_veil.vfx",
    "black_unlit.vfx",
    "unlit.vfx",
    "luminaire.vfx",
    "complex.vfx",
    "simple.vfx",
    "vr_complex.vfx",
    "vr_simple.vfx",
    "csgo_character.vfx",
    "csgo_complex.vfx",
    "csgo_simple.vfx",
    "csgo_effects.vfx",
    "csgo_glass.vfx",
    "csgo_foliage.vfx",
    "cables.vfx",
    "zipline.vfx",
    "zipline2.vfx",
    "environment_simple.vfx",
    "environment_blend.vfx",
];

/// Sanitizes untrusted peer display text (`displayName`, `playerName`) before rendering
/// in Panorama UI: strips control characters, Unicode BiDi override/isolate controls,
/// and HTML/XML metacharacters (`<`, `>`, `&`, quotes, backticks, backslashes), and caps length.
pub fn sanitize_display_text(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(c, '<' | '>' | '&' | '"' | '\'' | '`' | '\\')
                && !is_bidi_control(c)
        })
        .take(max_chars)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Unnamed".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

#[derive(Debug, Clone)]
pub struct SafetyViolation {
    pub kind: ViolationKind,
    pub asset_path: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct SafetyReport {
    pub passed: bool,
    pub total_bytes: usize,
    pub checked_models: usize,
    pub checked_materials: usize,
    pub checked_textures: usize,
    pub checked_sounds: usize,
    pub violations: Vec<SafetyViolation>,
}

impl SafetyReport {
    fn push(&mut self, kind: ViolationKind, path: impl Into<String>, detail: impl Into<String>) {
        self.violations.push(SafetyViolation {
            kind,
            asset_path: path.into(),
            detail: detail.into(),
        });
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ModelBounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub total_vertices: u64,
    pub total_drawcalls: usize,
}

impl ModelBounds {
    pub fn height(&self) -> f32 {
        (self.max[2] - self.min[2]).max(0.0)
    }

    pub fn horiz_span(&self) -> f32 {
        let dx = (self.max[0] - self.min[0]).max(0.0);
        let dy = (self.max[1] - self.min[1]).max(0.0);
        dx.max(dy)
    }
}

pub(crate) fn is_safe_asset_path(path: &str) -> bool {
    path.len() <= 260
        && path.trim() == path
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|seg| !matches!(seg, "" | "." | ".."))
}

/// Validates a hero bundle's files against `policy` and optional stock reference baselines.
pub fn validate_hero_files(
    policy: &SafetyPolicy,
    files: &BTreeMap<String, Vec<u8>>,
    stock_model_bytes: Option<&[u8]>,
    stock_vpk: Option<&VpkArchive>,
    stock_sound_lookup: Option<&BTreeMap<String, String>>, // slot_path_c -> stock_vsnd_c
) -> SafetyReport {
    let mut report = SafetyReport::default();

    let total_bytes: usize = files
        .values()
        .fold(0usize, |acc, b| acc.saturating_add(b.len()));
    report.total_bytes = total_bytes;
    if total_bytes > policy.max_bundle_bytes {
        report.push(
            ViolationKind::OversizedBundle,
            "<bundle>",
            format!(
                "bundle size {} bytes exceeds {} byte limit",
                total_bytes, policy.max_bundle_bytes
            ),
        );
        report.passed = false;
        return report;
    }

    // Validate key hygiene, detect case-insensitive duplicates, and infer target hero slug.
    let mut normalized_keys: HashSet<String> = HashSet::with_capacity(files.len());
    let mut target_hero_slug: Option<String> = None;
    for path in files.keys() {
        let norm = normalize_path(path);
        if !is_safe_asset_path(path) {
            report.push(
                ViolationKind::UnsafeRerlReference,
                path,
                format!("bundle contains unsafe path key '{path}'"),
            );
        }
        if !normalized_keys.insert(norm.clone()) {
            report.push(
                ViolationKind::CorruptResource,
                path,
                format!("bundle contains duplicate normalized path '{norm}'"),
            );
        }
        if let Some(slug) = glamour_slot_hero_slug(&norm) {
            if let Some(existing) = &target_hero_slug {
                if existing != slug {
                    report.push(
                        ViolationKind::UnsafeRerlReference,
                        path,
                        format!(
                            "bundle mixes multiple Glamour hero slot namespaces ('{existing}' and '{slug}')"
                        ),
                    );
                }
            } else {
                target_hero_slug = Some(slug.to_string());
            }
        }
    }

    let stock_bounds = stock_model_bytes.and_then(|b| extract_model_bounds(b).ok());
    let mut total_vram_bytes: u64 = 0;
    let mut checked_stock_mats: HashSet<String> = HashSet::new();

    for (path, bytes) in files {
        let path_lower = normalize_path(path);
        let accessory = path_lower.starts_with("models/abilities/")
            || path_lower.starts_with("models/weapons/");
        if accessory && (path_lower.ends_with(".vmdl_c") || path_lower.ends_with(".vmat_c")) {
            let Some(entry) = stock_vpk.and_then(|vpk| vpk.get(&path_lower)) else {
                report.push(ViolationKind::UnsafeRerlReference, path, "Missing stock accessory");
                continue;
            };
            let default_slot = if path_lower.ends_with(".vmdl_c") {
                ACCESSORY_MODEL_SIZE
            } else {
                SLOT_MAT_SIZE
            };
            let stock_size = entry.entry_length as usize + entry.preload.len();
            if bytes.len() > stock_size.max(default_slot as usize - VRF_ALIGN_HEADROOM) {
                report.push(ViolationKind::OversizedBundle, path, "Accessory exceeds slot capacity");
                continue;
            }
        }
        if path_lower.ends_with(".vmdl_c") {
            report.checked_models += 1;
            validate_model(
                policy,
                path,
                bytes,
                stock_bounds,
                accessory,
                stock_vpk,
                target_hero_slug.as_deref(),
                &normalized_keys,
                &mut checked_stock_mats,
                &mut report,
            );
        } else if path_lower.ends_with(".vmesh_c") {
            report.checked_models += 1;
            validate_mesh(
                policy,
                path,
                bytes,
                stock_bounds,
                stock_vpk,
                target_hero_slug.as_deref(),
                &normalized_keys,
                &mut checked_stock_mats,
                &mut report,
            );
        } else if path_lower.ends_with(".vmat_c") {
            report.checked_materials += 1;
            validate_material(
                policy,
                path,
                bytes,
                stock_vpk,
                target_hero_slug.as_deref(),
                &normalized_keys,
                &mut report,
            );
        } else if path_lower.ends_with(".vtex_c") {
            report.checked_textures += 1;
            total_vram_bytes = total_vram_bytes.saturating_add(validate_texture(
                policy,
                path,
                bytes,
                &mut report,
            ));
        } else if path_lower.ends_with(".vsnd_c") {
            report.checked_sounds += 1;
            let stock_sound_bytes = stock_sound_lookup
                .and_then(|m| m.get(path).or_else(|| m.get(&path_lower)))
                .and_then(|stock_p| stock_vpk.and_then(|v| v.read_entry(stock_p).ok()));
            validate_sound(
                policy,
                path,
                bytes,
                stock_sound_bytes.as_deref(),
                stock_vpk,
                target_hero_slug.as_deref(),
                &normalized_keys,
                &mut report,
            );
        } else if path_lower.ends_with(".vsndevts_c") {
            validate_soundevents(
                path,
                bytes,
                stock_vpk,
                target_hero_slug.as_deref(),
                &normalized_keys,
                &mut report,
            );
        } else {
            report.push(
                ViolationKind::DisallowedAssetType,
                path,
                format!("disallowed asset type '{path}' in hero bundle"),
            );
        }
    }

    if total_vram_bytes > policy.max_total_vram_bytes {
        report.push(
            ViolationKind::TextureExcessiveVram,
            "<bundle>",
            format!(
                "estimated hero texture VRAM {} MiB exceeds {} MiB cap",
                total_vram_bytes / (1024 * 1024),
                policy.max_total_vram_bytes / (1024 * 1024)
            ),
        );
    }

    report.passed = report.violations.is_empty();
    report
}

fn validate_vrf_tags(path: &str, vrf: &VrfResource, allowed: &[[u8; 4]], report: &mut SafetyReport) {
    const SINGLETON_TAGS: &[[u8; 4]] = &[*b"DATA", *b"CTRL", *b"RERL", *b"INSG", *b"RED2"];
    let mut seen_singletons: HashSet<[u8; 4]> = HashSet::new();
    for blk in &vrf.blocks {
        if !allowed.contains(&blk.tag) {
            report.push(
                ViolationKind::UnexpectedVrfBlock,
                path,
                format!(
                    "disallowed VRF block tag '{}'",
                    String::from_utf8_lossy(&blk.tag)
                ),
            );
        }
        if SINGLETON_TAGS.contains(&blk.tag) && !seen_singletons.insert(blk.tag) {
            report.push(
                ViolationKind::UnexpectedVrfBlock,
                path,
                format!(
                    "duplicate singleton VRF block tag '{}'",
                    String::from_utf8_lossy(&blk.tag)
                ),
            );
        }
    }
}

fn glamour_slot_hero_slug(norm: &str) -> Option<&str> {
    let rest = norm
        .strip_prefix("models/glamour/")
        .or_else(|| norm.strip_prefix("sounds/glamour/"))?;
    let slug = rest.split('/').next()?;
    if slug.is_empty() { None } else { Some(slug) }
}

#[allow(clippy::too_many_arguments)]
fn validate_rerl(
    policy: &SafetyPolicy,
    path: &str,
    vrf: &VrfResource,
    stock_vpk: Option<&VpkArchive>,
    target_hero_slug: Option<&str>,
    bundle_keys: &HashSet<String>,
    mut checked_stock_mats: Option<&mut HashSet<String>>,
    report: &mut SafetyReport,
) {
    let entries = match vrf.rerl_entries() {
        Ok(e) => e,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return;
        }
    };
    let is_model_or_mesh = {
        let lower = normalize_path(path);
        lower.ends_with(".vmdl_c") || lower.ends_with(".vmesh_c")
    };
    if is_model_or_mesh && entries.iter().filter(|entry| {
        let norm = normalize_path(&entry.path);
        norm.ends_with(".vmat") || norm.ends_with(".vmat_c")
    }).count() > policy.max_model_drawcalls {
        report.push(ViolationKind::ModelTooComplex, path, "Material references exceed draw call limit");
        return;
    }
    for entry in entries {
        let raw = entry.path.as_str();
        let norm = normalize_path(raw);
        let stem = norm.strip_suffix("_c").unwrap_or(&norm);
        let is_stock_tagged_sound = norm.starts_with("scripts/tagged_sounds/")
            && stem.ends_with(".vdata")
            && stock_vpk
                .map(|s| s.contains(&format!("{stem}_c")))
                .unwrap_or(false);

        let unsafe_raw = raw.is_empty()
            || raw.trim() != raw
            || raw.chars().any(char::is_control)
            || raw.starts_with('/')
            || raw.ends_with('/')
            || raw.contains('\\')
            || raw.contains('\0')
            || raw.contains(':');

        if unsafe_raw
            || norm.is_empty()
            || norm.starts_with('/')
            || norm.ends_with('/')
            || norm.contains('\\')
            || norm.contains('\0')
            || norm.contains(':')
            || norm
                .split('/')
                .any(|seg| seg.is_empty() || seg == ".." || seg == ".")
            || norm.starts_with("panorama/")
            || norm.starts_with("maps/")
            || (norm.starts_with("scripts/") && !is_stock_tagged_sound)
            || norm.starts_with("cfg/")
            || stem.ends_with(".vjs")
            || stem.ends_with(".vxml")
            || stem.ends_with(".vcss")
            || (stem.ends_with(".vdata") && !is_stock_tagged_sound)
            || stem.ends_with(".vsndstck")
            || stem.ends_with(".vmap")
            || stem.ends_with(".vcs")
        {
            report.push(
                ViolationKind::UnsafeRerlReference,
                path,
                format!("disallowed external RERL path '{}'", entry.path),
            );
            continue;
        }

        // Verify Source 2 CResourceSystem 64-bit resource ID matches the referenced path stem
        // so an attacker cannot display a benign path while aliasing a forbidden resource hash.
        let expected_id = resource_id_hash(stem);
        if entry.resource_id != expected_id {
            report.push(
                ViolationKind::UnsafeRerlReference,
                path,
                format!(
                    "RERL entry '{}' has forged resource_id 0x{:016x} (expected 0x{:016x})",
                    entry.path, entry.resource_id, expected_id
                ),
            );
            continue;
        }

        if norm.starts_with("models/glamour/") || norm.starts_with("sounds/glamour/") {
            let valid_glamour_ext = if norm.starts_with("models/glamour/") {
                stem.ends_with(".vmat") || stem.ends_with(".vmesh") || stem.ends_with(".vtex")
            } else {
                stem.ends_with(".vsnd")
            };
            if !valid_glamour_ext {
                report.push(
                    ViolationKind::UnsafeRerlReference,
                    path,
                    format!("disallowed Glamour slot RERL asset type '{}'", entry.path),
                );
                continue;
            }
            if let Some(expected_slug) = target_hero_slug
                && glamour_slot_hero_slug(&norm) != Some(expected_slug)
            {
                report.push(
                    ViolationKind::UnsafeRerlReference,
                    path,
                    format!(
                        "cross-hero Glamour slot RERL reference '{}' (expected hero '{expected_slug}')",
                        entry.path
                    ),
                );
                continue;
            }
            let compiled = format!("{stem}_c");
            if !bundle_keys.is_empty() && !bundle_keys.contains(&compiled) {
                report.push(
                    ViolationKind::UnsafeRerlReference,
                    path,
                    format!(
                        "Glamour slot RERL reference '{}' missing from hero bundle",
                        entry.path
                    ),
                );
            }
            continue;
        }
        // When stock VPK is provided, every non-glamour external reference must exist in Valve's stock game.
        if let Some(stock) = stock_vpk {
            let compiled = if norm.ends_with("_c") {
                norm.clone()
            } else {
                format!("{norm}_c")
            };
            if !stock.contains(&compiled) {
                report.push(
                    ViolationKind::UnsafeRerlReference,
                    path,
                    format!(
                        "external RERL reference '{}' not found in stock Deadlock VPK or Glamour slots",
                        entry.path
                    ),
                );
                continue;
            }
            // Prevent material-validator bypass where an untrusted `.vmdl_c`/`.vmesh_c` references
            // a stock invisible/nodraw/wallhack `.vmat_c` (e.g., `materials/tools/toolsinvisible.vmat`).
            if is_model_or_mesh
                && stem.ends_with(".vmat")
                && !bundle_keys.contains(&compiled)
                && let Some(seen) = checked_stock_mats.as_deref_mut()
                && seen.insert(compiled.clone())
            {
                if compiled.starts_with("materials/tools/") {
                    report.push(
                        ViolationKind::MaterialDisallowedShader,
                        path,
                        format!(
                            "model references disallowed stock tools material '{compiled}'"
                        ),
                    );
                } else if let Ok(mat_bytes) = stock.read_entry(&compiled) {
                    let mut stock_mat_policy = policy.clone();
                    stock_mat_policy.min_material_opacity = policy.min_material_opacity.min(0.20);
                    validate_material(
                        &stock_mat_policy,
                        &compiled,
                        &mat_bytes,
                        Some(stock),
                        target_hero_slug,
                        bundle_keys,
                        report,
                    );
                }
            }
        }
    }
}

fn validate_soundevents(
    path: &str,
    bytes: &[u8],
    stock_vpk: Option<&VpkArchive>,
    target_hero_slug: Option<&str>,
    bundle_keys: &HashSet<String>,
    report: &mut SafetyReport,
) {
    let vrf = match VrfResource::parse(bytes) {
        Ok(v) => v,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return;
        }
    };
    const SE_BLOCKS: &[[u8; 4]] = &[*b"CTRL", *b"DATA", *b"RED2", *b"RERL"];
    validate_vrf_tags(path, &vrf, SE_BLOCKS, report);
    validate_rerl(
        &SafetyPolicy::default(),
        path,
        &vrf,
        stock_vpk,
        target_hero_slug,
        bundle_keys,
        None,
        report,
    );

    let Some(data_blk) = vrf.blocks.iter().find(|b| &b.tag == b"DATA") else {
        report.push(
            ViolationKind::CorruptResource,
            path,
            "vsndevts_c missing DATA block",
        );
        return;
    };
    let doc = match Kv3Document::parse(&data_blk.data) {
        Ok(d) => d,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return;
        }
    };
    if doc.has_duplicate_keys() {
        report.push(
            ViolationKind::CorruptResource,
            path,
            "vsndevts_c DATA KV3 contains duplicate object keys",
        );
    }
    if matches!(doc.root.value, Kv3Value::Null) {
        return;
    }
    let Some(events) = doc.root.as_object() else {
        report.push(
            ViolationKind::CorruptResource,
            path,
            "vsndevts_c DATA root is not a KV3 object",
        );
        return;
    };

    let inferred_se_hero = infer_hero_slug_from_soundevent_path(path);
    let effective_hero_slug = target_hero_slug.or(inferred_se_hero.as_deref());

    for (ev_name, ev_node) in events {
        let Some(fields) = ev_node.as_object() else {
            continue;
        };
        let mut extra_vsnd_fields: HashSet<String> = HashSet::new();
        for (field_name, field_val) in fields {
            let fl = field_name.to_ascii_lowercase();
            if fl.contains("field_name")
                && let Some(target_field) = field_val.as_str()
            {
                let trimmed = target_field.trim();
                if !trimmed.is_empty() {
                    extra_vsnd_fields.insert(trimmed.to_ascii_lowercase());
                }
            }
        }
        for (field_name, field_val) in fields {
            let fl = field_name.to_ascii_lowercase();
            let is_vsnd_field = (!fl.contains("field_name")
                && (fl.contains("vsnd_files")
                    || fl == "vsnd_file"
                    || fl.ends_with("_vsnd_file")
                    || fl.starts_with("vsnd_file_")))
                || extra_vsnd_fields.contains(&fl);
            if is_vsnd_field {
                validate_soundevent_vsnd_field(
                    path,
                    ev_name,
                    field_name,
                    field_val,
                    effective_hero_slug,
                    stock_vpk,
                    bundle_keys,
                    report,
                );
            } else {
                // Belt-and-suspenders: also validate any string referencing `.vsnd` or
                // `sounds/glamour/` in custom soundstack fields.
                validate_soundevent_any_vsnd_strings(
                    path,
                    ev_name,
                    field_name,
                    field_val,
                    effective_hero_slug,
                    stock_vpk,
                    bundle_keys,
                    0,
                    report,
                );
            }
            // Validate numeric volume/pitch/gain bounds (including nested curves/objects) and reject non-finite floats.
            validate_soundevent_numeric_param(path, ev_name, &fl, field_val, 0, report);
        }
    }
}

fn infer_hero_slug_from_soundevent_path(path: &str) -> Option<String> {
    let norm = normalize_path(path);
    if let Some(rest) = norm.strip_prefix("soundevents/hero/")
        && let Some(stem) = rest.strip_suffix(".vsndevts_c")
        && !stem.is_empty()
        && !stem.contains('/')
    {
        return Some(stem.to_string());
    }
    if let Some(rest) = norm.strip_prefix("soundevents/vo/generated_vo_hero_")
        && let Some(stem) = rest.strip_suffix(".vsndevts_c")
        && !stem.is_empty()
        && !stem.contains('/')
    {
        return Some(stem.to_string());
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn validate_soundevent_any_vsnd_strings(
    path: &str,
    ev_name: &str,
    field_name: &str,
    node: &Kv3Node,
    target_hero_slug: Option<&str>,
    stock_vpk: Option<&VpkArchive>,
    bundle_keys: &HashSet<String>,
    depth: usize,
    report: &mut SafetyReport,
) {
    if depth > 8 {
        return;
    }
    match &node.value {
        Kv3Value::String(s) => {
            let norm = normalize_path(s);
            let stem = norm.strip_suffix("_c").unwrap_or(&norm);
            if stem.ends_with(".vsnd") || norm.starts_with("sounds/glamour/") {
                validate_soundevent_vsnd_field(
                    path,
                    ev_name,
                    field_name,
                    node,
                    target_hero_slug,
                    stock_vpk,
                    bundle_keys,
                    report,
                );
            }
        }
        Kv3Value::Array(items) => {
            for item in items {
                validate_soundevent_any_vsnd_strings(
                    path,
                    ev_name,
                    field_name,
                    item,
                    target_hero_slug,
                    stock_vpk,
                    bundle_keys,
                    depth + 1,
                    report,
                );
            }
        }
        Kv3Value::Object(entries) => {
            for (k, v) in entries {
                validate_soundevent_any_vsnd_strings(
                    path,
                    ev_name,
                    k,
                    v,
                    target_hero_slug,
                    stock_vpk,
                    bundle_keys,
                    depth + 1,
                    report,
                );
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_soundevent_vsnd_field(
    path: &str,
    ev_name: &str,
    field_name: &str,
    node: &Kv3Node,
    target_hero_slug: Option<&str>,
    stock_vpk: Option<&VpkArchive>,
    bundle_keys: &HashSet<String>,
    report: &mut SafetyReport,
) {
    let check_str = |raw: &str, report: &mut SafetyReport| {
        let norm = normalize_path(raw);
        let stem = norm.strip_suffix("_c").unwrap_or(&norm);
        let bad_chars = raw.is_empty()
            || raw.trim() != raw
            || raw.chars().any(char::is_control)
            || raw.starts_with('/')
            || raw.ends_with('/')
            || raw.contains('\\')
            || raw.contains('\0')
            || raw.contains(':')
            || norm
                .split('/')
                .any(|seg| seg.is_empty() || seg == ".." || seg == ".");
        let valid_sound_path = norm.starts_with("sounds/") && stem.ends_with(".vsnd");
        if bad_chars || !valid_sound_path {
            report.push(
                ViolationKind::UnsafeRerlReference,
                path,
                format!(
                    "soundevent '{ev_name}.{field_name}' references disallowed sound path '{raw}'"
                ),
            );
            return;
        }
        let compiled = format!("{stem}_c");
        if norm.starts_with("sounds/glamour/") {
            match target_hero_slug {
                Some(expected_slug) if glamour_slot_hero_slug(&norm) != Some(expected_slug) => {
                    report.push(
                        ViolationKind::UnsafeRerlReference,
                        path,
                        format!(
                            "soundevent '{ev_name}.{field_name}' references cross-hero slot '{raw}'"
                        ),
                    );
                    return;
                }
                None => {
                    report.push(
                        ViolationKind::UnsafeRerlReference,
                        path,
                        format!(
                            "soundevent '{ev_name}.{field_name}' references Glamour slot '{raw}' without owning hero context"
                        ),
                    );
                    return;
                }
                _ => {}
            }
            if (stock_vpk.is_some() || bundle_keys.iter().any(|k| k.ends_with(".vsnd_c")))
                && !bundle_keys.contains(&compiled)
            {
                report.push(
                    ViolationKind::UnsafeRerlReference,
                    path,
                    format!(
                        "soundevent '{ev_name}.{field_name}' references Glamour slot '{raw}' missing from hero bundle"
                    ),
                );
            }
        }
    };
    match &node.value {
        Kv3Value::String(s) => check_str(s, report),
        Kv3Value::Array(items) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    check_str(s, report);
                } else {
                    report.push(
                        ViolationKind::CorruptResource,
                        path,
                        format!("soundevent '{ev_name}.{field_name}' array contains non-string element"),
                    );
                }
            }
        }
        Kv3Value::Null => {}
        _ => {
            report.push(
                ViolationKind::CorruptResource,
                path,
                format!("soundevent '{ev_name}.{field_name}' has unexpected non-string value type"),
            );
        }
    }
}

fn validate_soundevent_numeric_param(
    path: &str,
    ev_name: &str,
    field_lower: &str,
    node: &Kv3Node,
    depth: usize,
    report: &mut SafetyReport,
) {
    if depth > 8 {
        report.push(
            ViolationKind::CorruptResource,
            path,
            format!("soundevent '{ev_name}.{field_lower}' exceeds maximum KV3 nesting depth"),
        );
        return;
    }
    if let Some(fv) = kv3_as_f64(node) {
        check_soundevent_scalar(path, ev_name, field_lower, fv, report);
        return;
    }
    match &node.value {
        Kv3Value::Array(items) => {
            // 2D/4D spline curve arrays (e.g. `volume_falloff_curve_db: [[dist, dB], ...]` or
            // `[[dist, dB, in_tan, out_tan], ...]`) store `[x, y, ...]` where index 1 is output gain/dB.
            for item in items {
                if let Kv3Value::Array(tuple) = &item.value
                    && tuple.len() >= 2
                    && field_lower.contains("curve")
                    && tuple.iter().all(|el| kv3_as_f64(el).is_some())
                {
                    for (idx, el) in tuple.iter().enumerate() {
                        if let Some(val) = kv3_as_f64(el)
                            && !val.is_finite()
                        {
                            report.push(
                                ViolationKind::CorruptResource,
                                path,
                                format!(
                                    "soundevent '{ev_name}.{field_lower}' contains non-finite curve element[{idx}]"
                                ),
                            );
                        }
                    }
                    if let Some(y) = kv3_as_f64(&tuple[1])
                        && y.is_finite()
                        && (field_lower.contains("volume") || field_lower.contains("gain"))
                        && (y > 12.0 || y < -120.0)
                    {
                        report.push(
                            ViolationKind::AudioTooLoud,
                            path,
                            format!(
                                "soundevent '{ev_name}.{field_lower}' curve value {y:.2} dB outside safe [-120.0, 12.0] range"
                            ),
                        );
                    }
                } else {
                    validate_soundevent_numeric_param(
                        path,
                        ev_name,
                        field_lower,
                        item,
                        depth + 1,
                        report,
                    );
                }
            }
        }
        Kv3Value::Object(entries) => {
            for (k, v) in entries {
                let kl = k.to_ascii_lowercase();
                let next_field = if kl == "value" || kl == "default" {
                    field_lower.to_string()
                } else {
                    kl
                };
                validate_soundevent_numeric_param(path, ev_name, &next_field, v, depth + 1, report);
            }
        }
        _ => {}
    }
}

fn check_soundevent_scalar(
    path: &str,
    ev_name: &str,
    field_lower: &str,
    val: f64,
    report: &mut SafetyReport,
) {
    if !val.is_finite() {
        report.push(
            ViolationKind::CorruptResource,
            path,
            format!("soundevent '{ev_name}.{field_lower}' contains non-finite float"),
        );
        return;
    }
    let is_db_falloff = field_lower.contains("volume_falloff")
        && (field_lower.ends_with("_db") || field_lower.contains("_db_"));
    if (field_lower.contains("volume") || field_lower.contains("gain"))
        && (is_db_falloff
            || (!field_lower.contains("falloff")
                && !field_lower.contains("fade")
                && !field_lower.contains("curve")))
    {
        if val > 12.0 || val < -120.0 {
            report.push(
                ViolationKind::AudioTooLoud,
                path,
                format!(
                    "soundevent '{ev_name}.{field_lower}'={val:.2} dB outside safe [-120.0, 12.0] range"
                ),
            );
        }
    } else if (field_lower.contains("volume") || field_lower.contains("gain"))
        && field_lower.contains("curve")
    {
        if val > 12.0 || val < -120.0 {
            report.push(
                ViolationKind::AudioTooLoud,
                path,
                format!(
                    "soundevent '{ev_name}.{field_lower}' scalar curve value {val:.2} dB outside safe [-120.0, 12.0] range"
                ),
            );
        }
    } else if (field_lower.contains("volume") || field_lower.contains("gain"))
        && field_lower.contains("fade")
    {
        if val < -120.0 || val > 120.0 {
            report.push(
                ViolationKind::AudioTooLoud,
                path,
                format!("soundevent '{ev_name}.{field_lower}'={val:.2} outside safe [-120.0, 120.0] range"),
            );
        }
    } else if field_lower.contains("volume_falloff") && !field_lower.contains("curve") && (val < 0.0 || val > 20_000.0) {
        report.push(
            ViolationKind::AudioTooLoud,
            path,
            format!("soundevent '{ev_name}.{field_lower}'={val:.1} outside safe [0, 20000] range"),
        );
    } else if field_lower.contains("pitch")
        && !field_lower.contains("count")
        && !field_lower.contains("offset")
        && !field_lower.contains("rand")
        && (val <= 0.0 || val > 4.0)
    {
        report.push(
            ViolationKind::AudioCorruptStream,
            path,
            format!("soundevent '{ev_name}.{field_lower}'={val:.2} outside safe (0.0, 4.0] range"),
        );
    }
}

struct ExtractedModelMetrics {
    bounds: ModelBounds,
    total_indices: u64,
}

fn extract_model_metrics(vrf: &VrfResource) -> Result<ExtractedModelMetrics, String> {
    extract_model_metrics_inner(vrf, false)
}

fn extract_model_metrics_inner(
    vrf: &VrfResource,
    include_data_block: bool,
) -> Result<ExtractedModelMetrics, String> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut total_vertices = 0u64;
    let mut total_indices = 0u64;
    let mut total_drawcalls = 0usize;
    let mut found_bounds = false;
    let mut has_geometry = false;

    for blk in &vrf.blocks {
        let is_scene_blk = &blk.tag == b"MDAT" || (include_data_block && &blk.tag == b"DATA");
        if !is_scene_blk {
            continue;
        }
        let doc = Kv3Document::parse(&blk.data).map_err(|e| e.to_string())?;
        if doc.has_duplicate_keys() {
            return Err(format!(
                "{} KV3 block contains duplicate object keys",
                String::from_utf8_lossy(&blk.tag)
            ));
        }
        let Some(Kv3Value::Array(scenes)) = doc.root.get("m_sceneObjects").map(|n| &n.value) else {
            continue;
        };
        for scene in scenes {
            // Empty scenes cannot contribute visible bounds.
            let draws = scene.get("m_drawCalls").map(|node| &node.value);
            let drawable = matches!(draws, Some(Kv3Value::Array(calls)) if calls.iter().any(|dc| {
                dc.get("m_nIndexCount").and_then(kv3_as_u64).unwrap_or(0) >= 3
                    && dc.get("m_nVertexCount").and_then(kv3_as_u64).unwrap_or(0) >= 3
            }));
            if let (Some(lo), Some(hi)) = (
                scene.get("m_vMinBounds").and_then(kv3_as_vec3),
                scene.get("m_vMaxBounds").and_then(kv3_as_vec3),
            ) {
                if !lo.iter().all(|v| v.is_finite()) || !hi.iter().all(|v| v.is_finite()) {
                    return Err("mesh scene block contains non-finite NaN/Inf bounds".into());
                }
                for i in 0..3 {
                    if lo[i] > hi[i] || !(hi[i] - lo[i]).is_finite() {
                        return Err(format!(
                            "mesh scene block contains inverted or overflowing bounds on axis {i} ({}..{})",
                            lo[i], hi[i]
                        ));
                    }
                    if drawable {
                        min[i] = min[i].min(lo[i]);
                        max[i] = max[i].max(hi[i]);
                    }
                }
                found_bounds = true;
                has_geometry |= drawable;
            } else if drawable {
                return Err("missing bounds on drawable scene".into());
            }
            if let Some(Kv3Value::Array(dcs)) = draws {
                total_drawcalls = total_drawcalls.saturating_add(dcs.len());
                for dc in dcs {
                    if let Some(v) = dc.get("m_nVertexCount").and_then(kv3_as_u64) {
                        total_vertices = total_vertices.saturating_add(v);
                    }
                    if let Some(i) = dc.get("m_nIndexCount").and_then(kv3_as_u64) {
                        total_indices = total_indices.saturating_add(i);
                    }
                }
            }
        }
    }

    if !found_bounds {
        return Err("no m_sceneObjects bounds found".into());
    }
    if !has_geometry {
        min = [0.0; 3];
        max = [0.0; 3];
        total_indices = 0;
    }
    for i in 0..3 {
        if min[i] > max[i] || !(max[i] - min[i]).is_finite() {
            return Err(format!(
                "combined mesh bounds are inverted or overflow f32 on axis {i} ({}..{})",
                min[i], max[i]
            ));
        }
    }
    Ok(ExtractedModelMetrics {
        bounds: ModelBounds {
            min,
            max,
            total_vertices,
            total_drawcalls,
        },
        total_indices,
    })
}

pub fn extract_model_bounds(raw: &[u8]) -> Result<ModelBounds, String> {
    let vrf = VrfResource::parse(raw).map_err(|e| e.to_string())?;
    Ok(extract_model_metrics(&vrf)?.bounds)
}

#[allow(clippy::too_many_arguments)]
fn validate_mesh(
    policy: &SafetyPolicy,
    path: &str,
    bytes: &[u8],
    stock_bounds: Option<ModelBounds>,
    stock_vpk: Option<&VpkArchive>,
    target_hero_slug: Option<&str>,
    bundle_keys: &HashSet<String>,
    checked_stock_mats: &mut HashSet<String>,
    report: &mut SafetyReport,
) {
    let vrf = match VrfResource::parse(bytes) {
        Ok(v) => v,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return;
        }
    };
    const MESH_BLOCKS: &[[u8; 4]] = &[
        *b"CTRL", *b"DATA", *b"MBUF", *b"MDAT", *b"MIDX", *b"MRPH", *b"MVTX", *b"RED2", *b"RERL",
        *b"VBIB",
    ];
    validate_vrf_tags(path, &vrf, MESH_BLOCKS, report);
    validate_rerl(
        policy,
        path,
        &vrf,
        stock_vpk,
        target_hero_slug,
        bundle_keys,
        Some(checked_stock_mats),
        report,
    );
    validate_model_buffers_inner(policy, path, &vrf, true, false, report);

    // Standalone `.vmesh_c` files store `m_sceneObjects` / `m_drawCalls` / bounds in `DATA`
    // (or `MDAT`), so require a valid scene block and enforce complexity + spatial bounds.
    match extract_model_metrics_inner(&vrf, true) {
        Ok(metrics) => {
            let bounds = metrics.bounds;
            if bounds.total_drawcalls == 0
                || bounds.total_vertices < policy.min_model_vertices
                || metrics.total_indices == 0
            {
                report.push(
                    ViolationKind::ModelEmptyMesh,
                    path,
                    format!(
                        "mesh has {} drawcalls / {} vertices / {} indices",
                        bounds.total_drawcalls, bounds.total_vertices, metrics.total_indices
                    ),
                );
            }
            if bounds.total_vertices > policy.max_model_vertices
                || bounds.total_drawcalls > policy.max_model_drawcalls
            {
                report.push(
                    ViolationKind::ModelTooComplex,
                    path,
                    format!(
                        "mesh has {} drawcalls / {} vertices (max {} / {})",
                        bounds.total_drawcalls,
                        bounds.total_vertices,
                        policy.max_model_drawcalls,
                        policy.max_model_vertices
                    ),
                );
            }
            let max_extent = bounds.height().max(bounds.horiz_span());
            if !max_extent.is_finite() || max_extent < 0.5 {
                report.push(
                    ViolationKind::ModelTooSmall,
                    path,
                    format!("standalone mesh max extent {max_extent:.3} is microscopic (< 0.5)"),
                );
            }
            if let Some(stock) = stock_bounds {
                let stock_h = stock.height().max(1.0);
                let h_ratio = bounds.height() / stock_h;
                if !h_ratio.is_finite() || h_ratio > policy.max_model_height_ratio {
                    report.push(
                        ViolationKind::ModelTooLarge,
                        path,
                        format!(
                            "standalone mesh height {:.1} is {:.2}x stock {:.1} (max {:.2}x)",
                            bounds.height(),
                            h_ratio,
                            stock_h,
                            policy.max_model_height_ratio
                        ),
                    );
                }
                let stock_horiz = stock.horiz_span().max(1.0);
                let horiz_ratio = bounds.horiz_span() / stock_horiz;
                if !horiz_ratio.is_finite() || horiz_ratio > policy.max_model_horiz_ratio {
                    report.push(
                        ViolationKind::ModelTooLarge,
                        path,
                        format!(
                            "standalone mesh horizontal span {:.1} is {:.2}x stock {:.1} (max {:.2}x)",
                            bounds.horiz_span(),
                            horiz_ratio,
                            stock_horiz,
                            policy.max_model_horiz_ratio
                        ),
                    );
                }
            } else if max_extent > 1000.0 {
                report.push(
                    ViolationKind::ModelTooLarge,
                    path,
                    format!("standalone mesh max extent {max_extent:.1} exceeds 1000.0 ceiling"),
                );
            }
        }
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_model(
    policy: &SafetyPolicy,
    path: &str,
    bytes: &[u8],
    stock_bounds: Option<ModelBounds>,
    accessory: bool,
    stock_vpk: Option<&VpkArchive>,
    target_hero_slug: Option<&str>,
    bundle_keys: &HashSet<String>,
    checked_stock_mats: &mut HashSet<String>,
    report: &mut SafetyReport,
) {
    let vrf = match VrfResource::parse(bytes) {
        Ok(v) => v,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return;
        }
    };
    const MODEL_BLOCKS: &[[u8; 4]] = &[
        *b"AGRP", *b"ANIM", *b"ASEQ", *b"CTRL", *b"DATA", *b"DSTF", *b"MBUF", *b"MDAT", *b"MIDX",
        *b"MRPH", *b"MVTX", *b"PHYS", *b"RED2", *b"RERL", *b"VBIB",
    ];
    validate_vrf_tags(path, &vrf, MODEL_BLOCKS, report);
    validate_rerl(
        policy,
        path,
        &vrf,
        stock_vpk,
        target_hero_slug,
        bundle_keys,
        Some(checked_stock_mats),
        report,
    );
    validate_model_buffers_inner(policy, path, &vrf, false, accessory, report);
    validate_model_data_block(path, &vrf, report);

    let metrics = match extract_model_metrics(&vrf) {
        Ok(m) => m,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e);
            return;
        }
    };
    let bounds = metrics.bounds;

    if bounds.total_drawcalls == 0
        || bounds.total_vertices < policy.min_model_vertices
        || metrics.total_indices == 0
    {
        report.push(
            ViolationKind::ModelEmptyMesh,
            path,
            format!(
                "model has {} drawcalls / {} vertices / {} indices (min {} vertices and >0 indices required)",
                bounds.total_drawcalls,
                bounds.total_vertices,
                metrics.total_indices,
                policy.min_model_vertices
            ),
        );
    }

    if bounds.total_vertices > policy.max_model_vertices
        || bounds.total_drawcalls > policy.max_model_drawcalls
    {
        report.push(
            ViolationKind::ModelTooComplex,
            path,
            format!(
                "model has {} drawcalls / {} vertices (max {} drawcalls / {} vertices)",
                bounds.total_drawcalls,
                bounds.total_vertices,
                policy.max_model_drawcalls,
                policy.max_model_vertices
            ),
        );
    }

    let reference = if accessory {
        stock_vpk.and_then(|vpk| vpk.read_entry(path).ok())
            .and_then(|raw| extract_model_bounds(&raw).ok())
    } else {
        stock_bounds
    };
    validate_model_size(policy, path, bounds, reference, accessory, report);
}

fn validate_model_size(
    policy: &SafetyPolicy,
    path: &str,
    bounds: ModelBounds,
    stock_bounds: Option<ModelBounds>,
    require_stock: bool,
    report: &mut SafetyReport,
) {
    if require_stock && stock_bounds.is_none() {
        report.push(ViolationKind::UnsafeRerlReference, path, "Missing stock model bounds");
        return;
    }
    if let Some(stock) = stock_bounds {
        if require_stock && (0..3).any(|i| bounds.max[i] < stock.min[i] || bounds.min[i] > stock.max[i]) {
            report.push(ViolationKind::ModelInvalidBuffer, path, "Accessory bounds miss stock model");
        }
        let stock_h = if require_stock { stock.height() } else { stock.height().max(1.0) };
        let h_ratio = bounds.height() / stock_h;
        if !h_ratio.is_finite() || h_ratio < policy.min_model_height_ratio {
            report.push(
                ViolationKind::ModelTooSmall,
                path,
                format!(
                    "model height {:.1} is {:.2}x stock {:.1} (min {:.2}x)",
                    bounds.height(),
                    h_ratio,
                    stock_h,
                    policy.min_model_height_ratio
                ),
            );
        } else if h_ratio > policy.max_model_height_ratio {
            report.push(
                ViolationKind::ModelTooLarge,
                path,
                format!(
                    "model height {:.1} is {:.2}x stock {:.1} (max {:.2}x)",
                    bounds.height(),
                    h_ratio,
                    stock_h,
                    policy.max_model_height_ratio
                ),
            );
        }

        let stock_horiz = if require_stock && stock.horiz_span() > 0.0 {
            stock.horiz_span()
        } else {
            stock.horiz_span().max(1.0)
        };
        let horiz_ratio = bounds.horiz_span() / stock_horiz;
        if require_stock && bounds.horiz_span() < stock.horiz_span() * 0.15 {
            report.push(ViolationKind::ModelTooSmall, path, "Accessory horizontal span below 15% of stock");
        }
        if !horiz_ratio.is_finite() || horiz_ratio > policy.max_model_horiz_ratio {
            report.push(
                ViolationKind::ModelTooLarge,
                path,
                format!(
                    "model horizontal span {:.1} is {:.2}x stock {:.1} (max {:.2}x)",
                    bounds.horiz_span(),
                    horiz_ratio,
                    stock_horiz,
                    policy.max_model_horiz_ratio
                ),
            );
        }
    } else {
        let max_extent = bounds.height().max(bounds.horiz_span());
        if !max_extent.is_finite() || max_extent > 1000.0 {
            report.push(
                ViolationKind::ModelTooLarge,
                path,
                format!("model max spatial extent {max_extent:.1} exceeds 1000.0 unit ceiling"),
            );
        } else if max_extent < 0.5 {
            report.push(
                ViolationKind::ModelTooSmall,
                path,
                format!("model max spatial extent {max_extent:.3} is below 0.5 unit floor"),
            );
        }
    }
}

/// Inspects `.vmdl_c` `DATA` block for duplicate KV3 keys, hidden default mesh group masks
/// (`m_nDefaultMeshGroupMask == 0`), and extreme/non-finite skeleton bone scales.
fn validate_model_data_block(path: &str, vrf: &VrfResource, report: &mut SafetyReport) {
    let Some(data_blk) = vrf.blocks.iter().find(|b| &b.tag == b"DATA") else {
        return;
    };
    let doc = match Kv3Document::parse(&data_blk.data) {
        Ok(d) => d,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return;
        }
    };
    if doc.has_duplicate_keys() {
        report.push(
            ViolationKind::CorruptResource,
            path,
            "vmdl_c DATA KV3 contains duplicate object keys",
        );
    }
    if let Some(mask_node) = doc.root.get("m_nDefaultMeshGroupMask") {
        let Some(mask) = kv3_as_u64(mask_node) else {
            report.push(
                ViolationKind::CorruptResource,
                path,
                "vmdl_c m_nDefaultMeshGroupMask has invalid KV3 type",
            );
            return;
        };
        if mask == 0 {
            report.push(
                ViolationKind::ModelEmptyMesh,
                path,
                "vmdl_c sets m_nDefaultMeshGroupMask == 0 (hides all mesh groups)",
            );
        } else if let Some(Kv3Value::Array(ref_masks)) =
            doc.root.get("m_refMeshGroupMasks").map(|n| &n.value)
            && !ref_masks.is_empty()
        {
            let mut parsed_any = false;
            let mut any_visible = false;
            for rm in ref_masks {
                if let Some(rv) = kv3_as_u64(rm) {
                    parsed_any = true;
                    if (mask & rv) != 0 {
                        any_visible = true;
                        break;
                    }
                }
            }
            if parsed_any && !any_visible {
                report.push(
                    ViolationKind::ModelEmptyMesh,
                    path,
                    "vmdl_c m_nDefaultMeshGroupMask does not match any m_refMeshGroupMasks entry",
                );
            }
        }
    }
    if let Some(skel) = doc.root.get("m_modelSkeleton") {
        // Bound both allocation and the per-bone parent walk.
        const MAX_BONES: usize = 4096;
        if skel.as_object().is_some_and(|fields| fields.iter().any(|(_, field)| {
            matches!(&field.value, Kv3Value::Array(items) if items.len() > MAX_BONES)
        })) {
            report.push(ViolationKind::ModelTooComplex, path, "Skeleton exceeds 4096 bones");
            return;
        }
        let parents: Vec<i64> = match skel.get("m_nParent").map(|n| &n.value) {
            Some(Kv3Value::Array(arr)) => arr
                .iter()
                .map(|n| kv3_as_i64(n).unwrap_or(-1))
                .collect(),
            _ => Vec::new(),
        };
        if let Some(Kv3Value::Array(scales)) = skel.get("m_boneScaleParent").map(|n| &n.value) {
            let mut local_scales: Vec<f64> = Vec::with_capacity(scales.len());
            for (idx, s_node) in scales.iter().enumerate() {
                let Some(scale) = kv3_as_f64(s_node) else {
                    report.push(
                        ViolationKind::CorruptResource,
                        path,
                        format!("vmdl_c skeleton bone[{idx}] scale has unexpected KV3 type"),
                    );
                    return;
                };
                if !scale.is_finite() {
                    report.push(
                        ViolationKind::CorruptResource,
                        path,
                        format!("vmdl_c skeleton bone[{idx}] scale is non-finite"),
                    );
                    return;
                }
                if scale < 0.25 {
                    report.push(
                        ViolationKind::ModelTooSmall,
                        path,
                        format!("vmdl_c skeleton bone[{idx}] scale {scale:.3} below 0.25 minimum"),
                    );
                    break;
                }
                if scale > 3.0 {
                    report.push(
                        ViolationKind::ModelTooLarge,
                        path,
                        format!("vmdl_c skeleton bone[{idx}] scale {scale:.3} exceeds 3.0 maximum"),
                    );
                    break;
                }
                local_scales.push(scale);
            }
            // Also verify cumulative parent-chain scale so chained 0.25^4 or 3.0^4 bone hierarchies
            // cannot bypass individual-bone scale bounds.
            if local_scales.len() == scales.len() && !parents.is_empty() {
                for idx in 0..local_scales.len() {
                    let mut cum = local_scales[idx];
                    let mut cur = idx;
                    let mut hops = 0usize;
                    while cur < parents.len() && hops < 64 {
                        let p = parents[cur];
                        if p < 0 || (p as usize) >= local_scales.len() || (p as usize) == cur {
                            break;
                        }
                        cur = p as usize;
                        cum *= local_scales[cur];
                        hops += 1;
                    }
                    if cum < 0.15 {
                        report.push(
                            ViolationKind::ModelTooSmall,
                            path,
                            format!("vmdl_c skeleton bone[{idx}] cumulative scale {cum:.3} below 0.15 minimum"),
                        );
                        break;
                    }
                    if cum > 4.0 {
                        report.push(
                            ViolationKind::ModelTooLarge,
                            path,
                            format!("vmdl_c skeleton bone[{idx}] cumulative scale {cum:.3} exceeds 4.0 maximum"),
                        );
                        break;
                    }
                }
            }
        }
        if let Some(Kv3Value::Array(positions)) = skel.get("m_bonePosParent").map(|n| &n.value) {
            for (idx, pos_node) in positions.iter().enumerate() {
                if let Some(v) = kv3_as_vec3(pos_node) {
                    if !v.iter().all(|c| c.is_finite()) {
                        report.push(
                            ViolationKind::CorruptResource,
                            path,
                            format!("vmdl_c skeleton bone[{idx}] position is non-finite"),
                        );
                        break;
                    }
                    if v[0].abs() > 500.0 || v[1].abs() > 500.0 || v[2].abs() > 500.0 {
                        report.push(
                            ViolationKind::ModelTooLarge,
                            path,
                            format!(
                                "vmdl_c skeleton bone[{idx}] translation {v:?} exceeds 500-unit safety bound"
                            ),
                        );
                        break;
                    }
                }
            }
        }
    }
}

/// Validates Source 2 `VBIB`/`MBUF` binary buffer tables, uncompressed vertex POSITION sanity,
/// `MVTX`/`MIDX` meshoptimizer stream pairing, and per-drawcall vertex/index buffer bounds.
fn validate_model_buffers_inner(
    policy: &SafetyPolicy,
    path: &str,
    vrf: &VrfResource,
    include_data_block: bool,
    require_geometry: bool,
    report: &mut SafetyReport,
) {
    const MAX_BUFFER_DESCS: usize = 256;
    const MAX_ATTR_DESCS: usize = 32;
    const ATTR_DESC_SIZE: usize = 56;
    const BUFFER_DESC_SIZE: usize = 24;
    const MAX_VB_STRIDE: u32 = 512;
    const MAX_UNCOMPRESSED_BUF_BYTES: u64 = 128 * 1024 * 1024;
    const DXGI_FORMAT_R32G32B32_FLOAT: u32 = 6;

    let max_indices = policy.max_model_vertices.saturating_mul(12);
    let mut vb_elem_caps: Vec<u64> = Vec::new();
    let mut vb_byte_caps: Vec<u64> = Vec::new();
    let mut vb_elem_strides: Vec<u64> = Vec::new();
    let mut vb_pos_slices: Vec<Option<(&[u8], usize, usize)>> = Vec::new();
    let mut ib_elem_caps: Vec<u64> = Vec::new();
    let mut ib_byte_caps: Vec<u64> = Vec::new();
    let mut ib_elem_strides: Vec<u64> = Vec::new();

    let mut mvtx_count = 0usize;
    let mut midx_count = 0usize;
    let mut mdat_count = 0usize;

    for blk in &vrf.blocks {
        match &blk.tag {
            b"VBIB" | b"MBUF" => {
                let b = &blk.data;
                let tag_str = String::from_utf8_lossy(&blk.tag);
                if b.len() < 16 {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        format!("{tag_str} block shorter than 16-byte header ({} bytes)", b.len()),
                    );
                    continue;
                }
                let vb_off = u32::from_le_bytes(b[0..4].try_into().unwrap()) as usize;
                let vb_cnt = u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize;
                let ib_off = u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize;
                let ib_cnt = u32::from_le_bytes(b[12..16].try_into().unwrap()) as usize;

                if vb_cnt > MAX_BUFFER_DESCS || ib_cnt > MAX_BUFFER_DESCS {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        format!("{tag_str} descriptor counts exceed cap (vb={vb_cnt}, ib={ib_cnt})"),
                    );
                    continue;
                }

                // Vertex buffer descriptors start at `0 + vb_off`.
                let vb_table_end = vb_cnt
                    .checked_mul(BUFFER_DESC_SIZE)
                    .and_then(|sz| vb_off.checked_add(sz));
                if vb_cnt > 0 && vb_table_end.is_none_or(|end| end > b.len()) {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        format!("{tag_str} vertex buffer table out of bounds"),
                    );
                    continue;
                }
                for i in 0..vb_cnt {
                    let base = vb_off + i * BUFFER_DESC_SIZE;
                    let elem_cnt = u32::from_le_bytes(b[base..base + 4].try_into().unwrap()) as u64;
                    let elem_sz = u32::from_le_bytes(b[base + 4..base + 8].try_into().unwrap());
                    let attr_off = u32::from_le_bytes(b[base + 8..base + 12].try_into().unwrap()) as usize;
                    let attr_cnt = u32::from_le_bytes(b[base + 12..base + 16].try_into().unwrap()) as usize;
                    let data_off = u32::from_le_bytes(b[base + 16..base + 20].try_into().unwrap()) as usize;
                    let data_sz = u32::from_le_bytes(b[base + 20..base + 24].try_into().unwrap()) as usize;

                    if elem_cnt > policy.max_model_vertices
                        || elem_sz > MAX_VB_STRIDE
                        || (elem_cnt > 0 && elem_sz == 0)
                        || elem_cnt
                            .checked_mul(elem_sz as u64)
                            .is_none_or(|uncomp| uncomp > MAX_UNCOMPRESSED_BUF_BYTES)
                    {
                        report.push(
                            ViolationKind::ModelInvalidBuffer,
                            path,
                            format!("{tag_str} VB[{i}] invalid element count/stride ({elem_cnt} x {elem_sz})"),
                        );
                        continue;
                    }
                    if attr_cnt > MAX_ATTR_DESCS {
                        report.push(
                            ViolationKind::ModelInvalidBuffer,
                            path,
                            format!("{tag_str} VB[{i}] attribute count {attr_cnt} exceeds cap"),
                        );
                        continue;
                    }
                    let mut pos_attr_offset: Option<usize> = None;
                    if attr_cnt > 0 {
                        let attr_start = (base + 8).checked_add(attr_off);
                        let attr_end = attr_start.and_then(|start| {
                            attr_cnt
                                .checked_mul(ATTR_DESC_SIZE)
                                .and_then(|sz| start.checked_add(sz))
                        });
                        if attr_end.is_none_or(|end| end > b.len()) {
                            report.push(
                                ViolationKind::ModelInvalidBuffer,
                                path,
                                format!("{tag_str} VB[{i}] attribute descriptors out of bounds"),
                            );
                            continue;
                        }
                        let a_base = attr_start.unwrap();
                        for a in 0..attr_cnt {
                            let ab = a_base + a * ATTR_DESC_SIZE;
                            let name_bytes = &b[ab..ab + 32];
                            let nul = name_bytes.iter().position(|&x| x == 0).unwrap_or(32);
                            let sem_name = &name_bytes[..nul];
                            let dxgi_fmt =
                                u32::from_le_bytes(b[ab + 32..ab + 36].try_into().unwrap());
                            let field_off =
                                u32::from_le_bytes(b[ab + 36..ab + 40].try_into().unwrap()) as usize;
                            if sem_name.eq_ignore_ascii_case(b"POSITION")
                                && dxgi_fmt == DXGI_FORMAT_R32G32B32_FLOAT
                                && field_off.saturating_add(12) <= elem_sz as usize
                            {
                                pos_attr_offset = Some(field_off);
                            }
                        }
                    }
                    let data_start = (base + 16).checked_add(data_off);
                    let data_end = data_start.and_then(|start| start.checked_add(data_sz));
                    if (elem_cnt > 0 && data_sz == 0) || data_end.is_none_or(|end| end > b.len()) {
                        report.push(
                            ViolationKind::ModelInvalidBuffer,
                            path,
                            format!("{tag_str} VB[{i}] data slice out of bounds (off={data_off}, sz={data_sz}, len={})", b.len()),
                        );
                        continue;
                    }

                    // If uncompressed float3 POSITION buffer (including any trailing alignment padding),
                    // spot-check vertex coordinates for NaN/Inf and retain slice for per-drawcall bounds checks.
                    let mut pos_slice: Option<(&[u8], usize, usize)> = None;
                    let uncomp_bytes = (elem_cnt as usize).saturating_mul(elem_sz as usize);
                    if let Some(p_off) = pos_attr_offset
                        && elem_cnt > 0
                        && uncomp_bytes > 0
                        && data_sz >= uncomp_bytes
                    {
                        let vdata = &b[data_start.unwrap()..data_end.unwrap()];
                        let stride = elem_sz as usize;
                        let count = elem_cnt as usize;
                        let mut bad_coord = false;
                        for idx in 0..count {
                            let off = idx * stride + p_off;
                            let x = f32::from_le_bytes(vdata[off..off + 4].try_into().unwrap());
                            let y = f32::from_le_bytes(vdata[off + 4..off + 8].try_into().unwrap());
                            let z = f32::from_le_bytes(vdata[off + 8..off + 12].try_into().unwrap());
                            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                                bad_coord = true;
                                break;
                            }
                        }
                        if bad_coord {
                            report.push(
                                ViolationKind::ModelInvalidBuffer,
                                path,
                                format!("{tag_str} VB[{i}] contains non-finite vertex POSITION"),
                            );
                        } else {
                            pos_slice = Some((vdata, stride, p_off));
                        }
                    }

                    vb_elem_caps.push(elem_cnt);
                    vb_byte_caps.push(elem_cnt.saturating_mul(elem_sz as u64));
                    vb_elem_strides.push(elem_sz as u64);
                    vb_pos_slices.push(pos_slice);
                }

                // Index buffer descriptors start at `8 + ib_off`.
                let ib_start = 8usize.checked_add(ib_off);
                let ib_table_end = ib_start.and_then(|s| {
                    ib_cnt
                        .checked_mul(BUFFER_DESC_SIZE)
                        .and_then(|sz| s.checked_add(sz))
                });
                if ib_cnt > 0 && ib_table_end.is_none_or(|end| end > b.len()) {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        format!("{tag_str} index buffer table out of bounds"),
                    );
                    continue;
                }
                for i in 0..ib_cnt {
                    let base = ib_start.unwrap() + i * BUFFER_DESC_SIZE;
                    let elem_cnt = u32::from_le_bytes(b[base..base + 4].try_into().unwrap()) as u64;
                    let elem_sz = u32::from_le_bytes(b[base + 4..base + 8].try_into().unwrap());
                    let data_off = u32::from_le_bytes(b[base + 16..base + 20].try_into().unwrap()) as usize;
                    let data_sz = u32::from_le_bytes(b[base + 20..base + 24].try_into().unwrap()) as usize;

                    let valid_stride = if elem_cnt == 0 {
                        elem_sz == 0 || elem_sz == 2 || elem_sz == 4
                    } else {
                        elem_sz == 2 || elem_sz == 4
                    };
                    if !valid_stride
                        || elem_cnt > max_indices
                        || elem_cnt
                            .checked_mul(elem_sz as u64)
                            .is_none_or(|uncomp| uncomp > MAX_UNCOMPRESSED_BUF_BYTES)
                    {
                        report.push(
                            ViolationKind::ModelInvalidBuffer,
                            path,
                            format!("{tag_str} IB[{i}] invalid element count/stride ({elem_cnt} x {elem_sz})"),
                        );
                        continue;
                    }
                    let data_end = (base + 16)
                        .checked_add(data_off)
                        .and_then(|start| start.checked_add(data_sz));
                    if (elem_cnt > 0 && data_sz == 0) || data_end.is_none_or(|end| end > b.len()) {
                        report.push(
                            ViolationKind::ModelInvalidBuffer,
                            path,
                            format!("{tag_str} IB[{i}] data slice out of bounds (off={data_off}, sz={data_sz}, len={})", b.len()),
                        );
                        continue;
                    }
                    ib_elem_caps.push(elem_cnt);
                    ib_byte_caps.push(elem_cnt.saturating_mul(elem_sz as u64));
                    ib_elem_strides.push(elem_sz as u64);
                }
            }
            b"MVTX" => {
                mvtx_count += 1;
                if blk.data.is_empty() || blk.data.len() > policy.max_bundle_bytes {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        format!("MVTX block has invalid size {} bytes", blk.data.len()),
                    );
                }
            }
            b"MIDX" => {
                midx_count += 1;
                if blk.data.is_empty() || blk.data.len() > policy.max_bundle_bytes {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        format!("MIDX block has invalid size {} bytes", blk.data.len()),
                    );
                }
            }
            b"MDAT" => {
                mdat_count += 1;
            }
            b"DATA" if include_data_block => {
                mdat_count += 1;
            }
            _ => {}
        }
    }

    if (mvtx_count > 0 || midx_count > 0)
        && (mvtx_count == 0
            || midx_count == 0
            || mdat_count == 0
            || mvtx_count < midx_count
            || midx_count < mdat_count
            || mvtx_count > 512)
    {
        report.push(
            ViolationKind::ModelInvalidBuffer,
            path,
            format!(
                "invalid mesh stream block counts (MVTX={mvtx_count}, MIDX={midx_count}, MDAT={mdat_count})"
            ),
        );
    }

    // Validate drawcall vertex/index ranges and buffer handles inside MDAT (and DATA for `.vmesh_c`).
    let has_vbib = !vb_elem_caps.is_empty() || !ib_elem_caps.is_empty();
    let max_vb_cap = vb_elem_caps.iter().copied().max();
    let max_ib_cap = ib_elem_caps.iter().copied().max();
    if require_geometry && mvtx_count == 0
        && (max_vb_cap.unwrap_or(0) < 3 || max_ib_cap.unwrap_or(0) < 3)
    {
        report.push(ViolationKind::ModelEmptyMesh, path, "Accessory lacks vertex or index data");
    }

    for blk in &vrf.blocks {
        let is_scene_blk = &blk.tag == b"MDAT" || (include_data_block && &blk.tag == b"DATA");
        if !is_scene_blk {
            continue;
        }
        let Ok(doc) = Kv3Document::parse(&blk.data) else {
            continue;
        };
        let Some(Kv3Value::Array(scenes)) = doc.root.get("m_sceneObjects").map(|n| &n.value) else {
            continue;
        };
        for scene in scenes {
            let scene_bounds = match (
                scene.get("m_vMinBounds").and_then(kv3_as_vec3),
                scene.get("m_vMaxBounds").and_then(kv3_as_vec3),
            ) {
                (Some(lo), Some(hi))
                    if lo.iter().all(|v| v.is_finite()) && hi.iter().all(|v| v.is_finite()) =>
                {
                    Some((lo, hi))
                }
                _ => None,
            };

            let Some(Kv3Value::Array(dcs)) = scene.get("m_drawCalls").map(|n| &n.value) else {
                continue;
            };
            let mut scene_drawn_min = [f32::INFINITY; 3];
            let mut scene_drawn_max = [f32::NEG_INFINITY; 3];
            let mut saw_drawn_pos = false;
            for dc in dcs {
                let v_cnt = dc.get("m_nVertexCount").and_then(kv3_as_u64).unwrap_or(0);
                let i_cnt = dc.get("m_nIndexCount").and_then(kv3_as_u64).unwrap_or(0);
                let start_i = dc.get("m_nStartIndex").and_then(kv3_as_u64).unwrap_or(0);
                let base_v = dc.get("m_nBaseVertex").and_then(kv3_as_i64).unwrap_or(0);

                if let Some(alpha_node) = dc.get("m_flAlpha") {
                    match kv3_as_f64(alpha_node) {
                        Some(alpha) if !alpha.is_finite() || alpha < policy.min_material_opacity => {
                            report.push(
                                ViolationKind::MaterialTooTransparent,
                                path,
                                format!(
                                    "MDAT drawcall m_flAlpha={alpha:.3} below {:.2} visibility floor",
                                    policy.min_material_opacity
                                ),
                            );
                        }
                        None => {
                            report.push(
                                ViolationKind::CorruptResource,
                                path,
                                "MDAT drawcall m_flAlpha has unexpected KV3 type",
                            );
                        }
                        _ => {}
                    }
                }

                if base_v < 0 {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        format!("MDAT drawcall has negative m_nBaseVertex ({base_v})"),
                    );
                    continue;
                }
                let base_v_u64 = base_v as u64;
                let Some(v_end) = base_v_u64.checked_add(v_cnt) else {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        "MDAT drawcall vertex range integer overflow",
                    );
                    continue;
                };
                let Some(i_end) = start_i.checked_add(i_cnt) else {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        "MDAT drawcall index range integer overflow",
                    );
                    continue;
                };
                if v_end > policy.max_model_vertices {
                    report.push(
                        ViolationKind::ModelTooComplex,
                        path,
                        format!(
                            "MDAT drawcall vertex end {v_end} exceeds {} cap",
                            policy.max_model_vertices
                        ),
                    );
                }
                if i_cnt > max_indices || i_end > max_indices {
                    report.push(
                        ViolationKind::ModelTooComplex,
                        path,
                        format!("MDAT drawcall index range {start_i}..{i_end} exceeds {max_indices} cap"),
                    );
                }

                // Check per-drawcall vertex buffer handle(s).
                let mut checked_specific_vb = false;
                if let Some(Kv3Value::Array(vbs)) = dc.get("m_vertexBuffers").map(|n| &n.value) {
                    for vb_ref in vbs {
                        let Some(h) = vb_ref.get("m_hBuffer").and_then(kv3_as_i64) else {
                            continue;
                        };
                        let bind_off_opt = vb_ref.get("m_nBindOffsetBytes").and_then(kv3_as_i64);
                        if let Some(bind_off) = bind_off_opt
                            && bind_off < 0
                        {
                            report.push(
                                ViolationKind::ModelInvalidBuffer,
                                path,
                                format!("MDAT drawcall has negative VB bind offset ({bind_off})"),
                            );
                        }
                        if h < 0 {
                            report.push(
                                ViolationKind::ModelInvalidBuffer,
                                path,
                                format!("MDAT drawcall has negative VB handle ({h})"),
                            );
                            continue;
                        }
                        let vb_idx = h as usize;
                        if has_vbib && !vb_elem_caps.is_empty() {
                            checked_specific_vb = true;
                            let Some(&cap) = vb_elem_caps.get(vb_idx) else {
                                report.push(
                                    ViolationKind::ModelInvalidBuffer,
                                    path,
                                    format!(
                                        "MDAT drawcall VB handle {vb_idx} out of bounds (vb_count={})",
                                        vb_elem_caps.len()
                                    ),
                                );
                                continue;
                            };
                            let bind_off_u64 = bind_off_opt.unwrap_or(0).max(0) as u64;
                            if let (Some(&byte_cap), Some(&elem_stride)) =
                                (vb_byte_caps.get(vb_idx), vb_elem_strides.get(vb_idx))
                            {
                                let span_end = v_end
                                    .checked_mul(elem_stride)
                                    .and_then(|bytes| bind_off_u64.checked_add(bytes));
                                if (bind_off_u64 > 0 && bind_off_u64 >= byte_cap)
                                    || span_end.is_none_or(|end| end > byte_cap)
                                {
                                    report.push(
                                        ViolationKind::ModelInvalidBuffer,
                                        path,
                                        format!(
                                            "MDAT drawcall VB[{vb_idx}] bind offset {bind_off_u64} + range {base_v_u64}..{v_end} (stride {elem_stride}) exceeds buffer byte length {byte_cap}"
                                        ),
                                    );
                                }
                            }
                            if v_end > cap {
                                report.push(
                                    ViolationKind::ModelInvalidBuffer,
                                    path,
                                    format!(
                                        "MDAT drawcall vertex range {base_v_u64}..{v_end} exceeds VB[{vb_idx}] capacity {cap}"
                                    ),
                                );
                            }
                            // Check drawn uncompressed VB POSITION slice against declared MDAT scene bounds.
                            if let (Some((lo, hi)), Some(Some((vdata, stride, p_off)))) =
                                (scene_bounds, vb_pos_slices.get(vb_idx))
                                && v_cnt > 0
                                && *stride > 0
                            {
                                let mut dc_min = [f32::INFINITY; 3];
                                let mut dc_max = [f32::NEG_INFINITY; 3];
                                let mut dc_has_pos = false;
                                let mut dc_oob = false;
                                for idx in base_v_u64..v_end {
                                    let Some(v_byte_off) = (idx as usize)
                                        .checked_mul(*stride)
                                        .and_then(|o| o.checked_add(bind_off_u64 as usize))
                                        .and_then(|o| o.checked_add(*p_off))
                                    else {
                                        dc_oob = true;
                                        break;
                                    };
                                    if v_byte_off.saturating_add(12) > vdata.len() {
                                        dc_oob = true;
                                        break;
                                    }
                                    let x = f32::from_le_bytes(vdata[v_byte_off..v_byte_off + 4].try_into().unwrap());
                                    let y = f32::from_le_bytes(vdata[v_byte_off + 4..v_byte_off + 8].try_into().unwrap());
                                    let z = f32::from_le_bytes(vdata[v_byte_off + 8..v_byte_off + 12].try_into().unwrap());
                                    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                                        continue;
                                    }
                                    let p = [x, y, z];
                                    for k in 0..3 {
                                        dc_min[k] = dc_min[k].min(p[k]);
                                        dc_max[k] = dc_max[k].max(p[k]);
                                    }
                                    dc_has_pos = true;
                                }
                                if !dc_oob && dc_has_pos {
                                    for k in 0..3 {
                                        scene_drawn_min[k] = scene_drawn_min[k].min(dc_min[k]);
                                        scene_drawn_max[k] = scene_drawn_max[k].max(dc_max[k]);
                                    }
                                    saw_drawn_pos = true;
                                    let declared_h = (hi[2] - lo[2]).max(0.0);
                                    let declared_horiz = (hi[0] - lo[0]).max(hi[1] - lo[1]).max(0.0);
                                    let declared_span = declared_horiz.max(declared_h).max(1.0);
                                    let tol = declared_span * 0.5 + 16.0;
                                    let outside = dc_min[0] < lo[0] - tol
                                        || dc_max[0] > hi[0] + tol
                                        || dc_min[1] < lo[1] - tol
                                        || dc_max[1] > hi[1] + tol
                                        || dc_min[2] < lo[2] - tol
                                        || dc_max[2] > hi[2] + tol;
                                    if outside {
                                        report.push(
                                            ViolationKind::ModelInvalidBuffer,
                                            path,
                                            format!(
                                                "VB[{vb_idx}] drawn vertex bounds ({dc_min:?}..{dc_max:?}) fall outside declared MDAT bounds ({lo:?}..{hi:?})"
                                            ),
                                        );
                                    }
                                }
                            }
                        } else if mvtx_count > 0 && vb_idx >= mvtx_count {
                            report.push(
                                ViolationKind::ModelInvalidBuffer,
                                path,
                                format!(
                                    "MDAT drawcall VB handle {vb_idx} exceeds MVTX stream count {mvtx_count}"
                                ),
                            );
                        }
                    }
                }
                if !checked_specific_vb
                    && let Some(cap) = max_vb_cap
                    && v_end > cap
                {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        format!(
                            "MDAT drawcall vertex range {base_v_u64}..{v_end} exceeds VB capacity {cap}"
                        ),
                    );
                }

                // Check per-drawcall index buffer handle.
                let mut checked_specific_ib = false;
                if let Some(ib_ref) = dc.get("m_indexBuffer")
                    && let Some(h) = ib_ref.get("m_hBuffer").and_then(kv3_as_i64)
                {
                    let ib_bind_off_opt = ib_ref.get("m_nBindOffsetBytes").and_then(kv3_as_i64);
                    if let Some(bind_off) = ib_bind_off_opt
                        && bind_off < 0
                    {
                        report.push(
                            ViolationKind::ModelInvalidBuffer,
                            path,
                            format!("MDAT drawcall has negative IB bind offset ({bind_off})"),
                        );
                    }
                    if h < 0 {
                        report.push(
                            ViolationKind::ModelInvalidBuffer,
                            path,
                            format!("MDAT drawcall has negative IB handle ({h})"),
                        );
                    } else {
                        let ib_idx = h as usize;
                        if has_vbib && !ib_elem_caps.is_empty() {
                            checked_specific_ib = true;
                            let Some(&cap) = ib_elem_caps.get(ib_idx) else {
                                report.push(
                                    ViolationKind::ModelInvalidBuffer,
                                    path,
                                    format!(
                                        "MDAT drawcall IB handle {ib_idx} out of bounds (ib_count={})",
                                        ib_elem_caps.len()
                                    ),
                                );
                                continue;
                            };
                            let ib_bind_off_u64 = ib_bind_off_opt.unwrap_or(0).max(0) as u64;
                            if let (Some(&byte_cap), Some(&ib_stride)) =
                                (ib_byte_caps.get(ib_idx), ib_elem_strides.get(ib_idx))
                            {
                                let span_end = i_end
                                    .checked_mul(ib_stride)
                                    .and_then(|bytes| ib_bind_off_u64.checked_add(bytes));
                                if (ib_bind_off_u64 > 0 && ib_bind_off_u64 >= byte_cap)
                                    || span_end.is_none_or(|end| end > byte_cap)
                                {
                                    report.push(
                                        ViolationKind::ModelInvalidBuffer,
                                        path,
                                        format!(
                                            "MDAT drawcall IB[{ib_idx}] bind offset {ib_bind_off_u64} + range {start_i}..{i_end} (stride {ib_stride}) exceeds buffer byte length {byte_cap}"
                                        ),
                                    );
                                }
                            }
                            if i_end > cap {
                                report.push(
                                    ViolationKind::ModelInvalidBuffer,
                                    path,
                                    format!(
                                        "MDAT drawcall index range {start_i}..{i_end} exceeds IB[{ib_idx}] capacity {cap}"
                                    ),
                                );
                            }
                        } else if midx_count > 0 && ib_idx >= midx_count {
                            report.push(
                                ViolationKind::ModelInvalidBuffer,
                                path,
                                format!(
                                    "MDAT drawcall IB handle {ib_idx} exceeds MIDX stream count {midx_count}"
                                ),
                            );
                        }
                    }
                }
                if !checked_specific_ib
                    && let Some(cap) = max_ib_cap
                    && i_end > cap
                {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        format!(
                            "MDAT drawcall index range {start_i}..{i_end} exceeds IB capacity {cap}"
                        ),
                    );
                }
            }
            if saw_drawn_pos
                && let Some((lo, hi)) = scene_bounds
            {
                let declared_h = (hi[2] - lo[2]).max(0.0);
                let actual_h = (scene_drawn_max[2] - scene_drawn_min[2]).max(0.0);
                let declared_horiz = (hi[0] - lo[0]).max(hi[1] - lo[1]).max(0.0);
                let actual_horiz = (scene_drawn_max[0] - scene_drawn_min[0])
                    .max(scene_drawn_max[1] - scene_drawn_min[1])
                    .max(0.0);
                let spoofed_tiny = (declared_h > 4.0 && actual_h < declared_h * 0.25)
                    || (declared_horiz > 4.0 && actual_horiz < declared_horiz * 0.15);
                if spoofed_tiny {
                    report.push(
                        ViolationKind::ModelInvalidBuffer,
                        path,
                        format!(
                            "drawn scene vertex bounds ({scene_drawn_min:?}..{scene_drawn_max:?}) contradict declared MDAT bounds ({lo:?}..{hi:?})"
                        ),
                    );
                }
            }
        }
    }
}

fn validate_material(
    policy: &SafetyPolicy,
    path: &str,
    bytes: &[u8],
    stock_vpk: Option<&VpkArchive>,
    target_hero_slug: Option<&str>,
    bundle_keys: &HashSet<String>,
    report: &mut SafetyReport,
) {
    let vrf = match VrfResource::parse(bytes) {
        Ok(v) => v,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return;
        }
    };
    const MAT_BLOCKS: &[[u8; 4]] = &[*b"CTRL", *b"DATA", *b"INSG", *b"RED2", *b"RERL"];
    validate_vrf_tags(path, &vrf, MAT_BLOCKS, report);
    validate_rerl(
        policy,
        path,
        &vrf,
        stock_vpk,
        target_hero_slug,
        bundle_keys,
        None,
        report,
    );

    let Some(data_blk) = vrf.blocks.iter().find(|b| &b.tag == b"DATA") else {
        report.push(
            ViolationKind::CorruptResource,
            path,
            "vmat_c missing DATA block",
        );
        return;
    };
    let doc = match Kv3Document::parse(&data_blk.data) {
        Ok(d) => d,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return;
        }
    };

    if doc.has_duplicate_keys() {
        report.push(
            ViolationKind::CorruptResource,
            path,
            "vmat_c DATA KV3 contains duplicate object keys",
        );
    }

    let shader_raw = doc
        .root
        .get("m_shaderName")
        .and_then(Kv3Node::as_str)
        .unwrap_or("")
        .trim();
    let shader_name = shader_raw.to_ascii_lowercase();
    let bad_shader_path = shader_name.is_empty()
        || shader_name.contains('\\')
        || shader_name.contains('\0')
        || shader_name.contains(':')
        || shader_name.starts_with('/')
        || shader_name.contains("//")
        || shader_name.split('/').any(|s| s == ".." || s == ".");
    let (shader_prefix_ok, shader_base) = match shader_name.rsplit_once('/') {
        None => (true, shader_name.as_str()),
        Some((dir, base)) => (
            matches!(dir, "shaders" | "citadel" | "shaders/citadel"),
            base,
        ),
    };
    if bad_shader_path || !shader_prefix_ok || !ALLOWED_HERO_SHADERS.contains(&shader_base) {
        report.push(
            ViolationKind::MaterialDisallowedShader,
            path,
            format!("material uses disallowed shader '{shader_raw}'"),
        );
    }

    let mut is_translucent = false;
    let mut is_alpha_test = false;
    if let Some(Kv3Value::Array(ints)) = doc.root.get("m_intParams").map(|n| &n.value) {
        for param in ints {
            let name = param.get("m_name").and_then(Kv3Node::as_str).unwrap_or("");
            let name_lower = name.to_ascii_lowercase();
            let val = match param.get("m_nValue") {
                Some(v_node) => match kv3_as_i64(v_node) {
                    Some(v) => v,
                    None => {
                        report.push(
                            ViolationKind::CorruptResource,
                            path,
                            format!("material int param {name} has unexpected/overflowing KV3 type"),
                        );
                        continue;
                    }
                },
                None => 0,
            };
            if matches!(
                name_lower.as_str(),
                "f_disable_z_buffering"
                    | "f_ignorez"
                    | "f_disable_z_write"
                    | "f_disable_z_test"
                    | "f_no_z_test"
            ) && val != 0
            {
                report.push(
                    ViolationKind::MaterialNoZBuffer,
                    path,
                    format!("material sets {name} != 0 (wallhack/X-ray/no-zwrite disallowed)"),
                );
            }
            if matches!(name_lower.as_str(), "f_translucent" | "f_additive_blend") && val != 0 {
                is_translucent = true;
            }
            if name_lower == "f_alpha_test" && val != 0 {
                is_alpha_test = true;
            }
        }
    }

    let mut saw_opacity_param = false;
    if let Some(Kv3Value::Array(floats)) = doc.root.get("m_floatParams").map(|n| &n.value) {
        for param in floats {
            let name = param.get("m_name").and_then(Kv3Node::as_str).unwrap_or("");
            let name_lower = name.to_ascii_lowercase();
            let val = match param.get("m_flValue") {
                Some(v_node) => match kv3_as_f64(v_node) {
                    Some(v) => v,
                    None => {
                        report.push(
                            ViolationKind::CorruptResource,
                            path,
                            format!("material float param {name} has unexpected KV3 type"),
                        );
                        continue;
                    }
                },
                None => 1.0,
            };
            if !val.is_finite() {
                report.push(
                    ViolationKind::CorruptResource,
                    path,
                    format!("material float param {name} is non-finite (NaN/Inf)"),
                );
                continue;
            }
            let is_exact_opacity = matches!(
                name_lower.as_str(),
                "g_flopacityscale"
                    | "g_flopacityscale1"
                    | "g_flopacityscale2"
                    | "g_flopacityscale3"
                    | "g_flopacity"
                    | "g_flalpha"
                    | "g_fltranslucency"
            );
            let is_opacity_param = is_exact_opacity
                || (is_translucent
                    && (name_lower.contains("opacity") || name_lower.contains("translucency"))
                    && !name_lower.contains("scroll")
                    && !name_lower.contains("offset")
                    && !name_lower.contains("texcoord")
                    && !name_lower.contains("rotation"));
            if is_exact_opacity {
                saw_opacity_param = true;
            }
            if is_opacity_param && val < policy.min_material_opacity {
                report.push(
                    ViolationKind::MaterialTooTransparent,
                    path,
                    format!(
                        "material {name}={val:.3} is below {:.2} visibility floor (translucent={is_translucent})",
                        policy.min_material_opacity
                    ),
                );
            }
            if is_alpha_test && name_lower == "g_flalphatestreference" && val >= 0.90 {
                report.push(
                    ViolationKind::MaterialTooTransparent,
                    path,
                    format!(
                        "material F_ALPHA_TEST with {name}={val:.3} >= 0.90 culls geometry"
                    ),
                );
            }
            if (name_lower.contains("selfillumscale")
                || name_lower.contains("selfillumbrightness")
                || name_lower.contains("bloom")
                || name_lower.contains("emissive"))
                && (val > 20.0 || val < -1.0)
            {
                report.push(
                    ViolationKind::MaterialDisallowedShader,
                    path,
                    format!("material HDR bloom param {name}={val:.2} exceeds 20.0 safety cap"),
                );
            }
        }
    }

    if is_translucent && !saw_opacity_param {
        report.push(
            ViolationKind::MaterialTooTransparent,
            path,
            "material sets F_TRANSLUCENT=1 without an explicit g_flOpacityScale >= visibility floor",
        );
    }

    if let Some(Kv3Value::Array(vecs)) = doc.root.get("m_vectorParams").map(|n| &n.value) {
        for param in vecs {
            let name = param.get("m_name").and_then(Kv3Node::as_str).unwrap_or("");
            let name_lower = name.to_ascii_lowercase();
            let Some(Kv3Value::Array(arr)) = param.get("m_value").map(|n| &n.value) else {
                continue;
            };
            let mut vals = Vec::with_capacity(arr.len());
            let mut has_bad_elem = false;
            for elem in arr {
                match kv3_as_f64(elem) {
                    Some(v) if v.is_finite() => vals.push(v),
                    _ => {
                        has_bad_elem = true;
                        break;
                    }
                }
            }
            if has_bad_elem {
                report.push(
                    ViolationKind::CorruptResource,
                    path,
                    format!("material vector param {name} contains non-finite or non-numeric element"),
                );
                continue;
            }
            let is_emissive_vec = name_lower.contains("illum")
                || name_lower.contains("emissive")
                || name_lower.contains("glow")
                || name_lower.contains("bloom");
            let is_color_param = (is_emissive_vec
                || name_lower.contains("color")
                || name_lower.contains("tint")
                || name_lower.contains("albedo"))
                && !name_lower.contains("position")
                && !name_lower.contains("offset")
                && (is_emissive_vec || !name_lower.contains("scale"))
                && !name_lower.contains("speed")
                && !name_lower.contains("sphere")
                && !name_lower.contains("jitter")
                && !name_lower.contains("range")
                && !name_lower.contains("texcoord");
            if is_color_param && vals.len() >= 3 {
                let max_rgb = vals[0].max(vals[1]).max(vals[2]);
                let min_rgb = vals[0].min(vals[1]).min(vals[2]);
                if max_rgb > 20.0 || min_rgb < -1.0 {
                    report.push(
                        ViolationKind::MaterialDisallowedShader,
                        path,
                        format!(
                            "material vector param {name} RGB range [{min_rgb:.2}, {max_rgb:.2}] outside [-1.0, 20.0] HDR cap"
                        ),
                    );
                }
                // Note: Source 2 `pbr.vfx` serializes Vector3 tints with unused w=0.0 (even when
                // F_TRANSLUCENT=1); catch negative alpha, explicit low-alpha tints (0 < w < min_opacity),
                // and any zero-alpha RGBA/alpha color param.
                if vals.len() >= 4 {
                    let alpha = vals[3];
                    let explicit_rgba = name_lower.contains("rgba") || name_lower.contains("alpha");
                    if alpha < 0.0
                        || (alpha > 0.0 && alpha < policy.min_material_opacity)
                        || (explicit_rgba && alpha < policy.min_material_opacity)
                    {
                        report.push(
                            ViolationKind::MaterialTooTransparent,
                            path,
                            format!(
                                "material vector param {name} alpha={alpha:.3} is below {:.2} visibility floor",
                                policy.min_material_opacity
                            ),
                        );
                    }
                }
            }
        }
    }

    if let Some(Kv3Value::Array(dyn_params)) = doc.root.get("m_dynamicParams").map(|n| &n.value) {
        for param in dyn_params {
            let name = param.get("m_name").and_then(Kv3Node::as_str).unwrap_or("");
            let nl = name.to_ascii_lowercase();
            let blocks_visibility = nl.contains("opacity")
                || nl.contains("alpha")
                || nl.contains("translucent")
                || nl.contains("translucency")
                || nl.contains("disable_z")
                || nl.contains("ignorez")
                || nl.contains("z_write")
                || nl.contains("z_test")
                || nl.contains("displacement");
            if blocks_visibility {
                report.push(
                    ViolationKind::MaterialTooTransparent,
                    path,
                    format!("material m_dynamicParams overrides protected parameter '{name}'"),
                );
            }
        }
    }

    if let Some(Kv3Value::Array(dyn_tex)) =
        doc.root.get("m_dynamicTextureParams").map(|n| &n.value)
    {
        for param in dyn_tex {
            let name = param.get("m_name").and_then(Kv3Node::as_str).unwrap_or("");
            let nl = name.to_ascii_lowercase();
            if nl.contains("opacity")
                || nl.contains("alpha")
                || nl.contains("translucent")
                || nl.contains("translucency")
                || nl.contains("color")
            {
                report.push(
                    ViolationKind::MaterialTooTransparent,
                    path,
                    format!(
                        "material m_dynamicTextureParams overrides protected texture '{name}'"
                    ),
                );
            }
        }
    }
}

fn validate_texture(
    policy: &SafetyPolicy,
    path: &str,
    bytes: &[u8],
    report: &mut SafetyReport,
) -> u64 {
    let vrf = match VrfResource::parse(bytes) {
        Ok(v) => v,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return 0;
        }
    };
    const TEX_BLOCKS: &[[u8; 4]] = &[*b"CTRL", *b"DATA", *b"MKS ", *b"RED2", *b"STAT"];
    validate_vrf_tags(path, &vrf, TEX_BLOCKS, report);

    let Some(data_blk) = vrf.blocks.iter().find(|b| &b.tag == b"DATA") else {
        report.push(
            ViolationKind::CorruptResource,
            path,
            "vtex_c missing DATA block",
        );
        return 0;
    };
    // Source 2 VTEX DATA header (40 bytes):
    // [0..2] version (u16), [2..4] flags (u16), [4..20] reflectivity (f32[4]),
    // [20..22] width (u16), [22..24] height (u16), [24..26] depth (u16),
    // [26] format (u8), [27] mip_count (u8), [28..32] picmip0_res (u32),
    // [32..36] extra_data_offset (u32, relative to byte 32), [36..40] extra_data_count (u32).
    if data_blk.data.len() < 40 {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            format!(
                "vtex_c DATA header shorter than 40 bytes ({} bytes)",
                data_blk.data.len()
            ),
        );
        return 0;
    }
    let d = &data_blk.data;
    let version = u16::from_le_bytes(d[0..2].try_into().unwrap());
    let flags = u16::from_le_bytes(d[2..4].try_into().unwrap());
    for i in 0..4 {
        let refl = f32::from_le_bytes(d[4 + i * 4..8 + i * 4].try_into().unwrap());
        if !refl.is_finite() {
            report.push(
                ViolationKind::TextureCorruptPayload,
                path,
                "vtex_c header contains non-finite reflectivity float",
            );
            return 0;
        }
    }
    let width = u16::from_le_bytes(d[20..22].try_into().unwrap());
    let height = u16::from_le_bytes(d[22..24].try_into().unwrap());
    let depth = u16::from_le_bytes(d[24..26].try_into().unwrap());
    let fmt = d[26];
    let mip_count = d[27];
    let extra_rel = u32::from_le_bytes(d[32..36].try_into().unwrap()) as usize;
    let extra_cnt = u32::from_le_bytes(d[36..40].try_into().unwrap()) as usize;

    if version != 1 {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            format!("unsupported vtex_c header version {version} (expected 1)"),
        );
        return 0;
    }
    if width == 0
        || height == 0
        || depth == 0
        || depth > 64
        || width > policy.max_texture_dim
        || height > policy.max_texture_dim
    {
        report.push(
            ViolationKind::TextureInvalidDim,
            path,
            format!(
                "texture dimensions {width}x{height}x{depth} out of allowed 1..={} (depth 1..=64) range",
                policy.max_texture_dim
            ),
        );
        return 0;
    }

    let is_texture_array = (flags & 0x40) != 0;
    let max_dim = if is_texture_array {
        width.max(height).max(1)
    } else {
        width.max(height).max(depth).max(1)
    };
    let max_possible_mips = (16 - max_dim.leading_zeros()) as u8;
    if mip_count == 0 || mip_count > max_possible_mips.saturating_add(1) || mip_count > 16 {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            format!("invalid vtex_c mip_count={mip_count} for {width}x{height}x{depth}"),
        );
        return 0;
    }

    // Validate all VTEX extra-data descriptors strictly inside `data_blk.data`.
    let mut compressed_mips_total: Option<u64> = None;
    let mut saw_compressed_mips_entry = false;
    if extra_cnt > 32 {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            format!("vtex_c extra_data_count {extra_cnt} exceeds 32 cap"),
        );
    } else if extra_cnt > 0 {
        let table_start = 32usize.checked_add(extra_rel);
        let table_end = table_start
            .and_then(|s| extra_cnt.checked_mul(12).and_then(|sz| s.checked_add(sz)));
        if table_end.is_none_or(|end| end > d.len()) {
            report.push(
                ViolationKind::TextureCorruptPayload,
                path,
                "vtex_c extra_data table out of bounds",
            );
        } else {
            let start = table_start.unwrap();
            for i in 0..extra_cnt {
                let entry_base = start + i * 12;
                let etype = u32::from_le_bytes(d[entry_base..entry_base + 4].try_into().unwrap());
                let erel = u32::from_le_bytes(d[entry_base + 4..entry_base + 8].try_into().unwrap())
                    as usize;
                let esz = u32::from_le_bytes(d[entry_base + 8..entry_base + 12].try_into().unwrap())
                    as usize;
                let payload_start = (entry_base + 4).checked_add(erel);
                let payload_end = payload_start.and_then(|ps| ps.checked_add(esz));
                if payload_end.is_none_or(|end| end > d.len()) {
                    report.push(
                        ViolationKind::TextureCorruptPayload,
                        path,
                        format!("vtex_c extra_data[{i}] (type={etype}) out of bounds"),
                    );
                    continue;
                }
                // ExtraDataType 5 = COMPRESSED_MIP_SIZE
                if etype == 5 {
                    if saw_compressed_mips_entry {
                        report.push(
                            ViolationKind::TextureCorruptPayload,
                            path,
                            "vtex_c contains duplicate COMPRESSED_MIP_SIZE extra_data entries",
                        );
                        continue;
                    }
                    saw_compressed_mips_entry = true;
                    let slice = &d[payload_start.unwrap()..payload_end.unwrap()];
                    if slice.len() < 12 {
                        report.push(
                            ViolationKind::TextureCorruptPayload,
                            path,
                            "vtex_c COMPRESSED_MIP_SIZE block shorter than 12 bytes",
                        );
                        continue;
                    }
                    let compressed_flag = u32::from_le_bytes(slice[0..4].try_into().unwrap());
                    let mip_sizes_offset =
                        u32::from_le_bytes(slice[4..8].try_into().unwrap()) as usize;
                    let num_mips = u32::from_le_bytes(slice[8..12].try_into().unwrap()) as usize;
                    let array_start = 4usize.checked_add(mip_sizes_offset);
                    let array_end = array_start.and_then(|s| {
                        num_mips.checked_mul(4).and_then(|len| s.checked_add(len))
                    });
                    if num_mips > 16
                        || (compressed_flag != 0 && num_mips != mip_count as usize)
                        || ((compressed_flag != 0 || num_mips > 0)
                            && (array_start.is_none_or(|s| s < 12)
                                || array_end.is_none_or(|e| e > slice.len())))
                    {
                        report.push(
                            ViolationKind::TextureCorruptPayload,
                            path,
                            format!(
                                "vtex_c COMPRESSED_MIP_SIZE invalid offset={mip_sizes_offset} num_mips={num_mips} (expected {mip_count})"
                            ),
                        );
                        continue;
                    }
                    if compressed_flag != 0 {
                        let start = array_start.unwrap();
                        let mut sum = 0u64;
                        let mut has_zero_mip = false;
                        for m in 0..num_mips {
                            let sz = u32::from_le_bytes(
                                slice[start + m * 4..start + (m + 1) * 4]
                                    .try_into()
                                    .unwrap(),
                            ) as u64;
                            if sz == 0 {
                                has_zero_mip = true;
                            }
                            sum = sum.saturating_add(sz);
                        }
                        if has_zero_mip {
                            report.push(
                                ViolationKind::TextureCorruptPayload,
                                path,
                                "vtex_c COMPRESSED_MIP_SIZE contains zero-byte mip entry",
                            );
                            continue;
                        }
                        compressed_mips_total = Some(sum);
                    }
                }
            }
        }
    }

    // Validate image format enum and trailing mip payload bounds against actual bytes.
    let actual_tail = vrf.trailing_data.len() as u64;
    if fmt == 16 || fmt == 18 {
        if mip_count != 1 || depth != 1 || (flags & 0x10) != 0 {
            report.push(
                ViolationKind::TextureCorruptPayload,
                path,
                format!(
                    "vtex_c PNG format {fmt} requires mip_count=1, depth=1, non-cubemap (got mips={mip_count}, depth={depth}, flags=0x{flags:x})"
                ),
            );
        }
        // PNG-encoded VTEX payload: verify PNG signature, IHDR dimensions/CRC, and chunk structure.
        validate_vtex_png_payload(path, &vrf.trailing_data, width, height, fmt, report);
    } else if let Some(expected_uncomp) =
        expected_vtex_payload_bytes(width, height, depth, fmt, mip_count, flags)
    {
        if let Some(comp_total) = compressed_mips_total {
            if comp_total == 0
                || comp_total > actual_tail
                || actual_tail > comp_total.saturating_add(4096)
                || comp_total > expected_uncomp.saturating_add(65536)
            {
                report.push(
                    ViolationKind::TextureCorruptPayload,
                    path,
                    format!(
                        "vtex_c compressed mip size total ({comp_total} B) invalid for payload ({actual_tail} B, uncompressed {expected_uncomp} B)"
                    ),
                );
            }
        } else if actual_tail < expected_uncomp || actual_tail > expected_uncomp.saturating_add(4096)
        {
            report.push(
                ViolationKind::TextureCorruptPayload,
                path,
                format!(
                    "vtex_c payload size ({actual_tail} B) mismatches expected mip chain ({expected_uncomp} B) for {width}x{height}x{depth} fmt={fmt} mips={mip_count}"
                ),
            );
        }
    } else {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            format!("unsupported vtex_c image format enum {fmt}"),
        );
    }

    // Format-accurate GPU VRAM estimate (BC7/DXT5 = 1 B/px, DXT1/BC4 = 0.5 B/px, RGBA8 = 4 B/px).
    // Falls back to RGBA8+mips only for PNG-backed UI textures or unrecognized format enums.
    if let Some(expected) = expected_vtex_payload_bytes(width, height, depth, fmt, mip_count, flags)
    {
        return expected;
    }
    let faces = if (flags & 0x10) != 0 { 6u64 } else { 1u64 };
    let base_px = (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(depth.max(1) as u64)
        .saturating_mul(faces);
    base_px.saturating_mul(4).saturating_mul(4) / 3
}

fn expected_vtex_payload_bytes(
    width: u16,
    height: u16,
    depth: u16,
    fmt: u8,
    mips: u8,
    flags: u16,
) -> Option<u64> {
    enum Layout {
        Block4x4(u64),
        Pixel(u64),
    }
    let layout = match fmt {
        1 | 23 | 25 | 27 => Layout::Block4x4(8),   // DXT1, ETC2, R11_EAC, ATI1N/BC4
        2 | 19 | 20 | 21 | 24 | 26 => Layout::Block4x4(16), // DXT5, BC6H, BC7, ATI2N/BC5, ETC2_EAC, RG11_EAC
        3 => Layout::Pixel(1),                     // I8
        5 | 8 | 22 => Layout::Pixel(2),            // R16, R16F, IA88
        4 | 6 | 9 | 11 | 28 => Layout::Pixel(4),   // RGBA8888, RG1616, RG1616F, R32F, BGRA8888
        7 | 10 | 12 => Layout::Pixel(8),           // RGBA16161616, RGBA16161616F, RG3232F
        13 => Layout::Pixel(12),                   // RGB323232F
        14 => Layout::Pixel(16),                   // RGBA32323232F
        _ => return None,
    };
    if mips == 0 || mips > 16 {
        return None;
    }
    let faces = if (flags & 0x10) != 0 { 6u64 } else { 1u64 };
    let is_texture_array = (flags & 0x40) != 0;
    let mut total = 0u64;
    for m in 0..mips {
        let mw = (width as u64).checked_shr(m as u32)?.max(1);
        let mh = (height as u64).checked_shr(m as u32)?.max(1);
        let md = if is_texture_array {
            depth as u64
        } else {
            (depth as u64).checked_shr(m as u32)?.max(1)
        };
        let slice_bytes = match layout {
            Layout::Block4x4(bpb) => mw.div_ceil(4).checked_mul(mh.div_ceil(4))?.checked_mul(bpb)?,
            Layout::Pixel(bpp) => mw.checked_mul(mh)?.checked_mul(bpp)?,
        };
        total = total.checked_add(slice_bytes.checked_mul(md)?.checked_mul(faces)?)?;
    }
    Some(total)
}

fn validate_vtex_png_payload(
    path: &str,
    tail: &[u8],
    expected_w: u16,
    expected_h: u16,
    fmt: u8,
    report: &mut SafetyReport,
) {
    const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if tail.len() < 33 || !tail.starts_with(&PNG_SIG) {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            format!("vtex_c format {fmt} missing valid PNG signature / IHDR"),
        );
        return;
    }
    let ihdr_len = u32::from_be_bytes(tail[8..12].try_into().unwrap());
    if ihdr_len != 13 || &tail[12..16] != b"IHDR" {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            format!("vtex_c format {fmt} PNG missing 13-byte IHDR chunk"),
        );
        return;
    }
    let png_w = u32::from_be_bytes(tail[16..20].try_into().unwrap());
    let png_h = u32::from_be_bytes(tail[20..24].try_into().unwrap());
    if png_w != expected_w as u32 || png_h != expected_h as u32 {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            format!(
                "vtex_c PNG IHDR dimensions {png_w}x{png_h} mismatch VTEX header {expected_w}x{expected_h}"
            ),
        );
    }
    let ihdr_crc_actual = u32::from_be_bytes(tail[29..33].try_into().unwrap());
    let ihdr_crc_expected = crc32(&tail[12..29]);
    if ihdr_crc_actual != ihdr_crc_expected {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            "vtex_c PNG IHDR CRC32 mismatch",
        );
    }
    let bit_depth = tail[24];
    let color_type = tail[25];
    let compression = tail[26];
    let filter_method = tail[27];
    let interlace = tail[28];
    let valid_depth_color = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    };
    if !valid_depth_color || compression != 0 || filter_method != 0 || interlace > 1 {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            format!(
                "vtex_c PNG IHDR has invalid encoding fields (depth={bit_depth}, color={color_type}, comp={compression}, filter={filter_method}, interlace={interlace})"
            ),
        );
    }

    // Walk chunk boundaries to confirm structurally valid IDAT + IEND, CRC32 on every chunk, and exact EOF.
    let mut pos = 8usize;
    let mut saw_idat = false;
    let mut saw_iend = false;
    let mut chunks_seen = 0usize;
    while pos + 12 <= tail.len() {
        chunks_seen += 1;
        if chunks_seen > 4096 {
            report.push(
                ViolationKind::TextureCorruptPayload,
                path,
                "vtex_c PNG exceeds 4096 chunk limit",
            );
            return;
        }
        let clen = u32::from_be_bytes(tail[pos..pos + 4].try_into().unwrap()) as usize;
        let ctype = &tail[pos + 4..pos + 8];
        let Some(next) = pos.checked_add(12).and_then(|p| p.checked_add(clen)) else {
            report.push(
                ViolationKind::TextureCorruptPayload,
                path,
                "vtex_c PNG chunk length overflow",
            );
            return;
        };
        if next > tail.len() {
            report.push(
                ViolationKind::TextureCorruptPayload,
                path,
                "vtex_c PNG chunk truncated past EOF",
            );
            return;
        }
        let chunk_crc_actual = u32::from_be_bytes(tail[next - 4..next].try_into().unwrap());
        let chunk_crc_expected = crc32(&tail[pos + 4..next - 4]);
        if chunk_crc_actual != chunk_crc_expected {
            report.push(
                ViolationKind::TextureCorruptPayload,
                path,
                format!(
                    "vtex_c PNG chunk '{}' CRC32 mismatch",
                    String::from_utf8_lossy(ctype)
                ),
            );
            return;
        }
        if ctype == b"IHDR" && chunks_seen > 1 {
            report.push(
                ViolationKind::TextureCorruptPayload,
                path,
                "vtex_c PNG contains duplicate IHDR chunk",
            );
            return;
        }
        if ctype == b"IDAT" {
            saw_idat = true;
        } else if ctype == b"IEND" {
            if clen != 0 {
                report.push(
                    ViolationKind::TextureCorruptPayload,
                    path,
                    format!("vtex_c PNG IEND chunk has non-zero length {clen}"),
                );
                return;
            }
            saw_iend = true;
            pos = next;
            break;
        }
        pos = next;
    }
    if !saw_idat || !saw_iend || pos != tail.len() {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            "vtex_c PNG missing required IDAT/IEND chunk or has trailing bytes after IEND",
        );
    }
}

#[derive(Debug)]
struct SoundMeta {
    class_name: String,
    fmt: String,
    bits: Option<u32>,
    rate: u32,
    channels: u32,
    loop_start: i32,
    duration: f64,
    sample_count: u64,
    streaming_size: usize,
    has_duplicate_keys: bool,
    invalid_numeric_field: Option<String>,
}

fn parse_sound_meta_from_vrf(vrf: &VrfResource) -> Result<SoundMeta, String> {
    let Some(ctrl) = vrf.blocks.iter().find(|b| &b.tag == b"CTRL") else {
        return Err("vsnd_c missing CTRL block".into());
    };
    let doc = Kv3Document::parse(&ctrl.data).map_err(|e| e.to_string())?;
    let has_duplicate_keys = doc.has_duplicate_keys();
    let class_name = doc
        .root
        .get("_class")
        .and_then(Kv3Node::as_str)
        .unwrap_or("")
        .to_string();
    let Some(vs) = doc.root.get("m_vSound") else {
        return Ok(SoundMeta {
            class_name,
            fmt: String::new(),
            bits: None,
            rate: 0,
            channels: 0,
            loop_start: -1,
            duration: 0.0,
            sample_count: 0,
            streaming_size: 0,
            has_duplicate_keys,
            invalid_numeric_field: None,
        });
    };
    let mut invalid_numeric_field = crate::audio_cdr::check_sound_fields(vs, &vrf.trailing_data).err();
    let parse_u32 = |field: &str, invalid: &mut Option<String>| -> u32 {
        match vs.get(field) {
            None => 0,
            Some(n) => match kv3_as_u64(n).and_then(|v| u32::try_from(v).ok()) {
                Some(v) => v,
                None => {
                    if invalid.is_none() {
                        *invalid = Some(format!("vsnd_c {field} has invalid/overflowing KV3 value"));
                    }
                    0
                }
            },
        }
    };
    let bits = match vs.get("m_nBits") {
        None => None,
        Some(n) => match kv3_as_u64(n).and_then(|v| u32::try_from(v).ok()) {
            Some(v) => Some(v),
            None => {
                invalid_numeric_field = Some("vsnd_c m_nBits has invalid/overflowing KV3 value".into());
                None
            }
        },
    };
    let rate = parse_u32("m_nRate", &mut invalid_numeric_field);
    let channels = parse_u32("m_nChannels", &mut invalid_numeric_field);
    let loop_start = match vs.get("m_nLoopStart") {
        None => -1,
        Some(n) => match kv3_as_i64(n).and_then(|v| i32::try_from(v).ok()) {
            Some(v) => v,
            None => {
                if invalid_numeric_field.is_none() {
                    invalid_numeric_field =
                        Some("vsnd_c m_nLoopStart has invalid/overflowing KV3 value".into());
                }
                -1
            }
        },
    };
    let duration = match vs.get("m_flDuration") {
        None => 0.0,
        Some(n) => match kv3_as_f64(n) {
            Some(v) => v,
            None => {
                if invalid_numeric_field.is_none() {
                    invalid_numeric_field = Some("vsnd_c m_flDuration has invalid KV3 type".into());
                }
                0.0
            }
        },
    };
    let sample_count = match vs.get("m_nSampleCount") {
        None => 0,
        Some(n) => match kv3_as_u64(n) {
            Some(v) => v,
            None => {
                if invalid_numeric_field.is_none() {
                    invalid_numeric_field =
                        Some("vsnd_c m_nSampleCount has invalid/negative KV3 value".into());
                }
                0
            }
        },
    };
    let streaming_size = match vs.get("m_nStreamingSize") {
        None => 0,
        Some(n) => match kv3_as_u64(n).and_then(|v| usize::try_from(v).ok()) {
            Some(v) => v,
            None => {
                if invalid_numeric_field.is_none() {
                    invalid_numeric_field =
                        Some("vsnd_c m_nStreamingSize has invalid/overflowing KV3 value".into());
                }
                0
            }
        },
    };
    Ok(SoundMeta {
        class_name,
        fmt: vs
            .get("m_nFormat")
            .and_then(Kv3Node::as_str)
            .unwrap_or("")
            .to_string(),
        bits,
        rate,
        channels,
        loop_start,
        duration,
        sample_count,
        streaming_size,
        has_duplicate_keys,
        invalid_numeric_field,
    })
}

fn parse_sound_meta(raw: &[u8]) -> Result<SoundMeta, String> {
    let vrf = VrfResource::parse(raw).map_err(|e| e.to_string())?;
    parse_sound_meta_from_vrf(&vrf)
}

#[allow(clippy::too_many_arguments)]
fn validate_sound(
    policy: &SafetyPolicy,
    path: &str,
    bytes: &[u8],
    stock_bytes: Option<&[u8]>,
    stock_vpk: Option<&VpkArchive>,
    target_hero_slug: Option<&str>,
    bundle_keys: &HashSet<String>,
    report: &mut SafetyReport,
) {
    let vrf = match VrfResource::parse(bytes) {
        Ok(v) => v,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return;
        }
    };
    const SND_BLOCKS: &[[u8; 4]] = &[*b"CTRL", *b"DATA", *b"RED2", *b"RERL"];
    validate_vrf_tags(path, &vrf, SND_BLOCKS, report);
    validate_rerl(
        policy,
        path,
        &vrf,
        stock_vpk,
        target_hero_slug,
        bundle_keys,
        None,
        report,
    );

    let meta = match parse_sound_meta_from_vrf(&vrf) {
        Ok(m) => m,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e);
            return;
        }
    };
    let tail = &vrf.trailing_data;

    if meta.has_duplicate_keys {
        report.push(
            ViolationKind::CorruptResource,
            path,
            "vsnd_c CTRL KV3 contains duplicate object keys",
        );
    }
    if let Some(ref err) = meta.invalid_numeric_field {
        report.push(ViolationKind::AudioCorruptStream, path, err.clone());
    }

    if meta.class_name != "CVoiceContainerDefault" {
        report.push(
            ViolationKind::AudioInvalidContainer,
            path,
            format!(
                "unsupported voice container '{}' (expected CVoiceContainerDefault)",
                meta.class_name
            ),
        );
        return;
    }

    if meta.rate < 8000 || meta.rate > 96000 || meta.channels == 0 || meta.channels > 2 {
        report.push(
            ViolationKind::AudioCorruptStream,
            path,
            format!("invalid audio rate={} ch={}", meta.rate, meta.channels),
        );
    }
    if meta.loop_start < -1
        || (meta.loop_start >= 0
            && meta.sample_count > 0
            && (meta.loop_start as u64) >= meta.sample_count)
    {
        report.push(
            ViolationKind::AudioCorruptStream,
            path,
            format!(
                "invalid m_nLoopStart={} for sample_count={}",
                meta.loop_start, meta.sample_count
            ),
        );
    }

    if meta.streaming_size == 0 || meta.streaming_size > tail.len() {
        report.push(
            ViolationKind::AudioCorruptStream,
            path,
            format!(
                "m_nStreamingSize ({}) invalid for payload bytes ({})",
                meta.streaming_size,
                tail.len()
            ),
        );
    }

    let parsed_stock_meta = stock_bytes.and_then(|b| parse_sound_meta(b).ok());
    // Never grant unmatched/VO cues infinite-loop status when `stock_bytes` is absent!
    let stock_loops = parsed_stock_meta
        .as_ref()
        .map(|m| m.loop_start >= 0)
        .unwrap_or(false);
    let stock_dur = parsed_stock_meta
        .as_ref()
        .map(|m| {
            if m.duration.is_finite() {
                m.duration.max(0.0)
            } else {
                0.0
            }
        })
        .unwrap_or(0.0);
    let base_max_dur = if stock_loops {
        policy.max_loop_audio_duration_secs
    } else {
        policy.max_audio_duration_secs
    };
    // Never cap below Valve's own stock cue duration (+15% margin).
    let effective_max_dur = base_max_dur.max(stock_dur * 1.15);

    if !meta.duration.is_finite() || meta.duration <= 0.0 || meta.duration > effective_max_dur {
        report.push(
            ViolationKind::AudioTooLong,
            path,
            format!(
                "audio duration {:.2}s invalid or exceeds {:.2}s ceiling",
                meta.duration, effective_max_dur
            ),
        );
    }

    let mod_loops = meta.loop_start >= 0;
    let allowed_dur = if let Some(stock_meta) = parsed_stock_meta.as_ref() {
        if stock_meta.class_name != "CVoiceContainerDefault" {
            report.push(
                ViolationKind::AudioInvalidContainer,
                path,
                format!(
                    "cannot replace composite stock container '{}' with CVoiceContainerDefault",
                    stock_meta.class_name
                ),
            );
        }
        // One-way loop guard: block turning a non-looping stock cue into an infinite loop,
        // while allowing finite non-looping replacements on looping ability/ult slots
        // (Source 2 stops playback when the ability ends).
        if mod_loops && !stock_loops {
            report.push(
                ViolationKind::AudioLoopMismatch,
                path,
                format!(
                    "disallowed infinite loop on non-looping stock cue: mod loop_start={} vs stock loop_start={}",
                    meta.loop_start, stock_meta.loop_start
                ),
            );
        }
        let s_dur = if stock_meta.duration.is_finite() {
            stock_meta.duration.max(0.0)
        } else {
            0.0
        };
        let allowed = if stock_loops {
            effective_max_dur
        } else {
            (s_dur * policy.max_audio_duration_ratio)
                .max(6.0)
                .min(effective_max_dur)
                .max(s_dur * 1.15)
        };
        if meta.duration.is_finite() && meta.duration > allowed {
            report.push(
                ViolationKind::AudioTooLong,
                path,
                format!(
                    "duration {:.2}s exceeds {:.2}s limit relative to stock {:.2}s",
                    meta.duration, allowed, s_dur
                ),
            );
        }
        allowed
    } else {
        if mod_loops {
            report.push(
                ViolationKind::AudioLoopMismatch,
                path,
                format!(
                    "disallowed infinite loop (loop_start={}) on unmatched/VO audio cue",
                    meta.loop_start
                ),
            );
        }
        effective_max_dur
    };

    // 200ms peak windowed RMS threshold catches silence-padded ear-rape bursts while preserving
    // natural dynamic headroom (+1.5 dB over whole-clip cap, capped at -0.5 dBFS).
    let max_windowed_rms_dbfs = (policy.max_audio_rms_dbfs + 1.5).min(-0.5);
    let effective_len = if meta.streaming_size > 0 && meta.streaming_size <= tail.len() {
        meta.streaming_size
    } else {
        tail.len()
    };
    let payload = &tail[..effective_len];

    match meta.fmt.as_str() {
        "PCM16" => {
            if let Some(bits) = meta.bits
                && bits != 16
            {
                report.push(
                    ViolationKind::AudioCorruptStream,
                    path,
                    format!("PCM16 m_nBits={bits} must be 16"),
                );
            }
            let frame_align = 2usize.saturating_mul(meta.channels.max(1) as usize);
            if !payload.len().is_multiple_of(frame_align) || payload.is_empty() {
                report.push(
                    ViolationKind::AudioCorruptStream,
                    path,
                    format!("PCM16 payload byte length {} is not aligned to {frame_align}-byte frames", payload.len()),
                );
            } else {
                let actual_frames = (payload.len() / frame_align) as u64;
                if meta.sample_count > actual_frames {
                    report.push(
                        ViolationKind::AudioCorruptStream,
                        path,
                        format!(
                            "PCM16 m_nSampleCount ({}) exceeds actual payload frames ({actual_frames})",
                            meta.sample_count
                        ),
                    );
                }
                if meta.loop_start >= 0 && (meta.loop_start as u64) >= actual_frames {
                    report.push(
                        ViolationKind::AudioCorruptStream,
                        path,
                        format!(
                            "PCM16 m_nLoopStart ({}) exceeds actual payload frames ({actual_frames})",
                            meta.loop_start
                        ),
                    );
                }
                if meta.rate > 0 && meta.channels > 0 {
                    let bytes_per_sec = 2.0 * (meta.rate as f64) * (meta.channels as f64);
                    let real_pcm_dur = (payload.len() as f64) / bytes_per_sec;
                    if real_pcm_dur > effective_max_dur || real_pcm_dur > allowed_dur {
                        report.push(
                            ViolationKind::AudioTooLong,
                            path,
                            format!(
                                "actual PCM16 payload duration {real_pcm_dur:.2}s exceeds {:.2}s limit",
                                allowed_dur.min(effective_max_dur)
                            ),
                        );
                    }
                    if meta.sample_count > 0 {
                        let sc_dur = (meta.sample_count as f64) / (meta.rate as f64);
                        if sc_dur > effective_max_dur || sc_dur > allowed_dur {
                            report.push(
                                ViolationKind::AudioTooLong,
                                path,
                                format!(
                                    "PCM16 m_nSampleCount duration {sc_dur:.2}s exceeds {:.2}s limit",
                                    allowed_dur.min(effective_max_dur)
                                ),
                            );
                        }
                    }
                }
                let rms_db = pcm16_rms_dbfs(payload);
                if rms_db > policy.max_audio_rms_dbfs {
                    report.push(
                        ViolationKind::AudioTooLoud,
                        path,
                        format!(
                            "PCM16 RMS {rms_db:.2} dBFS exceeds {:.2} dBFS anti-ear-rape cap",
                            policy.max_audio_rms_dbfs
                        ),
                    );
                }
                let win_rms_db = pcm16_windowed_peak_rms_dbfs(payload, meta.rate, meta.channels);
                if win_rms_db > max_windowed_rms_dbfs {
                    report.push(
                        ViolationKind::AudioTooLoud,
                        path,
                        format!(
                            "PCM16 200ms peak RMS {win_rms_db:.2} dBFS exceeds {max_windowed_rms_dbfs:.2} dBFS anti-burst cap"
                        ),
                    );
                }
            }
        }
        "MP3" => match decode_and_verify_mp3(payload, allowed_dur.min(effective_max_dur)) {
            Ok(decoded) => {
                if decoded.sample_rate != meta.rate || decoded.channels != meta.channels {
                    report.push(
                        ViolationKind::AudioCorruptStream,
                        path,
                        format!(
                            "MP3 header rate/channels ({}/{}) mismatch decoded bitstream ({}/{})",
                            meta.rate, meta.channels, decoded.sample_rate, decoded.channels
                        ),
                    );
                }
                let decoded_frames =
                    (decoded.pcm16_le.len() / (2 * decoded.channels.max(1) as usize)) as u64;
                if meta.sample_count > decoded_frames.saturating_add(4096) {
                    report.push(
                        ViolationKind::AudioCorruptStream,
                        path,
                        format!(
                            "MP3 m_nSampleCount ({}) exceeds decoded frames ({decoded_frames})",
                            meta.sample_count
                        ),
                    );
                }
                if meta.loop_start >= 0 && (meta.loop_start as u64) >= decoded_frames {
                    report.push(
                        ViolationKind::AudioCorruptStream,
                        path,
                        format!(
                            "MP3 m_nLoopStart ({}) exceeds decoded frames ({decoded_frames})",
                            meta.loop_start
                        ),
                    );
                }
                if !decoded.duration_secs.is_finite()
                    || decoded.duration_secs > effective_max_dur
                    || decoded.duration_secs > allowed_dur
                {
                    report.push(
                        ViolationKind::AudioTooLong,
                        path,
                        format!(
                            "decoded MP3 duration {:.2}s exceeds {:.2}s cap",
                            decoded.duration_secs,
                            allowed_dur.min(effective_max_dur)
                        ),
                    );
                }
                if decoded.rms_dbfs > policy.max_audio_rms_dbfs {
                    report.push(
                        ViolationKind::AudioTooLoud,
                        path,
                        format!(
                            "decoded MP3 RMS {:.2} dBFS exceeds {:.2} dBFS anti-ear-rape cap",
                            decoded.rms_dbfs, policy.max_audio_rms_dbfs
                        ),
                    );
                }
                let win_rms_db = pcm16_windowed_peak_rms_dbfs(
                    &decoded.pcm16_le,
                    decoded.sample_rate,
                    decoded.channels,
                );
                if win_rms_db > max_windowed_rms_dbfs {
                    report.push(
                        ViolationKind::AudioTooLoud,
                        path,
                        format!(
                            "decoded MP3 200ms peak RMS {win_rms_db:.2} dBFS exceeds {max_windowed_rms_dbfs:.2} dBFS anti-burst cap"
                        ),
                    );
                }
            }
            Err(e) => {
                let kind = if e.starts_with("decoded MP3 duration exceeds ") {
                    ViolationKind::AudioTooLong
                } else {
                    ViolationKind::AudioCorruptStream
                };
                report.push(kind, path, e);
            }
        },
        other => {
            report.push(
                ViolationKind::AudioCorruptStream,
                path,
                format!("unsupported audio format '{other}'"),
            );
        }
    }
}

fn pcm16_rms_dbfs(bytes: &[u8]) -> f64 {
    let mut sum_sq = 0.0f64;
    let count = bytes.len() / 2;
    let (chunks, _) = bytes.as_chunks::<2>();
    for chunk in chunks {
        let s = i16::from_le_bytes(*chunk) as f64 / 32768.0;
        sum_sq += s * s;
    }
    let rms = (sum_sq / (count.max(1) as f64)).sqrt();
    if rms <= 1e-12 {
        -120.0
    } else {
        20.0 * rms.log10()
    }
}

fn kv3_as_vec3(node: &Kv3Node) -> Option<[f32; 3]> {
    let Kv3Value::Array(items) = &node.value else {
        return None;
    };
    if items.len() != 3 {
        return None;
    }
    Some([
        kv3_as_f64(&items[0])? as f32,
        kv3_as_f64(&items[1])? as f32,
        kv3_as_f64(&items[2])? as f32,
    ])
}

fn kv3_as_f64(node: &Kv3Node) -> Option<f64> {
    match node.value {
        Kv3Value::Float(v) => Some(v as f64),
        Kv3Value::Double(v) => Some(v),
        Kv3Value::Int8(v) => Some(v as f64),
        Kv3Value::UInt8(v) => Some(v as f64),
        Kv3Value::Int16(v) => Some(v as f64),
        Kv3Value::UInt16(v) => Some(v as f64),
        Kv3Value::Int32(v) => Some(v as f64),
        Kv3Value::UInt32(v) => Some(v as f64),
        Kv3Value::Int64(v) => Some(v as f64),
        Kv3Value::UInt64(v) => Some(v as f64),
        _ => None,
    }
}

pub(crate) fn kv3_as_i64(node: &Kv3Node) -> Option<i64> {
    match node.value {
        Kv3Value::Int8(v) => Some(v as i64),
        Kv3Value::UInt8(v) => Some(v as i64),
        Kv3Value::Int16(v) => Some(v as i64),
        Kv3Value::UInt16(v) => Some(v as i64),
        Kv3Value::Int32(v) => Some(v as i64),
        Kv3Value::UInt32(v) => Some(v as i64),
        Kv3Value::Int64(v) => Some(v),
        Kv3Value::UInt64(v) => i64::try_from(v).ok(),
        _ => None,
    }
}

fn kv3_as_u64(node: &Kv3Node) -> Option<u64> {
    match node.value {
        Kv3Value::Int8(v) if v >= 0 => Some(v as u64),
        Kv3Value::UInt8(v) => Some(v as u64),
        Kv3Value::Int16(v) if v >= 0 => Some(v as u64),
        Kv3Value::UInt16(v) => Some(v as u64),
        Kv3Value::Int32(v) if v >= 0 => Some(v as u64),
        Kv3Value::UInt32(v) => Some(v as u64),
        Kv3Value::Int64(v) if v >= 0 => Some(v as u64),
        Kv3Value::UInt64(v) => Some(v),
        _ => None,
    }
}

#[cfg(test)]
mod accessory_bounds_tests {
    use super::*;

    fn check(height: f32, stock: Option<f32>) -> Option<ViolationKind> {
        let bounds = |z| ModelBounds {
            min: [0.0; 3],
            max: [10.0, 10.0, z],
            total_vertices: 1000,
            total_drawcalls: 1,
        };
        let mut report = SafetyReport::default();
        validate_model_size(&SafetyPolicy::default(), "models/abilities/familiar/helper.vmdl_c",
            bounds(height), stock.map(bounds), true, &mut report);
        report.violations.into_iter().next().map(|v| v.kind)
    }

    #[test]
    fn accepts_matching_stock_size() {
        assert!(check(10.0, Some(10.0)).is_none());
    }

    #[test]
    fn subunit_accessories_use_their_actual_stock_height() {
        assert!(check(0.2, Some(0.2)).is_none());
        assert_eq!(check(1.0, Some(0.2)), Some(ViolationKind::ModelTooLarge));
    }

    #[test]
    fn rejects_small_model() {
        assert!(matches!(check(1.0, Some(10.0)), Some(ViolationKind::ModelTooSmall)));
    }

    #[test]
    fn rejects_large_model() {
        assert!(matches!(check(100.0, Some(10.0)), Some(ViolationKind::ModelTooLarge)));
    }

    #[test]
    fn rejects_missing_stock() {
        assert!(matches!(check(10.0, None), Some(ViolationKind::UnsafeRerlReference)));
    }
}
