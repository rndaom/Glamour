//! Cross-platform Steam discovery, `loginusers.vdf` parsing, format-preserving `localconfig.vdf`
//! Launch Options patching, and Steam process helpers.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use glamour_agent::doctor::{default_citadel_dir, normalize_citadel_dir};

use crate::branding::{
    DEADLOCK_APP_ID, canonical_runtime_prefix, expected_launcher_path, non_empty_env,
    strip_windows_verbatim_prefix,
};
use crate::{Error, Result};

const STEAM_ID64_BASE: u64 = 76_561_197_960_265_728;
static VDF_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SteamAccount {
    pub account_id: String,
    pub steam_id64: Option<String>,
    pub persona_name: String,
    pub account_name: Option<String>,
    pub most_recent: bool,
    pub localconfig_path: PathBuf,
    pub current_launch_options: String,
    pub glamour_configured: bool,
    #[serde(default)]
    pub launcher_needs_update: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SteamDiscovery {
    pub steam_root: Option<PathBuf>,
    pub steam_running: bool,
    pub deadlock_citadel_dir: Option<PathBuf>,
    pub accounts: Vec<SteamAccount>,
    pub expected_launcher_path: PathBuf,
    pub recommended_launch_options: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoginUser {
    pub steam_id64: String,
    pub account_id: String,
    pub persona_name: String,
    pub account_name: Option<String>,
    pub most_recent: bool,
    pub timestamp: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PatchLocalConfigResult {
    pub account_id: String,
    pub localconfig_path: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub previous_launch_options: String,
    pub new_launch_options: String,
    pub changed: bool,
}

/// Discovers Steam installation, Deadlock `game/citadel`, accounts, and Launch Options state.
pub fn discover_steam(
    prefix_override: Option<&Path>,
    citadel_override: Option<&Path>,
) -> SteamDiscovery {
    discover_steam_with_root(None, prefix_override, citadel_override)
}

/// Same as [`discover_steam`], allowing an explicit `steam_root_override` (useful for custom
/// Steam installs and isolated tests).
pub fn discover_steam_with_root(
    steam_root_override: Option<&Path>,
    prefix_override: Option<&Path>,
    citadel_override: Option<&Path>,
) -> SteamDiscovery {
    let prefix = prefix_override
        .map(Path::to_path_buf)
        .unwrap_or_else(canonical_runtime_prefix);
    let launcher_path = expected_launcher_path(&prefix);
    let recommended_launch_options =
        compose_launch_options("", &launcher_path, cfg!(target_os = "windows"));

    let steam_root = steam_root_override
        .map(Path::to_path_buf)
        .filter(|p| is_valid_steam_root(p))
        .or_else(discover_steam_root);
    let deadlock_citadel_dir = resolve_existing_citadel_dir(citadel_override, steam_root.as_deref());
    let accounts = steam_root
        .as_deref()
        .map(|root| discover_steam_accounts_for_launcher(root, &launcher_path))
        .unwrap_or_default();

    SteamDiscovery {
        steam_root,
        steam_running: is_steam_running(),
        deadlock_citadel_dir,
        accounts,
        expected_launcher_path: launcher_path,
        recommended_launch_options,
    }
}

/// Resolves an existing Deadlock `game/citadel` directory (verified to contain `pak01_dir.vpk`).
pub fn resolve_existing_citadel_dir(
    explicit: Option<&Path>,
    steam_root: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(p) = explicit {
        let norm = normalize_citadel_dir(p.to_path_buf());
        if norm.join("pak01_dir.vpk").is_file() {
            return Some(norm);
        }
    }
    let detected = default_citadel_dir();
    if detected.join("pak01_dir.vpk").is_file() {
        return Some(detected);
    }
    if let Some(root) = steam_root {
        let direct = root
            .join("steamapps")
            .join("common")
            .join("Deadlock")
            .join("game")
            .join("citadel");
        if direct.join("pak01_dir.vpk").is_file() {
            return Some(direct);
        }
        for rel in ["steamapps/libraryfolders.vdf", "config/libraryfolders.vdf"] {
            let vdf_path = root.join(rel);
            if let Ok(raw) = std::fs::read_to_string(&vdf_path) {
                for lib in parse_library_folders(&raw) {
                    let cand = lib
                        .join("steamapps")
                        .join("common")
                        .join("Deadlock")
                        .join("game")
                        .join("citadel");
                    if cand.join("pak01_dir.vpk").is_file() {
                        return Some(cand);
                    }
                }
            }
        }
    }
    None
}

fn parse_library_folders(raw: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(nodes) = parse_vdf_document(raw) else {
        return out;
    };
    fn collect_paths(nodes: &[VdfNodeSpan], in_apps: bool, out: &mut Vec<PathBuf>) {
        for node in nodes {
            match &node.kind {
                VdfNodeKind::Block { children, .. } => {
                    let child_in_apps = in_apps || node.key.eq_ignore_ascii_case("apps");
                    collect_paths(children, child_in_apps, out);
                }
                VdfNodeKind::Value { value, .. } => {
                    if in_apps {
                        continue;
                    }
                    let is_path = node.key.eq_ignore_ascii_case("path");
                    let is_num = node.key.chars().all(|c| c.is_ascii_digit());
                    if (is_path || is_num)
                        && (value.starts_with('/')
                            || value.contains(":\\")
                            || value.contains(":/"))
                    {
                        #[cfg(not(target_os = "windows"))]
                        let p = PathBuf::from(value.replace('\\', "/"));
                        #[cfg(target_os = "windows")]
                        let p = PathBuf::from(value);
                        out.push(p);
                    }
                }
            }
        }
    }
    collect_paths(&nodes, false, &mut out);
    out
}

/// Discovers the Steam root installation directory on Linux or Windows.
pub fn discover_steam_root() -> Option<PathBuf> {
    if let Some(env_root) = non_empty_env("STEAM_ROOT") {
        let p = PathBuf::from(env_root);
        if is_valid_steam_root(&p) {
            return Some(p);
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();

    #[cfg(not(target_os = "windows"))]
    {
        if let Some(home) = non_empty_env("HOME") {
            let h = PathBuf::from(home);
            candidates.push(h.join(".local/share/Steam"));
            candidates.push(h.join(".steam/steam"));
            candidates.push(h.join(".steam/root"));
            candidates.push(h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
        }
    }

    #[cfg(target_os = "windows")]
    {
        for (key, value_name) in [
            (r"HKCU\Software\Valve\Steam", "SteamPath"),
            (r"HKLM\SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"),
            (r"HKLM\SOFTWARE\Valve\Steam", "InstallPath"),
        ] {
            if let Some(reg_path) = query_windows_reg_sz(key, value_name) {
                candidates.push(PathBuf::from(reg_path.replace('/', "\\")));
            }
        }
        candidates.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
        candidates.push(PathBuf::from(r"C:\Program Files\Steam"));
    }

    candidates.into_iter().find(|cand| is_valid_steam_root(cand))
}

fn is_valid_steam_root(dir: &Path) -> bool {
    dir.is_dir()
        && (dir.join("userdata").is_dir()
            || dir.join("config").is_dir()
            || dir.join("steamapps").is_dir())
}

#[cfg(target_os = "windows")]
fn query_windows_reg_sz(key: &str, value_name: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    let out = Command::new("reg")
        .args(["query", key, "/v", value_name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_reg_query_string_value(&stdout, value_name)
}

/// Parses `reg query <KEY> /v <NAME>` output for `REG_SZ` / `REG_EXPAND_SZ` values.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn parse_reg_query_string_value(stdout: &str, value_name: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let target = value_name.to_ascii_lowercase();
        if !lower.starts_with(&target) {
            continue;
        }
        let rest = trimmed[value_name.len()..].trim_start();
        for kind in ["REG_SZ", "REG_EXPAND_SZ"] {
            if rest.len() >= kind.len() && rest[..kind.len()].eq_ignore_ascii_case(kind) {
                let val = rest[kind.len()..].trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Scans `<steam_root>/config/loginusers.vdf` and `<steam_root>/userdata/<id>/config/localconfig.vdf`
/// using the canonical runtime launcher path to flag stale or legacy launch options.
pub fn discover_steam_accounts(steam_root: &Path) -> Vec<SteamAccount> {
    let expected_launcher = expected_launcher_path(&canonical_runtime_prefix());
    discover_steam_accounts_for_launcher(steam_root, &expected_launcher)
}

/// Scans Steam accounts under `steam_root` and checks each account's configured launcher token
/// against `expected_launcher`.
pub fn discover_steam_accounts_for_launcher(
    steam_root: &Path,
    expected_launcher: &Path,
) -> Vec<SteamAccount> {
    let login_users = std::fs::read_to_string(steam_root.join("config/loginusers.vdf"))
        .ok()
        .map(|raw| parse_loginusers_vdf(&raw))
        .unwrap_or_default();

    let userdata_dir = steam_root.join("userdata");
    let Ok(entries) = std::fs::read_dir(&userdata_dir) else {
        return Vec::new();
    };

    let mut accounts: Vec<(u64, SteamAccount)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name == "0" || name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let localconfig_path = entry.path().join("config").join("localconfig.vdf");
        if !localconfig_path.is_file() {
            continue;
        }
        let current_launch_options = std::fs::read_to_string(&localconfig_path)
            .ok()
            .and_then(|raw| read_launch_options(&raw, DEADLOCK_APP_ID).ok().flatten())
            .unwrap_or_default();
        let glamour_configured = is_glamour_configured(&current_launch_options);
        let launcher_needs_update = glamour_configured
            && !launcher_matches_expected(&current_launch_options, expected_launcher);

        let login = login_users.get(&name);
        let steam_id64 = login.map(|u| u.steam_id64.clone()).or_else(|| {
            name.parse::<u64>()
                .ok()
                .and_then(|id32| id32.checked_add(STEAM_ID64_BASE))
                .map(|id64| id64.to_string())
        });
        let persona_name = login
            .map(|u| u.persona_name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("Steam Account {name}"));
        let account_name = login.and_then(|u| u.account_name.clone());
        let most_recent = login.is_some_and(|u| u.most_recent);
        let ts = login.map(|u| u.timestamp).unwrap_or(0);

        accounts.push((
            ts,
            SteamAccount {
                account_id: name,
                steam_id64,
                persona_name,
                account_name,
                most_recent,
                localconfig_path,
                current_launch_options,
                glamour_configured,
                launcher_needs_update,
            },
        ));
    }

    // Sort: most recent first, then timestamp descending, then account_id ascending.
    accounts.sort_by(|(ts_a, a), (ts_b, b)| {
        b.most_recent
            .cmp(&a.most_recent)
            .then_with(|| ts_b.cmp(ts_a))
            .then_with(|| a.account_id.cmp(&b.account_id))
    });

    accounts.into_iter().map(|(_, acc)| acc).collect()
}

/// Converts a 64-bit SteamID string into its 32-bit Steam AccountID string.
pub fn steam_id64_to_account_id32(steam_id64: &str) -> Option<String> {
    let id64 = steam_id64.trim().parse::<u64>().ok()?;
    id64.checked_sub(STEAM_ID64_BASE).map(|id32| id32.to_string())
}

/// Parses Valve's `config/loginusers.vdf` into a map keyed by 32-bit `account_id`.
pub fn parse_loginusers_vdf(raw: &str) -> BTreeMap<String, LoginUser> {
    let mut out = BTreeMap::new();
    let Ok(roots) = parse_vdf_document(raw) else {
        return out;
    };
    let Some(users_block) = find_child_block(&roots, "users") else {
        return out;
    };
    for user_node in users_block {
        let VdfNodeKind::Block { children, .. } = &user_node.kind else {
            continue;
        };
        let Some(account_id) = steam_id64_to_account_id32(&user_node.key) else {
            continue;
        };
        let mut persona_name = String::new();
        let mut account_name = None;
        let mut most_recent = false;
        let mut timestamp = 0u64;

        for field in children {
            let VdfNodeKind::Value { value, .. } = &field.kind else {
                continue;
            };
            if field.key.eq_ignore_ascii_case("PersonaName") {
                persona_name = value.clone();
            } else if field.key.eq_ignore_ascii_case("AccountName") {
                if !value.is_empty() {
                    account_name = Some(value.clone());
                }
            } else if field.key.eq_ignore_ascii_case("MostRecent") {
                most_recent = value == "1" || value.eq_ignore_ascii_case("true");
            } else if field.key.eq_ignore_ascii_case("Timestamp") {
                timestamp = value.trim().parse::<u64>().unwrap_or(0);
            }
        }

        if persona_name.is_empty()
            && let Some(ref acct) = account_name
        {
            persona_name = acct.clone();
        }

        out.insert(
            account_id.clone(),
            LoginUser {
                steam_id64: user_node.key.clone(),
                account_id,
                persona_name,
                account_name,
                most_recent,
                timestamp,
            },
        );
    }
    out
}

/// Reads `UserLocalConfigStore -> Software -> Valve -> Steam -> apps -> <app_id> -> LaunchOptions`
/// from a `localconfig.vdf` string.
pub fn read_launch_options(raw: &str, app_id: &str) -> Result<Option<String>> {
    let roots = parse_vdf_document(raw)?;
    let path = [
        "UserLocalConfigStore",
        "Software",
        "Valve",
        "Steam",
        "apps",
        app_id,
    ];
    let mut cur = roots.as_slice();
    for seg in path {
        match find_child_block(cur, seg) {
            Some(children) => cur = children,
            None => return Ok(None),
        }
    }
    Ok(find_child_value(cur, "LaunchOptions").map(|(val, _)| val.to_string()))
}

/// Format-preserving patcher for `LaunchOptions` in `localconfig.vdf`.
///
/// Preserves all unrelated keys, comments, indentation, and line endings verbatim.
/// Inserts missing `"apps"`, `<app_id>`, or `"LaunchOptions"` blocks cleanly when needed.
pub fn patch_launch_options_in_vdf(
    raw: &str,
    app_id: &str,
    new_launch_options: &str,
) -> Result<String> {
    let roots = parse_vdf_document(raw)?;
    let eol = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let escaped = escape_vdf_string(new_launch_options);

    let chain = [
        "UserLocalConfigStore",
        "Software",
        "Valve",
        "Steam",
        "apps",
        app_id,
    ];

    // Walk as deep as existing blocks allow, tracking each matched block's closing brace offset.
    let mut cur_nodes = roots.as_slice();
    let mut matched_blocks: Vec<(&str, usize, usize)> = Vec::new(); // (key, open_brace, close_brace)
    for &seg in &chain {
        if let Some((open_brace, close_brace, children)) = find_child_block_with_span(cur_nodes, seg)
        {
            matched_blocks.push((seg, open_brace, close_brace));
            cur_nodes = children;
        } else {
            break;
        }
    }

    if matched_blocks.is_empty() {
        return Err(Error::VdfParse(
            "localconfig.vdf missing top-level \"UserLocalConfigStore\" block".into(),
        ));
    }

    let patched = if matched_blocks.len() == chain.len() {
        // `<app_id>` block exists! Check if `LaunchOptions` already exists inside it.
        if let Some((_, val_span)) = find_child_value(cur_nodes, "LaunchOptions") {
            let mut out = String::with_capacity(raw.len() + escaped.len() + 8);
            out.push_str(&raw[..val_span.start]);
            out.push('"');
            out.push_str(&escaped);
            out.push('"');
            out.push_str(&raw[val_span.end..]);
            out
        } else {
            // If setting to empty and LaunchOptions wasn't present at all, no edit needed.
            if new_launch_options.is_empty() {
                return Ok(raw.to_string());
            }
            let &(_, _, close_brace) = matched_blocks.last().unwrap();
            let entry_snippet = format!("\"LaunchOptions\"\t\t\"{escaped}\"");
            insert_before_close_brace(raw, close_brace, &entry_snippet, eol)
        }
    } else {
        // `<app_id>` block does not exist yet.
        if new_launch_options.is_empty() {
            return Ok(raw.to_string());
        }
        let missing = &chain[matched_blocks.len()..];
        let &(_, _, close_brace) = matched_blocks.last().unwrap();
        let (line_start, brace_indent, inline_close) = close_brace_indent_info(raw, close_brace);
        let base_indent = format!("{brace_indent}\t");
        let snippet = build_nested_vdf_snippet(missing, &escaped, &base_indent, eol);

        let mut out = String::with_capacity(raw.len() + snippet.len() + 32);
        if inline_close {
            out.push_str(&raw[..close_brace]);
            out.push_str(eol);
            out.push_str(&snippet);
            out.push_str(&brace_indent);
            out.push_str(&raw[close_brace..]);
        } else {
            out.push_str(&raw[..line_start]);
            out.push_str(&snippet);
            out.push_str(&raw[line_start..]);
        }
        out
    };

    // Self-verify round-trip before ever returning the patched document.
    let verified = read_launch_options(&patched, app_id)?;
    if verified.as_deref() != Some(new_launch_options) {
        return Err(Error::VdfParse(format!(
            "patched localconfig.vdf failed self-verification (expected {:?}, got {:?})",
            new_launch_options, verified
        )));
    }

    Ok(patched)
}

fn close_brace_indent_info(raw: &str, close_brace: usize) -> (usize, String, bool) {
    let before = &raw[..close_brace];
    let line_start = before.rfind('\n').map(|idx| idx + 1).unwrap_or(0);
    let prefix = &raw[line_start..close_brace];
    if prefix.bytes().all(|b| b == b' ' || b == b'\t') {
        (line_start, prefix.to_string(), false)
    } else {
        let indent: String = prefix
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .map(char::from)
            .collect();
        (line_start, indent, true)
    }
}

fn insert_before_close_brace(raw: &str, close_brace: usize, entry_line: &str, eol: &str) -> String {
    let (line_start, brace_indent, inline_close) = close_brace_indent_info(raw, close_brace);
    let mut out = String::with_capacity(raw.len() + entry_line.len() + brace_indent.len() * 2 + 16);
    if inline_close {
        out.push_str(&raw[..close_brace]);
        out.push_str(eol);
        out.push_str(&brace_indent);
        out.push('\t');
        out.push_str(entry_line);
        out.push_str(eol);
        out.push_str(&brace_indent);
        out.push_str(&raw[close_brace..]);
    } else {
        out.push_str(&raw[..line_start]);
        out.push_str(&brace_indent);
        out.push('\t');
        out.push_str(entry_line);
        out.push_str(eol);
        out.push_str(&raw[line_start..]);
    }
    out
}

fn build_nested_vdf_snippet(
    missing_keys: &[&str],
    escaped_launch_options: &str,
    base_indent: &str,
    eol: &str,
) -> String {
    let mut out = String::new();
    for (depth, key) in missing_keys.iter().enumerate() {
        let indent = format!("{base_indent}{}", "\t".repeat(depth));
        out.push_str(&indent);
        out.push('"');
        out.push_str(key);
        out.push('"');
        out.push_str(eol);
        out.push_str(&indent);
        out.push('{');
        out.push_str(eol);
    }
    let leaf_indent = format!("{base_indent}{}", "\t".repeat(missing_keys.len()));
    out.push_str(&leaf_indent);
    out.push_str("\"LaunchOptions\"\t\t\"");
    out.push_str(escaped_launch_options);
    out.push('"');
    out.push_str(eol);

    for depth in (0..missing_keys.len()).rev() {
        let indent = format!("{base_indent}{}", "\t".repeat(depth));
        out.push_str(&indent);
        out.push('}');
        out.push_str(eol);
    }
    out
}

/// Atomically backs up and patches `localconfig.vdf` on disk for a single account.
pub fn patch_localconfig_file(
    account_id: &str,
    localconfig_path: &Path,
    app_id: &str,
    new_launch_options: &str,
) -> Result<PatchLocalConfigResult> {
    let raw = std::fs::read_to_string(localconfig_path)?;
    let previous = read_launch_options(&raw, app_id)?.unwrap_or_default();

    if previous == new_launch_options {
        return Ok(PatchLocalConfigResult {
            account_id: account_id.to_string(),
            localconfig_path: localconfig_path.to_path_buf(),
            backup_path: None,
            previous_launch_options: previous,
            new_launch_options: new_launch_options.to_string(),
            changed: false,
        });
    }

    let patched = patch_launch_options_in_vdf(&raw, app_id, new_launch_options)?;
    if patched == raw {
        return Ok(PatchLocalConfigResult {
            account_id: account_id.to_string(),
            localconfig_path: localconfig_path.to_path_buf(),
            backup_path: None,
            previous_launch_options: previous,
            new_launch_options: new_launch_options.to_string(),
            changed: false,
        });
    }

    let backup_path = create_timestamped_backup(localconfig_path)?;
    atomic_write_vdf(localconfig_path, patched.as_bytes())?;

    Ok(PatchLocalConfigResult {
        account_id: account_id.to_string(),
        localconfig_path: localconfig_path.to_path_buf(),
        backup_path: Some(backup_path),
        previous_launch_options: previous,
        new_launch_options: new_launch_options.to_string(),
        changed: true,
    })
}

fn create_timestamped_backup(target: &Path) -> Result<PathBuf> {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let fname = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("localconfig.vdf");
    let mut candidate = target.with_file_name(format!("{fname}.glamour-backup.{epoch}"));
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = target.with_file_name(format!("{fname}.glamour-backup.{epoch}.{suffix}"));
        suffix += 1;
    }
    std::fs::copy(target, &candidate)?;
    if let Ok(f) = File::open(&candidate) {
        let _ = f.sync_all();
    }
    Ok(candidate)
}

fn atomic_write_vdf(target: &Path, bytes: &[u8]) -> Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let fname = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("localconfig.vdf");
    let seq = VDF_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{fname}.glamour-tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }
    if let Err(e) = std::fs::rename(&tmp_path, target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }
    Ok(())
}

// ============================================================================
// Smart Launch Options Composer & Remover
// ============================================================================

#[derive(Debug, Clone)]
struct ShellToken {
    raw: String,
    unquoted: String,
}

fn tokenize_launch_options(input: &str) -> Vec<ShellToken> {
    let mut tokens = Vec::new();
    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let n = chars.len();
    let mut i = 0usize;

    while i < n {
        while i < n && chars[i].1.is_whitespace() {
            i += 1;
        }
        if i >= n {
            break;
        }
        let start_byte = chars[i].0;
        let mut unquoted = String::new();
        let mut quote: Option<char> = None;

        while i < n {
            let ch = chars[i].1;
            match quote {
                None => {
                    if ch.is_whitespace() {
                        break;
                    }
                    if ch == '"' || ch == '\'' {
                        quote = Some(ch);
                        i += 1;
                    } else {
                        unquoted.push(ch);
                        i += 1;
                    }
                }
                Some('"') => {
                    if ch == '\\' && i + 1 < n {
                        if chars[i + 1].1 == '"' {
                            unquoted.push('"');
                            i += 2;
                        } else if chars[i + 1].1 == '\\' && i + 2 < n && chars[i + 2].1 == '"' {
                            unquoted.push('\\');
                            i += 2;
                        } else {
                            unquoted.push('\\');
                            i += 1;
                        }
                    } else if ch == '"' {
                        quote = None;
                        i += 1;
                    } else {
                        unquoted.push(ch);
                        i += 1;
                    }
                }
                Some('\'') => {
                    if ch == '\'' {
                        quote = None;
                        i += 1;
                    } else {
                        unquoted.push(ch);
                        i += 1;
                    }
                }
                Some(_) => {
                    i += 1;
                }
            }
        }

        let end_byte = if i < n { chars[i].0 } else { input.len() };
        let raw = input[start_byte..end_byte].to_string();
        if !raw.is_empty() {
            tokens.push(ShellToken { raw, unquoted });
        }
    }

    tokens
}

fn is_glamour_launcher_token(unquoted: &str) -> bool {
    let norm = unquoted.trim().replace('\\', "/");
    let fname = norm.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        fname.as_str(),
        "glamour-launch.sh"
            | "glamour-launch.cmd"
            | "glamour-launch.ps1"
            | "glamor-launch.sh"
            | "glamor-launch.cmd"
            | "glamor-launch.ps1"
            | "synclock-launch.sh"
            | "synclock-launch.cmd"
            | "synclock-launch.ps1"
    )
}

fn is_command_placeholder(unquoted: &str) -> bool {
    unquoted.eq_ignore_ascii_case("%command%")
}

/// Returns `true` if `launch_options` contains a Glamour (or legacy SyncLock) Steam launcher token
/// together with `%command%`.
pub fn is_glamour_configured(launch_options: &str) -> bool {
    let tokens = tokenize_launch_options(launch_options);
    let has_launcher = tokens.iter().any(|t| is_glamour_launcher_token(&t.unquoted));
    let has_cmd = tokens.iter().any(|t| is_command_placeholder(&t.unquoted));
    has_launcher && has_cmd
}

/// Returns the extracted launcher path from `launch_options`, if a Glamour (or legacy SyncLock) launcher token is present.
pub fn extract_configured_launcher_path(launch_options: &str) -> Option<String> {
    tokenize_launch_options(launch_options)
        .into_iter()
        .find(|t| is_glamour_launcher_token(&t.unquoted))
        .map(|t| t.unquoted)
}

pub(crate) fn normalize_cmp_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    #[cfg(target_os = "windows")]
    {
        s.to_ascii_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        s
    }
}

/// Returns `true` when `launch_options` references `expected_launcher` cleanly.
///
/// Intentionally compares the configured launcher token *without* stripping Windows `\\?\`
/// verbatim prefixes so broken `\\?\C:\...` Launch Options are flagged with
/// `launcher_needs_update = true` and repaired automatically on setup/update.
pub fn launcher_matches_expected(launch_options: &str, expected_launcher: &Path) -> bool {
    let expected_clean = strip_windows_verbatim_prefix(expected_launcher);
    let expected_norm = normalize_cmp_path(&expected_clean);
    extract_configured_launcher_path(launch_options)
        .map(|s| normalize_cmp_path(Path::new(&s)))
        .as_deref()
        == Some(expected_norm.as_str())
}

/// Detects other known wrapper commands chained in Launch Options (e.g. `sbc-launch`, `gamemoderun`, `mangohud`).
pub fn detect_chained_wrappers(launch_options: &str) -> Vec<String> {
    let tokens = tokenize_launch_options(launch_options);
    let mut wrappers = Vec::new();
    let mut seen = HashSet::new();
    for tok in tokens {
        if is_command_placeholder(&tok.unquoted) {
            break;
        }
        if is_glamour_launcher_token(&tok.unquoted) {
            continue;
        }
        let norm = tok.unquoted.replace('\\', "/");
        let base = norm.rsplit('/').next().unwrap_or(&tok.unquoted);
        if !base.is_empty() && seen.insert(base.to_ascii_lowercase()) {
            wrappers.push(base.to_string());
        }
    }
    wrappers
}

fn format_launcher_token(launcher_path: &Path, is_windows: bool) -> String {
    let clean = strip_windows_verbatim_prefix(launcher_path);
    let s = clean.to_string_lossy();
    let needs_quotes = is_windows
        || s.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\'' | '$' | '`' | ';' | '&' | '|' | '(' | ')' | '<' | '>'
                )
        });
    if needs_quotes {
        let escaped = s.replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        s.into_owned()
    }
}

/// Composes Steam Launch Options that wire in `launcher_path` cleanly while preserving existing
/// environment variables, chained wrappers (`sbc-launch`, `deadlock-launch`, `gamemoderun`,
/// `mangohud`), and trailing game flags (`-novid`, `-vulkan`, `-condebug`), always maintaining
/// strictly ONE `%command%`.
pub fn compose_launch_options(current: &str, launcher_path: &Path, is_windows: bool) -> String {
    let tokens = tokenize_launch_options(current);
    let has_command = tokens.iter().any(|t| is_command_placeholder(&t.unquoted));

    let mut pre: Vec<String> = Vec::new();
    let mut post: Vec<String> = Vec::new();

    if has_command {
        let mut seen_command = false;
        for tok in tokens {
            if is_glamour_launcher_token(&tok.unquoted) {
                continue;
            }
            if is_command_placeholder(&tok.unquoted) {
                seen_command = true;
                continue;
            }
            if seen_command {
                post.push(tok.raw);
            } else {
                pre.push(tok.raw);
            }
        }
    } else {
        for tok in tokens {
            if is_glamour_launcher_token(&tok.unquoted) {
                continue;
            }
            post.push(tok.raw);
        }
    }

    let launcher_tok = format_launcher_token(launcher_path, is_windows);
    let mut out = Vec::with_capacity(pre.len() + post.len() + 2);
    out.extend(pre);
    out.push(launcher_tok);
    out.push("%command%".to_string());
    out.extend(post);
    out.join(" ")
}

/// Removes ONLY Glamour's (or legacy SyncLock's) launcher token from `current`.
///
/// - If nothing else remains (only bare `%command%`), returns `""`.
/// - Preserves chained wrappers + `%command%` + trailing flags (e.g. `gamemoderun %command% -novid`).
/// - If only trailing flags remain after removing Glamour (e.g. `<launcher> %command% -novid`),
///   cleanly returns `"-novid"`.
pub fn strip_launch_options(current: &str) -> String {
    let tokens = tokenize_launch_options(current);
    let had_glamour = tokens.iter().any(|t| is_glamour_launcher_token(&t.unquoted));
    if !had_glamour {
        return current.trim().to_string();
    }

    let has_command = tokens.iter().any(|t| is_command_placeholder(&t.unquoted));
    if !has_command {
        let kept: Vec<String> = tokens
            .into_iter()
            .filter(|t| !is_glamour_launcher_token(&t.unquoted))
            .map(|t| t.raw)
            .collect();
        return kept.join(" ");
    }

    let mut pre: Vec<String> = Vec::new();
    let mut post: Vec<String> = Vec::new();
    let mut seen_command = false;
    for tok in tokens {
        if is_glamour_launcher_token(&tok.unquoted) {
            continue;
        }
        if is_command_placeholder(&tok.unquoted) {
            seen_command = true;
            continue;
        }
        if seen_command {
            post.push(tok.raw);
        } else {
            pre.push(tok.raw);
        }
    }

    if pre.is_empty() && post.is_empty() {
        return String::new();
    }
    if pre.is_empty() {
        return post.join(" ");
    }

    let mut out = Vec::with_capacity(pre.len() + post.len() + 1);
    out.extend(pre);
    out.push("%command%".to_string());
    out.extend(post);
    out.join(" ")
}

// ============================================================================
// Valve Text VDF Lexer & Span-Preserving Structural Parser
// ============================================================================

#[derive(Debug, Clone)]
enum VdfToken {
    Word { span: Range<usize>, value: String },
    OpenBrace(usize),
    CloseBrace(usize),
}

#[derive(Debug, Clone)]
struct VdfNodeSpan {
    key: String,
    kind: VdfNodeKind,
}

#[derive(Debug, Clone)]
enum VdfNodeKind {
    Value {
        value: String,
        val_span: Range<usize>,
    },
    Block {
        open_brace: usize,
        close_brace: usize,
        children: Vec<VdfNodeSpan>,
    },
}

fn escape_vdf_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn lex_vdf(raw: &str) -> Result<Vec<VdfToken>> {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = if raw.starts_with('\u{FEFF}') { 3 } else { 0 };
    let mut tokens = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Single-line `//` comment.
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'{' {
            tokens.push(VdfToken::OpenBrace(i));
            i += 1;
            continue;
        }
        if b == b'}' {
            tokens.push(VdfToken::CloseBrace(i));
            i += 1;
            continue;
        }
        if b == b'"' {
            let start = i;
            i += 1;
            let mut val = String::new();
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    let next = bytes[i + 1];
                    match next {
                        b'"' => {
                            val.push('"');
                            i += 2;
                            continue;
                        }
                        b'\\' => {
                            val.push('\\');
                            i += 2;
                            continue;
                        }
                        b'n' => {
                            val.push('\n');
                            i += 2;
                            continue;
                        }
                        b'r' => {
                            val.push('\r');
                            i += 2;
                            continue;
                        }
                        b't' => {
                            val.push('\t');
                            i += 2;
                            continue;
                        }
                        _ => {
                            // Valve VDF occasionally contains unescaped Windows backslashes
                            // like `C:\Program Files`. Preserve unknown `\x` literally.
                            val.push('\\');
                            i += 1;
                            continue;
                        }
                    }
                }
                if bytes[i] == b'"' {
                    i += 1;
                    closed = true;
                    break;
                }
                let ch = raw[i..].chars().next().unwrap();
                val.push(ch);
                i += ch.len_utf8();
            }
            if !closed {
                return Err(Error::VdfParse(format!(
                    "unterminated quoted string starting at byte {start}"
                )));
            }
            tokens.push(VdfToken::Word {
                span: start..i,
                value: val,
            });
            continue;
        }

        // Unquoted bareword token.
        let start = i;
        while i < len {
            let c = bytes[i];
            if c.is_ascii_whitespace() || c == b'{' || c == b'}' || c == b'"' {
                break;
            }
            if c == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
                break;
            }
            let ch = raw[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
        tokens.push(VdfToken::Word {
            span: start..i,
            value: raw[start..i].to_string(),
        });
    }

    Ok(tokens)
}

