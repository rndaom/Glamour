//! Deterministic binary anti-cheat, anti-invisibility, and anti-ear-rape validator.
//!
//! Runs locally before serving any peer mod AND before uploading personal slices,
//! inspecting compiled Source 2 `.vmdl_c`, `.vmat_c`, `.vtex_c`, and `.vsnd_c` blocks
//! directly without external processes.

use std::collections::{BTreeMap, HashSet};

use synclock_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use synclock_vrf::vpk::{VpkArchive, crc32, normalize_path};
use synclock_vrf::vrf::VrfResource;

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
            max_bundle_bytes: 160 * 1024 * 1024, // 160 MiB uncompressed hero slice (supports 4K skins)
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

/// Validates a hero bundle's files against `policy` and optional stock reference baselines.
pub fn validate_hero_files(
    policy: &SafetyPolicy,
    files: &BTreeMap<String, Vec<u8>>,
    stock_model_bytes: Option<&[u8]>,
    stock_vpk: Option<&VpkArchive>,
    stock_sound_lookup: Option<&BTreeMap<String, String>>, // slot_path_c -> stock_vsnd_c
) -> SafetyReport {
    let mut report = SafetyReport::default();

    let total_bytes: usize = files.values().map(Vec::len).sum();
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
    }

    let stock_bounds = stock_model_bytes.and_then(|b| extract_model_bounds(b).ok());
    let mut total_vram_bytes: u64 = 0;

    for (path, bytes) in files {
        let path_lower = normalize_path(path);
        if path_lower.ends_with(".vmdl_c") {
            report.checked_models += 1;
            validate_model(policy, path, bytes, stock_bounds, stock_vpk, &mut report);
        } else if path_lower.ends_with(".vmesh_c") {
            report.checked_models += 1;
            validate_mesh(policy, path, bytes, stock_vpk, &mut report);
        } else if path_lower.ends_with(".vmat_c") {
            report.checked_materials += 1;
            validate_material(policy, path, bytes, stock_vpk, &mut report);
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
                &mut report,
            );
        } else if path_lower.ends_with(".vsndevts_c") {
            validate_soundevents(path, bytes, stock_vpk, &mut report);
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

fn validate_rerl(
    path: &str,
    vrf: &VrfResource,
    stock_vpk: Option<&VpkArchive>,
    report: &mut SafetyReport,
) {
    let entries = match vrf.rerl_entries() {
        Ok(e) => e,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e.to_string());
            return;
        }
    };
    for entry in entries {
        let raw = entry.path.trim();
        let norm = normalize_path(raw);
        let stem = norm.strip_suffix("_c").unwrap_or(&norm);
        let is_stock_tagged_sound = norm.starts_with("scripts/tagged_sounds/")
            && stem.ends_with(".vdata")
            && stock_vpk
                .map(|s| s.contains(&format!("{stem}_c")))
                .unwrap_or(false);

        let unsafe_raw = raw.is_empty()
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
        if norm.starts_with("models/synclock/") || norm.starts_with("sounds/synclock/") {
            continue;
        }
        // When stock VPK is provided, every non-synclock external reference must exist in Valve's stock game.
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
                        "external RERL reference '{}' not found in stock Deadlock VPK or Synclock slots",
                        entry.path
                    ),
                );
            }
        }
    }
}

fn validate_soundevents(
    path: &str,
    bytes: &[u8],
    _stock_vpk: Option<&VpkArchive>,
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
    validate_rerl(path, &vrf, _stock_vpk, report);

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

    for (ev_name, ev_node) in events {
        let Some(fields) = ev_node.as_object() else {
            continue;
        };
        for (field_name, field_val) in fields {
            let fl = field_name.to_ascii_lowercase();
            // Validate referenced `.vsnd` paths stay strictly under `sounds/synclock/<hero>/` or `sounds/`.
            if fl.contains("vsnd_files") {
                validate_soundevent_vsnd_field(path, ev_name, field_name, field_val, report);
            }
            // Validate numeric volume/pitch/gain bounds and reject non-finite floats.
            validate_soundevent_numeric_param(path, ev_name, &fl, field_val, report);
        }
    }
}

