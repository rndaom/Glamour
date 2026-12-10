//! Built-in GitHub Releases SemVer update checker and OS-matched installer asset selector.

use std::cmp::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use glamour_agent::identity::unix_now_secs;

use crate::branding::{APP_NAME, GITHUB_OWNER, GITHUB_REPO};
use crate::{Error, Result};

const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size_bytes: u64,
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_name: String,
    pub release_url: String,
    pub release_notes: String,
    pub published_at: Option<String>,
    pub recommended_asset: Option<ReleaseAsset>,
    pub all_assets: Vec<ReleaseAsset>,
    pub checksums_url: Option<String>,
    pub checked_at_epoch_s: u64,
}

/// Parses a strict SemVer 2.0.0 version string (allowing a leading `v`/`V` prefix and optional
/// `-prerelease` / `+build` suffixes).
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let without_build = stripped.split('+').next().unwrap_or(stripped);
    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, pre)) if !pre.is_empty() => (c, Some(pre.to_string())),
        Some(_) => return None,
        None => (without_build, None),
    };

    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }

    Some(SemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

/// Compares two SemVer versions according to SemVer 2.0.0 precedence rules.
pub fn compare_semver(a: &SemVer, b: &SemVer) -> Ordering {
    (a.major, a.minor, a.patch)
        .cmp(&(b.major, b.minor, b.patch))
        .then_with(|| match (&a.prerelease, &b.prerelease) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(pa), Some(pb)) => compare_prerelease(pa, pb),
        })
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(xa), Some(xb)) => {
                let ord = match (xa.parse::<u64>(), xb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => xa.cmp(xb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Returns `true` iff `candidate` is strictly newer than `current` per SemVer 2.0.0.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => compare_semver(&cand, &cur) == Ordering::Greater,
        _ => false,
    }
}

fn is_valid_github_repo_slug(slug: &str) -> bool {
    let Some((owner, repo)) = slug.split_once('/') else {
        return false;
    };
    if repo.contains('/') {
        return false;
    }
    for part in [owner, repo] {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.len() > 100
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return false;
        }
    }
    true
}

fn is_https_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://")
        && trimmed.len() > "https://".len()
        && !trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Queries GitHub Releases (`releases/latest`) and returns structured update metadata and the
/// best matching installer asset for the current OS.
pub async fn check_for_updates(
    current_version: &str,
    repo_override: Option<&str>,
) -> Result<UpdateCheckResult> {
    let repo_slug = repo_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{GITHUB_OWNER}/{GITHUB_REPO}"));
    if !is_valid_github_repo_slug(&repo_slug) {
        return Err(Error::InvalidInput(format!(
            "invalid GitHub repo override '{repo_slug}' (expected 'owner/repo')"
        )));
    }

    let url = format!("https://api.github.com/repos/{repo_slug}/releases/latest");
    let client = reqwest::Client::builder()
        .timeout(UPDATE_CHECK_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(format!("{APP_NAME}/{current_version}"))
        .build()?;

    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?;

    let status = resp.status();
    if status.as_u16() == 429
        || (status.as_u16() == 403
            && resp
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|v| v.to_str().ok())
                == Some("0"))
    {
        return Err(Error::Process(
            "GitHub API rate limit reached; try checking for updates again later.".into(),
        ));
    }
    if !status.is_success() {
        return Err(Error::HttpStatus {
            status: status.as_u16(),
            url,
        });
    }

    let payload: serde_json::Value = resp.json().await?;
    parse_github_release_json(current_version, &payload, std::env::consts::OS)
}