fn parse_vdf_document(raw: &str) -> Result<Vec<VdfNodeSpan>> {
    let tokens = lex_vdf(raw)?;
    let mut pos = 0usize;
    let nodes = parse_vdf_entries(&tokens, &mut pos, false)?;
    if pos != tokens.len() {
        return Err(Error::VdfParse(
            "unexpected trailing tokens in VDF document".into(),
        ));
    }
    Ok(nodes)
}

fn parse_vdf_entries(
    tokens: &[VdfToken],
    pos: &mut usize,
    expect_close: bool,
) -> Result<Vec<VdfNodeSpan>> {
    let mut nodes = Vec::new();
    while *pos < tokens.len() {
        match &tokens[*pos] {
            VdfToken::CloseBrace(_) => {
                if expect_close {
                    return Ok(nodes);
                }
                return Err(Error::VdfParse("unexpected '}' at top level of VDF".into()));
            }
            VdfToken::OpenBrace(off) => {
                return Err(Error::VdfParse(format!(
                    "unexpected '{{' without key at byte {off}"
                )));
            }
            VdfToken::Word { value: key, .. } => {
                let key = key.clone();
                *pos += 1;
                if *pos >= tokens.len() {
                    return Err(Error::VdfParse(format!(
                        "unexpected EOF after VDF key \"{key}\""
                    )));
                }
                match &tokens[*pos] {
                    VdfToken::OpenBrace(open_brace) => {
                        let open_brace = *open_brace;
                        *pos += 1;
                        let children = parse_vdf_entries(tokens, pos, true)?;
                        let close_brace = match tokens.get(*pos) {
                            Some(VdfToken::CloseBrace(off)) => {
                                *pos += 1;
                                *off
                            }
                            _ => {
                                return Err(Error::VdfParse(format!(
                                    "missing closing '}}' for VDF block \"{key}\""
                                )));
                            }
                        };
                        nodes.push(VdfNodeSpan {
                            key,
                            kind: VdfNodeKind::Block {
                                open_brace,
                                close_brace,
                                children,
                            },
                        });
                    }
                    VdfToken::Word { span, value } => {
                        let val_span = span.clone();
                        let value = value.clone();
                        *pos += 1;
                        nodes.push(VdfNodeSpan {
                            key,
                            kind: VdfNodeKind::Value { value, val_span },
                        });
                    }
                    VdfToken::CloseBrace(off) => {
                        return Err(Error::VdfParse(format!(
                            "unexpected '}}' after VDF key \"{key}\" at byte {off}"
                        )));
                    }
                }
            }
        }
    }
    if expect_close {
        return Err(Error::VdfParse("unclosed '{' block in VDF".into()));
    }
    Ok(nodes)
}