fn validate_soundevent_vsnd_field(
    path: &str,
    ev_name: &str,
    field_name: &str,
    node: &Kv3Node,
    report: &mut SafetyReport,
) {
    let mut check_str = |raw: &str| {
        let trimmed = raw.trim();
        let norm = normalize_path(trimmed);
        let stem = norm.strip_suffix("_c").unwrap_or(&norm);
        let bad_chars = trimmed.is_empty()
            || trimmed.starts_with('/')
            || trimmed.ends_with('/')
            || trimmed.contains('\\')
            || trimmed.contains('\0')
            || trimmed.contains(':')
            || norm
                .split('/')
                .any(|seg| seg.is_empty() || seg == ".." || seg == ".");
        let valid_sound_path = (norm.starts_with("sounds/synclock/") || norm.starts_with("sounds/"))
            && stem.ends_with(".vsnd");
        if bad_chars || !valid_sound_path {
            report.push(
                ViolationKind::UnsafeRerlReference,
                path,
                format!(
                    "soundevent '{ev_name}.{field_name}' references disallowed sound path '{raw}'"
                ),
            );
        }
    };
    match &node.value {
        Kv3Value::String(s) => check_str(s),
        Kv3Value::Array(items) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    check_str(s);
                }
            }
        }
        _ => {}
    }
}