/// Parses a GitHub Releases API JSON payload and picks the best installer asset for `target_os`.
pub fn parse_github_release_json(
    current_version: &str,
    payload: &serde_json::Value,
    target_os: &str,
) -> Result<UpdateCheckResult> {
    let tag_name = payload
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::InvalidInput("GitHub release JSON missing tag_name".into()))?;

    let latest_version = tag_name
        .strip_prefix('v')
        .or_else(|| tag_name.strip_prefix('V'))
        .unwrap_or(tag_name)
        .to_string();

    let release_name = payload
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(tag_name)
        .to_string();

    let release_url = payload
        .get("html_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|u| is_https_url(u))
        .unwrap_or("")
        .to_string();

    let is_draft_or_prerelease = payload
        .get("draft")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || payload
            .get("prerelease")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

    let release_notes = payload
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let published_at = payload
        .get("published_at")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let all_assets: Vec<ReleaseAsset> = payload
        .get("assets")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let name = item.get("name")?.as_str()?.to_string();
                    let download_url = item.get("browser_download_url")?.as_str()?.trim().to_string();
                    if !is_https_url(&download_url) {
                        return None;
                    }
                    let size_bytes = item.get("size").and_then(|s| s.as_u64()).unwrap_or(0);
                    let content_type = item
                        .get("content_type")
                        .and_then(|s| s.as_str())
                        .map(str::to_string);
                    Some(ReleaseAsset {
                        name,
                        download_url,
                        size_bytes,
                        content_type,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let checksums_url = find_checksums_url(&all_assets);
    let recommended_asset = select_best_asset_for_os(&all_assets, target_os);
    let update_available =
        !is_draft_or_prerelease && is_newer_version(current_version, &latest_version);

    Ok(UpdateCheckResult {
        current_version: current_version.to_string(),
        latest_version,
        update_available,
        release_name,
        release_url,
        release_notes,
        published_at,
        recommended_asset,
        all_assets,
        checksums_url,
        checked_at_epoch_s: unix_now_secs(),
    })
}

pub fn find_checksums_url(assets: &[ReleaseAsset]) -> Option<String> {
    assets
        .iter()
        .find(|a| {
            let low = a.name.to_ascii_lowercase();
            low == "sha256sums.txt" || low == "sha256sums" || low.contains("checksums")
        })
        .map(|a| a.download_url.clone())
}

fn asset_matches_arch(name_lower: &str, target_arch: &str) -> bool {
    let tokens: Vec<&str> = name_lower
        .split(['-', '_', '.', ' '])
        .filter(|t| !t.is_empty())
        .collect();
    let has_x64 = tokens.iter().any(|t| matches!(*t, "x86_64" | "amd64" | "x64"))
        || name_lower.contains("x86_64");
    let has_arm64 = tokens.iter().any(|t| matches!(*t, "arm64" | "aarch64"));
    let has_x86 = !has_x64
        && tokens
            .iter()
            .any(|t| matches!(*t, "x86" | "i686" | "i386" | "win32"));
    match target_arch {
        "x86_64" => !has_arm64 && !has_x86,
        "aarch64" => !has_x64 && !has_x86,
        "x86" => !has_x64 && !has_arm64,
        _ => true,
    }
}

/// Selects the preferred release asset for `target_os` (`"windows"` or `"linux"`) on the host CPU arch.
///
/// - Windows: `-setup.exe` -> `.exe` -> `.msi` -> `.zip`
/// - Linux: `.AppImage` -> `.deb` -> `.rpm` -> `.tar.gz`
pub fn select_best_asset_for_os(assets: &[ReleaseAsset], target_os: &str) -> Option<ReleaseAsset> {
    select_best_asset_for(assets, target_os, std::env::consts::ARCH)
}

/// Selects the preferred release asset for an explicit `(target_os, target_arch)` pair.
pub fn select_best_asset_for(
    assets: &[ReleaseAsset],
    target_os: &str,
    target_arch: &str,
) -> Option<ReleaseAsset> {
    let mut ranked: Vec<(u8, &ReleaseAsset)> = Vec::new();
    for asset in assets {
        let low = asset.name.to_ascii_lowercase();
        if low.ends_with(".sig")
            || low.ends_with(".asc")
            || low.ends_with(".sha256")
            || low.ends_with(".txt")
            || low.contains("checksum")
            || !asset_matches_arch(&low, target_arch)
        {
            continue;
        }
        let score = match target_os {
            "windows" => {
                if low.ends_with("-setup.exe") || low.ends_with("_setup.exe") {
                    Some(0)
                } else if low.ends_with(".exe") {
                    Some(1)
                } else if low.ends_with(".msi") {
                    Some(2)
                } else if low.ends_with(".zip") {
                    if low.contains("linux") || low.contains("macos") || low.contains("darwin") {
                        None
                    } else if low.contains("win") || low.contains("x64") || low.contains("x86_64") {
                        Some(3)
                    } else {
                        Some(4)
                    }
                } else {
                    None
                }
            }
            "linux" => {
                if low.ends_with(".appimage") {
                    Some(0)
                } else if low.ends_with(".deb") {
                    Some(1)
                } else if low.ends_with(".rpm") {
                    Some(2)
                } else if low.ends_with(".tar.gz") || low.ends_with(".tgz") {
                    if low.contains("windows") || low.contains("macos") || low.contains("darwin") {
                        None
                    } else if low.contains("linux") || low.contains("x86_64") || low.contains("amd64")
                    {
                        Some(3)
                    } else {
                        Some(4)
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(rank) = score {
            ranked.push((rank, asset));
        }
    }

    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
    ranked.into_iter().next().map(|(_, asset)| asset.clone())
}

#[cfg(test)]
mod tests {
    use super::{ReleaseAsset, is_https_url, is_valid_github_repo_slug, select_best_asset_for};

    #[test]
    fn validates_repo_slug_and_https_urls() {
        assert!(is_valid_github_repo_slug("rndaom/glamour"));
        assert!(is_valid_github_repo_slug("my-org/my.repo_2"));
        assert!(!is_valid_github_repo_slug("rndaom/glamour/extra"));
        assert!(!is_valid_github_repo_slug("../evil/repo"));
        assert!(!is_valid_github_repo_slug("onlyowner"));
        assert!(!is_valid_github_repo_slug("owner/repo?foo=1"));

        assert!(is_https_url("https://github.com/rndaom/glamour/releases"));
        assert!(!is_https_url("http://github.com/rndaom/glamour/releases"));
        assert!(!is_https_url("https://"));
        assert!(!is_https_url("https://github.com/rndaom/glamour bad"));
    }

    #[test]
    fn selects_matching_architecture_asset() {
        let assets = vec![
            ReleaseAsset {
                name: "Glamour_0.2.4_arm64-setup.exe".into(),
                download_url: "https://github.com/rndaom/glamour/releases/download/v0.2.4/Glamour_0.2.4_arm64-setup.exe".into(),
                size_bytes: 100,
                content_type: None,
            },
            ReleaseAsset {
                name: "Glamour_0.2.4_x64-setup.exe".into(),
                download_url: "https://github.com/rndaom/glamour/releases/download/v0.2.4/Glamour_0.2.4_x64-setup.exe".into(),
                size_bytes: 100,
                content_type: None,
            },
        ];
        assert_eq!(
            select_best_asset_for(&assets, "windows", "x86_64").map(|a| a.name),
            Some("Glamour_0.2.4_x64-setup.exe".into())
        );
        assert_eq!(
            select_best_asset_for(&assets, "windows", "aarch64").map(|a| a.name),
            Some("Glamour_0.2.4_arm64-setup.exe".into())
        );
    }
}