fn find_child_block<'a>(nodes: &'a [VdfNodeSpan], key: &str) -> Option<&'a [VdfNodeSpan]> {
    nodes.iter().find_map(|n| {
        if n.key.eq_ignore_ascii_case(key)
            && let VdfNodeKind::Block { children, .. } = &n.kind
        {
            Some(children.as_slice())
        } else {
            None
        }
    })
}

fn find_child_block_with_span<'a>(
    nodes: &'a [VdfNodeSpan],
    key: &str,
) -> Option<(usize, usize, &'a [VdfNodeSpan])> {
    nodes.iter().find_map(|n| {
        if n.key.eq_ignore_ascii_case(key)
            && let VdfNodeKind::Block {
                open_brace,
                close_brace,
                children,
            } = &n.kind
        {
            Some((*open_brace, *close_brace, children.as_slice()))
        } else {
            None
        }
    })
}

fn find_child_value<'a>(nodes: &'a [VdfNodeSpan], key: &str) -> Option<(&'a str, Range<usize>)> {
    nodes.iter().find_map(|n| {
        if n.key.eq_ignore_ascii_case(key)
            && let VdfNodeKind::Value { value, val_span } = &n.kind
        {
            Some((value.as_str(), val_span.clone()))
        } else {
            None
        }
    })
}

