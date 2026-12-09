//! Safe `gameinfo.gi` patcher and restorer for `Game citadel/synclock`.
//!
//! Places `Game citadel/synclock` immediately above `Game citadel/addons` (or `Game citadel`
//! if `addons` is absent), preserving Valve's `PGIVersion` token and all existing lines.

use std::path::{Path, PathBuf};

use crate::{Error, Result};

const SYNCLOCK_SEARCH_ENTRY: &str = "citadel/synclock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchOutcome {
    AlreadyInstalled,
    Installed { backup_path: Option<PathBuf> },
}

pub fn install_synclock_search_path(
    citadel_dir: impl AsRef<Path>,
    backup_date: &str,
) -> Result<PatchOutcome> {
    let citadel_dir = citadel_dir.as_ref();
    let gi_path = citadel_dir.join("gameinfo.gi");
    let raw = std::fs::read_to_string(&gi_path)?;

    if has_synclock_line(&raw) {
        return Ok(PatchOutcome::AlreadyInstalled);
    }

    let backup_path = citadel_dir.join(format!("gameinfo.gi.bak-{backup_date}"));
    let created_backup = if !backup_path.exists() {
        std::fs::copy(&gi_path, &backup_path)?;
        Some(backup_path)
    } else {
        None
    };

    let line_ending = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = Vec::new();
    let mut inserted = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if !inserted && is_anchor_line(trimmed) {
            out.push("\t\t\tGame\t\t\t\tcitadel/synclock");
            inserted = true;
        }
        out.push(line);
    }

    if !inserted {
        return Err(Error::GameInfo(
            "could not find 'Game citadel/addons' or 'Game citadel' inside gameinfo.gi".into(),
        ));
    }

    let mut updated = out.join(line_ending);
    if raw.ends_with('\n') {
        updated.push_str(line_ending);
    }

    let tmp_path = citadel_dir.join("gameinfo.gi.synclock-tmp");
    std::fs::write(&tmp_path, updated)?;
    std::fs::rename(&tmp_path, &gi_path)?;

    Ok(PatchOutcome::Installed {
        backup_path: created_backup,
    })
}

pub fn remove_synclock_search_path(citadel_dir: impl AsRef<Path>) -> Result<bool> {
    let citadel_dir = citadel_dir.as_ref();
    let gi_path = citadel_dir.join("gameinfo.gi");
    let raw = std::fs::read_to_string(&gi_path)?;
    if !has_synclock_line(&raw) {
        return Ok(false);
    }

    let line_ending = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let kept: Vec<&str> = raw
        .lines()
        .filter(|line| !is_synclock_line(line.trim()))
        .collect();
    let mut updated = kept.join(line_ending);
    if raw.ends_with('\n') {
        updated.push_str(line_ending);
    }

    let tmp_path = citadel_dir.join("gameinfo.gi.synclock-tmp");
    std::fs::write(&tmp_path, updated)?;
    std::fs::rename(&tmp_path, &gi_path)?;
    Ok(true)
}

fn has_synclock_line(raw: &str) -> bool {
    raw.lines().any(|l| is_synclock_line(l.trim()))
}

fn is_synclock_line(trimmed: &str) -> bool {
    let mut parts = trimmed.split_whitespace();
    matches!((parts.next(), parts.next()), (Some(k), Some(v)) if k.eq_ignore_ascii_case("Game") && v.eq_ignore_ascii_case(SYNCLOCK_SEARCH_ENTRY))
}

fn is_anchor_line(trimmed: &str) -> bool {
    let mut parts = trimmed.split_whitespace();
    matches!(
        (parts.next(), parts.next()),
        (Some(k), Some(v))
            if k.eq_ignore_ascii_case("Game")
                && (v.eq_ignore_ascii_case("citadel/addons") || v.eq_ignore_ascii_case("citadel"))
    )
}