fn validate_soundevent_numeric_param(
    path: &str,
    ev_name: &str,
    field_lower: &str,
    node: &Kv3Node,
    report: &mut SafetyReport,
) {
    match &node.value {
        Kv3Value::Float(v) => {
            let fv = *v as f64;
            check_soundevent_scalar(path, ev_name, field_lower, fv, report);
        }
        Kv3Value::Double(fv) => {
            check_soundevent_scalar(path, ev_name, field_lower, *fv, report);
        }
        Kv3Value::Int32(v) => {
            check_soundevent_scalar(path, ev_name, field_lower, *v as f64, report);
        }
        Kv3Value::Int64(v) => {
            check_soundevent_scalar(path, ev_name, field_lower, *v as f64, report);
        }
        Kv3Value::UInt32(v) => {
            check_soundevent_scalar(path, ev_name, field_lower, *v as f64, report);
        }
        Kv3Value::UInt64(v) => {
            check_soundevent_scalar(path, ev_name, field_lower, *v as f64, report);
        }
        Kv3Value::Array(items) => {
            for item in items {
                if let Some(fv) = kv3_as_f64(item) {
                    check_soundevent_scalar(path, ev_name, field_lower, fv, report);
                }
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
    if (field_lower.contains("volume") || field_lower.contains("gain"))
        && !field_lower.contains("falloff")
        && !field_lower.contains("fade")
        && !field_lower.contains("floor")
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
    } else if field_lower.contains("volume_falloff") && (val < 0.0 || val > 20_000.0) {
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
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut total_vertices = 0u64;
    let mut total_indices = 0u64;
    let mut total_drawcalls = 0usize;
    let mut found_bounds = false;

    for blk in &vrf.blocks {
        if &blk.tag != b"MDAT" {
            continue;
        }
        let doc = Kv3Document::parse(&blk.data).map_err(|e| e.to_string())?;
        if doc.has_duplicate_keys() {
            return Err("MDAT KV3 block contains duplicate object keys".into());
        }
        let Some(Kv3Value::Array(scenes)) = doc.root.get("m_sceneObjects").map(|n| &n.value) else {
            continue;
        };
        for scene in scenes {
            if let (Some(lo), Some(hi)) = (
                scene.get("m_vMinBounds").and_then(kv3_as_vec3),
                scene.get("m_vMaxBounds").and_then(kv3_as_vec3),
            ) {
                if !lo.iter().all(|v| v.is_finite()) || !hi.iter().all(|v| v.is_finite()) {
                    return Err("MDAT contains non-finite NaN/Inf bounds".into());
                }
                for i in 0..3 {
                    min[i] = min[i].min(lo[i]);
                    max[i] = max[i].max(hi[i]);
                }
                found_bounds = true;
            }
            if let Some(Kv3Value::Array(dcs)) = scene.get("m_drawCalls").map(|n| &n.value) {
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
        return Err("no MDAT m_sceneObjects bounds found".into());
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

fn validate_mesh(
    policy: &SafetyPolicy,
    path: &str,
    bytes: &[u8],
    stock_vpk: Option<&VpkArchive>,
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
    validate_rerl(path, &vrf, stock_vpk, report);
    validate_model_buffers(policy, path, &vrf, report);

    if let Some(data_blk) = vrf.blocks.iter().find(|b| &b.tag == b"DATA")
        && synclock_vrf::kv3::Kv3V5Block::is_kv3_v5(&data_blk.data)
    {
        match Kv3Document::parse(&data_blk.data) {
            Ok(doc) => {
                if doc.has_duplicate_keys() {
                    report.push(
                        ViolationKind::CorruptResource,
                        path,
                        "vmesh_c DATA KV3 contains duplicate object keys",
                    );
                }
            }
            Err(e) => {
                report.push(ViolationKind::CorruptResource, path, e.to_string());
            }
        }
    }

    if vrf.blocks.iter().any(|b| &b.tag == b"MDAT") {
        match extract_model_metrics(&vrf) {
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
            }
            Err(e) => {
                report.push(ViolationKind::CorruptResource, path, e);
            }
        }
    }
}

fn validate_model(
    policy: &SafetyPolicy,
    path: &str,
    bytes: &[u8],
    stock_bounds: Option<ModelBounds>,
    stock_vpk: Option<&VpkArchive>,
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
    validate_rerl(path, &vrf, stock_vpk, report);
    validate_model_buffers(policy, path, &vrf, report);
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

    if let Some(stock) = stock_bounds {
        let stock_h = stock.height().max(1.0);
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

        let stock_horiz = stock.horiz_span().max(1.0);
        let horiz_ratio = bounds.horiz_span() / stock_horiz;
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
    }
}

/// Inspects `.vmdl_c` `DATA` block for duplicate KV3 keys, hidden default mesh group masks
/// (`m_nDefaultMeshGroupMask == 0`), and extreme/non-finite skeleton bone scales.
fn validate_model_data_block(path: &str, vrf: &VrfResource, report: &mut SafetyReport) {
    let Some(data_blk) = vrf.blocks.iter().find(|b| &b.tag == b"DATA") else {
        return;
    };
    if !synclock_vrf::kv3::Kv3V5Block::is_kv3_v5(&data_blk.data)
        && !(data_blk.data.len() >= 4 && data_blk.data[0..4] == [0x04, b'3', b'V', b'K'])
    {
        return;
    }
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
    if let Some(mask_node) = doc.root.get("m_nDefaultMeshGroupMask")
        && let Some(mask) = kv3_as_i64(mask_node)
        && mask == 0
    {
        report.push(
            ViolationKind::ModelEmptyMesh,
            path,
            "vmdl_c sets m_nDefaultMeshGroupMask == 0 (hides all mesh groups)",
        );
    }
    if let Some(skel) = doc.root.get("m_modelSkeleton")
        && let Some(Kv3Value::Array(scales)) = skel.get("m_boneScaleParent").map(|n| &n.value)
    {
        for (idx, s_node) in scales.iter().enumerate() {
            let Some(scale) = kv3_as_f64(s_node) else {
                continue;
            };
            if !scale.is_finite() {
                report.push(
                    ViolationKind::CorruptResource,
                    path,
                    format!("vmdl_c skeleton bone[{idx}] scale is non-finite"),
                );
                break;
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
        }
    }
}

/// Validates Source 2 `VBIB`/`MBUF` binary buffer tables, uncompressed vertex POSITION sanity,
/// `MVTX`/`MIDX` meshoptimizer stream pairing, and per-drawcall vertex/index buffer bounds.
fn validate_model_buffers(
    policy: &SafetyPolicy,
    path: &str,
    vrf: &VrfResource,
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
    let mut vb_pos_bounds: Vec<Option<([f32; 3], [f32; 3])>> = Vec::new();
    let mut ib_elem_caps: Vec<u64> = Vec::new();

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

                    // If uncompressed float3 POSITION buffer, spot-check vertex coordinates for NaN/Inf & real bounds.
                    let mut computed_pos_bounds: Option<([f32; 3], [f32; 3])> = None;
                    if let Some(p_off) = pos_attr_offset
                        && elem_cnt > 0
                        && (elem_cnt as usize).saturating_mul(elem_sz as usize) == data_sz
                    {
                        let vdata = &b[data_start.unwrap()..data_end.unwrap()];
                        let stride = elem_sz as usize;
                        let count = elem_cnt as usize;
                        let step = (count / 4096).max(1);
                        let mut vmin = [f32::INFINITY; 3];
                        let mut vmax = [f32::NEG_INFINITY; 3];
                        let mut bad_coord = false;
                        let mut idx = 0usize;
                        while idx < count {
                            let off = idx * stride + p_off;
                            let x = f32::from_le_bytes(vdata[off..off + 4].try_into().unwrap());
                            let y = f32::from_le_bytes(vdata[off + 4..off + 8].try_into().unwrap());
                            let z = f32::from_le_bytes(vdata[off + 8..off + 12].try_into().unwrap());
                            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                                bad_coord = true;
                                break;
                            }
                            let p = [x, y, z];
                            for k in 0..3 {
                                vmin[k] = vmin[k].min(p[k]);
                                vmax[k] = vmax[k].max(p[k]);
                            }
                            idx += step;
                        }
                        if bad_coord {
                            report.push(
                                ViolationKind::ModelInvalidBuffer,
                                path,
                                format!("{tag_str} VB[{i}] contains non-finite vertex POSITION"),
                            );
                        } else if vmin[0].is_finite() {
                            computed_pos_bounds = Some((vmin, vmax));
                        }
                    }

                    vb_elem_caps.push(elem_cnt);
                    vb_pos_bounds.push(computed_pos_bounds);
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

    // Validate drawcall vertex/index ranges and buffer handles inside MDAT blocks.
    let has_vbib = !vb_elem_caps.is_empty() || !ib_elem_caps.is_empty();
    let max_vb_cap = vb_elem_caps.iter().copied().max();
    let max_ib_cap = ib_elem_caps.iter().copied().max();

    for blk in &vrf.blocks {
        if &blk.tag != b"MDAT" {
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
            for dc in dcs {
                let v_cnt = dc.get("m_nVertexCount").and_then(kv3_as_u64).unwrap_or(0);
                let i_cnt = dc.get("m_nIndexCount").and_then(kv3_as_u64).unwrap_or(0);
                let start_i = dc.get("m_nStartIndex").and_then(kv3_as_u64).unwrap_or(0);
                let base_v = dc.get("m_nBaseVertex").and_then(kv3_as_i64).unwrap_or(0);

                if let Some(alpha_node) = dc.get("m_flAlpha")
                    && let Some(alpha) = kv3_as_f64(alpha_node)
                    && (!alpha.is_finite() || alpha < policy.min_material_opacity)
                {
                    report.push(
                        ViolationKind::MaterialTooTransparent,
                        path,
                        format!(
                            "MDAT drawcall m_flAlpha={alpha:.3} below {:.2} visibility floor",
                            policy.min_material_opacity
                        ),
                    );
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
                        if let Some(bind_off) = vb_ref.get("m_nBindOffsetBytes").and_then(kv3_as_i64)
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
                            if v_end > cap {
                                report.push(
                                    ViolationKind::ModelInvalidBuffer,
                                    path,
                                    format!(
                                        "MDAT drawcall vertex range {base_v_u64}..{v_end} exceeds VB[{vb_idx}] capacity {cap}"
                                    ),
                                );
                            }
                            // Spot-check uncompressed VB POSITION bounds against declared MDAT scene bounds.
                            if let (Some((lo, hi)), Some(Some((vlo, vhi)))) =
                                (scene_bounds, vb_pos_bounds.get(vb_idx))
                            {
                                let declared_h = (hi[2] - lo[2]).max(0.0);
                                let actual_h = (vhi[2] - vlo[2]).max(0.0);
                                let declared_span = (hi[0] - lo[0])
                                    .max(hi[1] - lo[1])
                                    .max(declared_h)
                                    .max(1.0);
                                let tol = declared_span * 0.5 + 16.0;
                                let outside = vlo[0] < lo[0] - tol
                                    || vhi[0] > hi[0] + tol
                                    || vlo[1] < lo[1] - tol
                                    || vhi[1] > hi[1] + tol
                                    || vlo[2] < lo[2] - tol
                                    || vhi[2] > hi[2] + tol;
                                let spoofed_tiny = declared_h > 4.0 && actual_h < declared_h * 0.25;
                                if outside || spoofed_tiny {
                                    report.push(
                                        ViolationKind::ModelInvalidBuffer,
                                        path,
                                        format!(
                                            "VB[{vb_idx}] actual vertex bounds ({vlo:?}..{vhi:?}) contradict declared MDAT bounds ({lo:?}..{hi:?})"
                                        ),
                                    );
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
                    if let Some(bind_off) = ib_ref.get("m_nBindOffsetBytes").and_then(kv3_as_i64)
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
        }
    }
}

fn validate_material(
    policy: &SafetyPolicy,
    path: &str,
    bytes: &[u8],
    stock_vpk: Option<&VpkArchive>,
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
    validate_rerl(path, &vrf, stock_vpk, report);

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
            let val = param.get("m_nValue").and_then(kv3_as_i64).unwrap_or(0);
            if matches!(
                name_lower.as_str(),
                "f_disable_z_buffering" | "f_ignorez" | "f_disable_z_write"
            ) && val != 0
            {
                report.push(
                    ViolationKind::MaterialNoZBuffer,
                    path,
                    format!("material sets {name} != 0 (wallhack/X-ray/no-zwrite disallowed)"),
                );
            }
            if name_lower == "f_translucent" && val != 0 {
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
            let val = param.get("m_flValue").and_then(kv3_as_f64).unwrap_or(1.0);
            if !val.is_finite() {
                report.push(
                    ViolationKind::CorruptResource,
                    path,
                    format!("material float param {name} is non-finite (NaN/Inf)"),
                );
                continue;
            }
            let is_opacity_param = matches!(
                name_lower.as_str(),
                "g_flopacityscale"
                    | "g_flopacityscale1"
                    | "g_flopacityscale2"
                    | "g_flopacityscale3"
                    | "g_flopacity"
                    | "g_flalpha"
            ) || (is_translucent
                && (name_lower.contains("opacity") || name_lower.contains("translucency"))
                && !name_lower.contains("scroll")
                && !name_lower.contains("offset")
                && !name_lower.contains("texcoord")
                && !name_lower.contains("rotation"));
            if is_opacity_param {
                saw_opacity_param = true;
                if val < policy.min_material_opacity {
                    report.push(
                        ViolationKind::MaterialTooTransparent,
                        path,
                        format!(
                            "material {name}={val:.3} is below {:.2} visibility floor (translucent={is_translucent})",
                            policy.min_material_opacity
                        ),
                    );
                }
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
            let mut has_non_finite = false;
            for elem in arr {
                if let Some(v) = kv3_as_f64(elem) {
                    if !v.is_finite() {
                        has_non_finite = true;
                        break;
                    }
                    vals.push(v);
                }
            }
            if has_non_finite {
                report.push(
                    ViolationKind::CorruptResource,
                    path,
                    format!("material vector param {name} contains non-finite float"),
                );
                continue;
            }
            let is_color_param = (name_lower.contains("color")
                || name_lower.contains("tint")
                || name_lower.contains("illum")
                || name_lower.contains("emissive")
                || name_lower.contains("glow")
                || name_lower.contains("bloom")
                || name_lower.contains("albedo"))
                && !name_lower.contains("position")
                && !name_lower.contains("offset")
                && !name_lower.contains("scale")
                && !name_lower.contains("speed")
                && !name_lower.contains("sphere")
                && !name_lower.contains("jitter")
                && !name_lower.contains("range")
                && !name_lower.contains("texcoord");
            if is_color_param && vals.len() >= 3 {
                let max_rgb = vals[0].max(vals[1]).max(vals[2]);
                if max_rgb > 20.0 {
                    report.push(
                        ViolationKind::MaterialDisallowedShader,
                        path,
                        format!(
                            "material vector param {name} RGB peak {max_rgb:.2} exceeds 20.0 HDR bloom cap"
                        ),
                    );
                }
                // Note: Source 2 `pbr.vfx` serializes Vector3 tints with unused w=0.0; catch explicit
                // low-alpha tints (0 < w < min_opacity) and any zero-alpha RGBA color param.
                if vals.len() >= 4 {
                    let alpha = vals[3];
                    let explicit_rgba = name_lower.contains("rgba") || name_lower.contains("alpha");
                    if (alpha > 0.0 && alpha < policy.min_material_opacity)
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
                || nl.contains("z_write");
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
    }

    let max_dim = width.max(height).max(depth).max(1);
    let max_possible_mips = (16 - max_dim.leading_zeros()) as u8;
    if mip_count == 0 || mip_count > max_possible_mips.saturating_add(1) || mip_count > 16 {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            format!("invalid vtex_c mip_count={mip_count} for {width}x{height}x{depth}"),
        );
    }

    // Validate all VTEX extra-data descriptors strictly inside `data_blk.data`.
    let mut compressed_mips_total: Option<u64> = None;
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
                    let num_mips = u32::from_le_bytes(slice[8..12].try_into().unwrap()) as usize;
                    if num_mips > 16 || 12 + num_mips * 4 > slice.len() {
                        report.push(
                            ViolationKind::TextureCorruptPayload,
                            path,
                            format!("vtex_c COMPRESSED_MIP_SIZE invalid num_mips={num_mips}"),
                        );
                        continue;
                    }
                    if compressed_flag != 0 {
                        let mut sum = 0u64;
                        for m in 0..num_mips {
                            let sz = u32::from_le_bytes(
                                slice[12 + m * 4..16 + m * 4].try_into().unwrap(),
                            ) as u64;
                            sum = sum.saturating_add(sz);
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
        // PNG-encoded VTEX payload: verify PNG signature, IHDR dimensions/CRC, and chunk structure.
        validate_vtex_png_payload(path, &vrf.trailing_data, width, height, fmt, report);
    } else if let Some(expected_uncomp) =
        expected_vtex_payload_bytes(width, height, depth, fmt, mip_count, flags)
    {
        if let Some(comp_total) = compressed_mips_total {
            if comp_total == 0
                || comp_total > actual_tail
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
    let faces = if (flags & 0x10) != 0 { 6u64 } else { 1u64 };
    let mut total = 0u64;
    for m in 0..mips {
        let mw = ((width as u64) >> m).max(1);
        let mh = ((height as u64) >> m).max(1);
        let md = ((depth as u64) >> m).max(1);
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

    // Walk chunk boundaries to confirm structurally valid IDAT + IEND without OOB chunk lengths.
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
        if ctype == b"IDAT" {
            saw_idat = true;
        } else if ctype == b"IEND" {
            saw_iend = true;
            break;
        }
        pos = next;
    }
    if !saw_idat || !saw_iend {
        report.push(
            ViolationKind::TextureCorruptPayload,
            path,
            "vtex_c PNG missing required IDAT or IEND chunk",
        );
    }
}

#[derive(Debug)]
struct SoundMeta {
    class_name: String,
    fmt: String,
    rate: u32,
    channels: u32,
    loop_start: i32,
    duration: f64,
    sample_count: u64,
    streaming_size: usize,
    has_duplicate_keys: bool,
}

fn parse_sound_meta(raw: &[u8]) -> Result<(SoundMeta, Vec<u8>), String> {
    let vrf = VrfResource::parse(raw).map_err(|e| e.to_string())?;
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
        return Ok((
            SoundMeta {
                class_name,
                fmt: String::new(),
                rate: 0,
                channels: 0,
                loop_start: -1,
                duration: 0.0,
                sample_count: 0,
                streaming_size: 0,
                has_duplicate_keys,
            },
            vrf.trailing_data,
        ));
    };
    let meta = SoundMeta {
        class_name,
        fmt: vs
            .get("m_nFormat")
            .and_then(Kv3Node::as_str)
            .unwrap_or("")
            .to_string(),
        rate: vs.get("m_nRate").and_then(kv3_as_u64).unwrap_or(0) as u32,
        channels: vs.get("m_nChannels").and_then(kv3_as_u64).unwrap_or(0) as u32,
        loop_start: vs.get("m_nLoopStart").and_then(kv3_as_i64).unwrap_or(-1) as i32,
        duration: vs.get("m_flDuration").and_then(kv3_as_f64).unwrap_or(0.0),
        sample_count: vs.get("m_nSampleCount").and_then(kv3_as_u64).unwrap_or(0),
        streaming_size: vs
            .get("m_nStreamingSize")
            .and_then(kv3_as_u64)
            .unwrap_or(0) as usize,
        has_duplicate_keys,
    };
    Ok((meta, vrf.trailing_data))
}

fn validate_sound(
    policy: &SafetyPolicy,
    path: &str,
    bytes: &[u8],
    stock_bytes: Option<&[u8]>,
    stock_vpk: Option<&VpkArchive>,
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
    validate_rerl(path, &vrf, stock_vpk, report);

    let (meta, tail) = match parse_sound_meta(bytes) {
        Ok(m) => m,
        Err(e) => {
            report.push(ViolationKind::CorruptResource, path, e);
            return;
        }
    };

    if meta.has_duplicate_keys {
        report.push(
            ViolationKind::CorruptResource,
            path,
            "vsnd_c CTRL KV3 contains duplicate object keys",
        );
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
        .map(|(m, _)| m.loop_start >= 0)
        .unwrap_or(false);
    let stock_dur = parsed_stock_meta
        .as_ref()
        .map(|(m, _)| {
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
    let allowed_dur = if let Some((stock_meta, _)) = parsed_stock_meta.as_ref() {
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
            if !payload.len().is_multiple_of(2) || payload.is_empty() {
                report.push(
                    ViolationKind::AudioCorruptStream,
                    path,
                    "PCM16 payload has invalid byte length",
                );
            } else {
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
        Kv3Value::Int32(v) => Some(v as f64),
        Kv3Value::UInt32(v) => Some(v as f64),
        Kv3Value::Int64(v) => Some(v as f64),
        Kv3Value::UInt64(v) => Some(v as f64),
        _ => None,
    }
}

fn kv3_as_i64(node: &Kv3Node) -> Option<i64> {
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
        Kv3Value::UInt8(v) => Some(v as u64),
        Kv3Value::UInt16(v) => Some(v as u64),
        Kv3Value::Int32(v) if v >= 0 => Some(v as u64),
        Kv3Value::UInt32(v) => Some(v as u64),
        Kv3Value::Int64(v) if v >= 0 => Some(v as u64),
        Kv3Value::UInt64(v) => Some(v),
        _ => None,
    }
}