// ============================================================================
// Steam Process Detection & Lifecycle Helpers
// ============================================================================

/// Returns `true` if the Steam desktop client process is currently running.
pub fn is_steam_running() -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(rd) = std::fs::read_dir("/proc") else {
            return false;
        };
        let my_pid = std::process::id().to_string();
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(pid_str) = name.to_str() else {
                continue;
            };
            if pid_str == my_pid || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let proc_dir = entry.path();
            if is_linux_zombie(&proc_dir) {
                continue;
            }
            if let Ok(comm) = std::fs::read_to_string(proc_dir.join("comm"))
                && comm.trim() == "steam"
            {
                return true;
            }
            if let Ok(cmdline) = std::fs::read(proc_dir.join("cmdline")) {
                let first_arg = cmdline.split(|&b| b == 0).next().unwrap_or(&[]);
                let arg0 = String::from_utf8_lossy(first_arg);
                if arg0.ends_with("/ubuntu12_32/steam") || arg0.ends_with("/ubuntu12_64/steam") {
                    return true;
                }
            }
        }
        false
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let Ok(out) = Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq steam.exe", "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let stdout = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
        stdout.contains("\"steam.exe\"")
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
fn is_linux_zombie(proc_dir: &Path) -> bool {
    let Ok(stat) = std::fs::read_to_string(proc_dir.join("stat")) else {
        return false;
    };
    if let Some(rparen) = stat.rfind(')') {
        let after = stat[rparen + 1..].trim_start();
        return after.starts_with('Z');
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn compute_sanitized_appimage_env(
    vars: &[(String, String)],
    appdir: &str,
) -> (Vec<String>, Vec<(String, String)>) {
    let appdir_trimmed = appdir.trim_end_matches('/');
    if appdir_trimmed.is_empty() {
        return (Vec::new(), Vec::new());
    }

    const ALWAYS_REMOVE: &[&str] = &[
        "APPIMAGE",
        "APPDIR",
        "ARGV0",
        "OWD",
        "OLDPWD",
        "PYTHONHOME",
        "PYTHONDONTWRITEBYTECODE",
        "GTK_THEME",
        "WEBKIT_GST_ALLOWED_URI_PROTOCOLS",
    ];

    let mut remove_keys: Vec<String> = ALWAYS_REMOVE.iter().map(|s| (*s).to_string()).collect();
    let mut updated_vars: Vec<(String, String)> = Vec::new();

    for (key, val) in vars {
        if ALWAYS_REMOVE.contains(&key.as_str()) {
            continue;
        }
        if !val.contains(appdir_trimmed) {
            continue;
        }
        if val.contains(':') {
            let kept: Vec<&str> = val
                .split(':')
                .filter(|entry| !entry.is_empty() && !entry.contains(appdir_trimmed))
                .collect();
            if kept.is_empty() {
                remove_keys.push(key.clone());
            } else {
                updated_vars.push((key.clone(), kept.join(":")));
            }
        } else {
            remove_keys.push(key.clone());
        }
    }

    (remove_keys, updated_vars)
}

/// Removes AppImage-injected environment variables (`APPDIR`, `PYTHONHOME`, `PYTHONPATH`,
/// `LD_LIBRARY_PATH`, `PERLLIB`, `QT_PLUGIN_PATH`, `GST_*`, `GTK_*`, and `$APPDIR` prefixes in
/// `PATH`/`XDG_DATA_DIRS`) from a child [`Command`] on Linux so spawned external programs
/// (especially Steam and Proton's Python runtime) never inherit temporary FUSE mount paths.
#[cfg(target_os = "linux")]
pub fn sanitize_linux_appimage_env(cmd: &mut Command) {
    let Some(appdir) = std::env::var_os("APPDIR") else {
        return;
    };
    let appdir_str = appdir.to_string_lossy().into_owned();
    let current_vars: Vec<(String, String)> = std::env::vars().collect();
    let (remove_keys, updated_vars) = compute_sanitized_appimage_env(&current_vars, &appdir_str);
    for key in remove_keys {
        cmd.env_remove(key);
    }
    for (key, val) in updated_vars {
        cmd.env(key, val);
    }
}

/// Gracefully requests Steam shutdown (`steam -shutdown` / `steam.exe -shutdown`) and polls
/// up to 10 seconds for Steam to exit.
pub fn request_steam_shutdown() -> Result<()> {
    if !is_steam_running() {
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        let root = discover_steam_root();
        let is_flatpak = root
            .as_deref()
            .is_some_and(|p| p.to_string_lossy().contains(".var/app/com.valvesoftware.Steam"));
        let mut cmd = if is_flatpak {
            let mut c = Command::new("flatpak");
            c.args(["run", "com.valvesoftware.Steam", "-shutdown"]);
            c
        } else {
            let mut c = Command::new("steam");
            c.arg("-shutdown");
            c
        };
        sanitize_linux_appimage_env(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::Process(format!("failed to run steam -shutdown: {e}")))?;
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let steam_exe = discover_steam_root()
            .map(|r| r.join("steam.exe"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("steam.exe"));
        Command::new(&steam_exe)
            .arg("-shutdown")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| Error::Process(format!("failed to run steam.exe -shutdown: {e}")))?;
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !is_steam_running() {
            // Brief settle pause so Steam finishes flushing localconfig.vdf on exit.
            std::thread::sleep(Duration::from_millis(350));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    Err(Error::Process(
        "Steam did not exit within 10 seconds after -shutdown; please exit Steam manually and retry."
            .into(),
    ))
}

/// Launches the Steam desktop client detached.
pub fn launch_steam() -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let root = discover_steam_root();
        let is_flatpak = root
            .as_deref()
            .is_some_and(|p| p.to_string_lossy().contains(".var/app/com.valvesoftware.Steam"));
        let mut cmd = if is_flatpak {
            let mut c = Command::new("flatpak");
            c.args(["run", "com.valvesoftware.Steam"]);
            c
        } else {
            Command::new("steam")
        };
        sanitize_linux_appimage_env(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::Process(format!("failed to launch Steam: {e}")))?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let steam_exe = discover_steam_root()
            .map(|r| r.join("steam.exe"))
            .filter(|p| p.is_file());
        if let Some(exe) = steam_exe {
            Command::new(exe)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| Error::Process(format!("failed to launch steam.exe: {e}")))?;
        } else {
            Command::new("cmd")
                .args(["/C", "start", "", "steam://open/main"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| Error::Process(format!("failed to open Steam URI: {e}")))?;
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err(Error::Process("launch_steam unsupported on this OS".into()))
    }
}

/// Launches Deadlock via Steam (`steam://rungameid/1422450`).
pub fn launch_deadlock() -> Result<()> {
    let uri = format!("steam://rungameid/{DEADLOCK_APP_ID}");
    #[cfg(target_os = "linux")]
    {
        let mut cmd = Command::new("xdg-open");
        sanitize_linux_appimage_env(&mut cmd);
        cmd.arg(&uri)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::Process(format!("failed to open {uri} via xdg-open: {e}")))?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        Command::new("cmd")
            .args(["/C", "start", "", &uri])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| Error::Process(format!("failed to open {uri}: {e}")))?;
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err(Error::Process(format!(
            "cannot open {uri} on unsupported OS"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::{compute_sanitized_appimage_env, parse_reg_query_string_value};

    #[test]
    fn windows_reg_query_parses_steam_path_with_spaces() {
        let out = "\r\n\
HKEY_CURRENT_USER\\Software\\Valve\\Steam\r\n\
    SteamPath    REG_SZ    c:/program files (x86)/steam\r\n\r\n";
        assert_eq!(
            parse_reg_query_string_value(out, "SteamPath").as_deref(),
            Some("c:/program files (x86)/steam")
        );
    }

    #[test]
    fn appimage_env_sanitizer_strips_pythonhome_and_all_mount_paths() {
        let appdir = "/tmp/.mount_GlamoueIChAG";
        let vars = vec![
            ("APPDIR".into(), appdir.into()),
            ("APPIMAGE".into(), "/home/u/Glamour_0.2.0_amd64.AppImage".into()),
            ("PYTHONHOME".into(), format!("{appdir}/usr/")),
            ("PYTHONPATH".into(), format!("{appdir}/usr/share/pyshared/:")),
            ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
            ("PERLLIB".into(), format!("{appdir}/usr/share/perl5/:{appdir}/usr/lib/perl5/:")),
            ("QT_PLUGIN_PATH".into(), format!("{appdir}/usr/lib/qt5/plugins/:")),
            ("GST_PLUGIN_SYSTEM_PATH_1_0".into(), format!("{appdir}/usr/lib/gstreamer-1.0:")),
            ("GTK_EXE_PREFIX".into(), format!("{appdir}//usr")),
            ("GTK_THEME".into(), "Adwaita:dark".into()),
            ("OLDPWD".into(), format!("{appdir}/usr")),
            (
                "PATH".into(),
                format!("{appdir}/usr/bin/:{appdir}/usr/sbin/:/usr/local/bin:/usr/bin"),
            ),
            (
                "XDG_DATA_DIRS".into(),
                format!("{appdir}/usr/share/:/usr/local/share:/usr/share"),
            ),
            ("DISPLAY".into(), ":0".into()),
            ("WAYLAND_DISPLAY".into(), "wayland-1".into()),
        ];

        let (removed, updated) = compute_sanitized_appimage_env(&vars, appdir);
        for key in [
            "APPDIR",
            "APPIMAGE",
            "PYTHONHOME",
            "PYTHONPATH",
            "PYTHONDONTWRITEBYTECODE",
            "PERLLIB",
            "QT_PLUGIN_PATH",
            "GST_PLUGIN_SYSTEM_PATH_1_0",
            "GTK_EXE_PREFIX",
            "GTK_THEME",
            "OLDPWD",
        ] {
            assert!(
                removed.iter().any(|k| k == key),
                "expected {key} to be removed, got removed={removed:?}"
            );
        }
        assert!(updated.contains(&("PATH".into(), "/usr/local/bin:/usr/bin".into())));
        assert!(updated.contains(&("XDG_DATA_DIRS".into(), "/usr/local/share:/usr/share".into())));
        assert!(!removed.iter().any(|k| k == "DISPLAY" || k == "WAYLAND_DISPLAY"));
        for (_, val) in &updated {
            assert!(!val.contains(appdir), "leaked APPDIR in updated env: {val}");
        }
    }
}
