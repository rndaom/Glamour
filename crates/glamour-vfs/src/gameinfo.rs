//! Safe structural `gameinfo.gi` patcher, restorer, and backup recovery for `Game citadel/glamour`.
//!
//! Parses Source 2 KeyValues blocks structurally to scope edits strictly inside
//! `FileSystem { SearchPaths { ... } }` (tracking brace depth and ignoring `//` and `/* ... */`
//! comments), placing `Game citadel/glamour` immediately above `Game citadel/addons` (or
//! `Game citadel` if `addons` is absent) while preserving Valve's `PGIVersion` token and all
//! unrelated lines/comments verbatim.

use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::{Error, Result};

const GLAMOUR_SEARCH_ENTRY: &str = "citadel/glamour";
const LEGACY_SYNCLOCK_SEARCH_ENTRY: &str = "citadel/synclock";
static GAMEINFO_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchOutcome {
    AlreadyInstalled,
    Installed { backup_path: Option<PathBuf> },
}

pub fn install_glamour_search_path(
    citadel_dir: impl AsRef<Path>,
    backup_date: &str,
) -> Result<PatchOutcome> {
    let citadel_dir = citadel_dir.as_ref();
    let gi_path = citadel_dir.join("gameinfo.gi");
    let raw = std::fs::read_to_string(&gi_path)?;

    let parsed = parse_search_paths(&raw);
    let legacy_to_remove = parsed.removable_legacy_synclock_lines();

    // Verify anchor exists BEFORE creating any backup file.
    let anchor_line_idx = parsed.first_anchor_line().ok_or_else(|| {
        Error::GameInfo(
            "could not find 'Game citadel/addons' or 'Game citadel' inside SearchPaths in gameinfo.gi"
                .into(),
        )
    })?;

    let glamour_lines = parsed.glamour_entry_lines();
    let already_properly_placed = glamour_lines.len() == 1
        && glamour_lines[0] < anchor_line_idx
        && legacy_to_remove.is_empty();
    if already_properly_placed {
        return Ok(PatchOutcome::AlreadyInstalled);
    }

    let backup_path = citadel_dir.join(format!("gameinfo.gi.bak-{backup_date}"));
    let need_backup = if !backup_path.exists() {
        true
    } else if let Ok(existing_bak) = std::fs::read_to_string(&backup_path) {
        !is_structurally_valid_gameinfo(&existing_bak)
            || (!parsed.has_glamour_line()
                && extract_pgi_version(&existing_bak) != extract_pgi_version(&raw))
    } else {
        true
    };
    let created_backup = if need_backup {
        atomic_write_synced(citadel_dir, &backup_path, raw.as_bytes())?;
        Some(backup_path)
    } else {
        None
    };

    // Preserve each original line's exact ending (CRLF or LF); use anchor line's ending for insertion.
    let raw_lines: Vec<&str> = split_lines_preserving_endings(&raw);
    let anchor_raw = raw_lines[anchor_line_idx];
    let anchor_ending = if anchor_raw.ends_with("\r\n") {
        "\r\n"
    } else if anchor_raw.ends_with('\n') {
        "\n"
    } else if raw.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let indent = leading_whitespace(anchor_raw);
    let inserted_line = if indent.is_empty() {
        format!("\t\t\tGame\t\t\t\tcitadel/glamour{anchor_ending}")
    } else {
        format!("{indent}Game\t\t\t\tcitadel/glamour{anchor_ending}")
    };

    // If `citadel/glamour` was misplaced below `addons` or duplicated, remove the misplaced/duplicate
    // removable lines and re-insert strictly above `anchor_line_idx`.
    let mut to_skip = legacy_to_remove;
    let mut need_insert = !parsed.has_glamour_line();
    if !already_properly_placed && parsed.has_glamour_line() {
        let removable = parsed.removable_only_glamour_lines();
        if !removable.is_empty() {
            to_skip.extend(removable);
            need_insert = true;
        }
    }

    let mut updated = String::with_capacity(raw.len() + inserted_line.len());
    for (idx, line) in raw_lines.iter().enumerate() {
        if to_skip.contains(&idx) {
            continue;
        }
        if need_insert && idx == anchor_line_idx {
            updated.push_str(&inserted_line);
        }
        updated.push_str(line);
    }

    atomic_write_synced(citadel_dir, &gi_path, updated.as_bytes())?;

    Ok(PatchOutcome::Installed {
        backup_path: created_backup,
    })
}

pub fn remove_glamour_search_path(citadel_dir: impl AsRef<Path>) -> Result<bool> {
    let citadel_dir = citadel_dir.as_ref();
    let gi_path = citadel_dir.join("gameinfo.gi");
    let raw = std::fs::read_to_string(&gi_path)?;

    let parsed = parse_search_paths(&raw);
    let to_remove: HashSet<usize> = parsed.removable_glamour_lines();
    if to_remove.is_empty() {
        return Ok(false);
    }

    let raw_lines = split_lines_preserving_endings(&raw);
    let mut updated = String::with_capacity(raw.len());
    for (idx, line) in raw_lines.iter().enumerate() {
        if !to_remove.contains(&idx) {
            updated.push_str(line);
        }
    }

    atomic_write_synced(citadel_dir, &gi_path, updated.as_bytes())?;
    Ok(true)
}

/// Recovers `gameinfo.gi` from the newest valid `gameinfo.gi.bak-*` backup when `gameinfo.gi`
/// is missing, empty, or truncated (lacking a valid `SearchPaths` section).
///
/// Returns `Ok(true)` if recovery occurred, or `Ok(false)` if `gameinfo.gi` is already valid
/// or no valid backup exists.
pub fn recover_gameinfo_from_backup(citadel_dir: impl AsRef<Path>) -> Result<bool> {
    let citadel_dir = citadel_dir.as_ref();
    let gi_path = citadel_dir.join("gameinfo.gi");

    if let Ok(current) = std::fs::read_to_string(&gi_path)
        && is_structurally_valid_gameinfo(&current)
    {
        return Ok(false);
    }

    let mut candidates: Vec<(String, SystemTime, PathBuf, String)> = Vec::new();
    let entries = match std::fs::read_dir(citadel_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("gameinfo.gi.bak-") {
            continue;
        }
        let path = entry.path();
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !is_structurally_valid_gameinfo(&content) {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        candidates.push((name_str.to_string(), mtime, path, content));
    }

    // Prefer strict `YYYY-MM-DD` dated Glamour backups over arbitrary user suffixes (e.g.
    // `gameinfo.gi.bak-original`), then newest date descending, then modification time descending.
    candidates.sort_by(|a, b| {
        let a_dated = is_dated_backup_name(&a.0);
        let b_dated = is_dated_backup_name(&b.0);
        b_dated
            .cmp(&a_dated)
            .then_with(|| {
                if a_dated && b_dated {
                    b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1))
                } else {
                    b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0))
                }
            })
    });

    let Some((_, _, _, backup_content)) = candidates.into_iter().next() else {
        return Ok(false);
    };

    atomic_write_synced(citadel_dir, &gi_path, backup_content.as_bytes())?;
    Ok(true)
}

fn atomic_write_synced(citadel_dir: &Path, target_path: &Path, bytes: &[u8]) -> Result<()> {
    let pid = std::process::id();
    let seq = GAMEINFO_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = citadel_dir.join(format!("gameinfo.gi.glamour-tmp.{pid}.{seq}"));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    #[cfg(windows)]
    {
        if let Ok(meta) = std::fs::metadata(target_path) {
            let mut perms = meta.permissions();
            if perms.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(target_path, perms);
            }
        }
    }

    let mut last_err = None;
    for attempt in 0..5 {
        match std::fs::rename(&tmp_path, target_path) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(e) => {
                let retryable = cfg!(windows)
                    && matches!(e.raw_os_error(), Some(32 | 5))
                    && attempt < 4;
                if retryable {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    last_err = Some(e);
                    continue;
                }
                last_err = Some(e);
                break;
            }
        }
    }
    if let Some(e) = last_err {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    #[cfg(unix)]
    if let Ok(dir) = File::open(citadel_dir) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn split_lines_preserving_endings(raw: &str) -> Vec<&str> {
    if raw.is_empty() {
        Vec::new()
    } else {
        raw.split_inclusive('\n').collect()
    }
}

fn is_dated_backup_name(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix("gameinfo.gi.bak-") else {
        return false;
    };
    let b = suffix.as_bytes();
    b.len() == 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn extract_pgi_version(raw: &str) -> Option<String> {
    let mut in_block_comment = false;
    for line in raw.lines() {
        let tokens = lex_kv_line(line, &mut in_block_comment);
        if tokens.len() >= 2
            && let (KvToken::Word(k), KvToken::Word(v)) = (&tokens[0], &tokens[1])
            && k.eq_ignore_ascii_case("PGIVersion")
        {
            return Some(v.clone());
        }
    }
    None
}

fn leading_whitespace(line: &str) -> &str {
    let end = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    &line[..end]
}

fn is_structurally_valid_gameinfo(raw: &str) -> bool {
    if raw.trim().is_empty() {
        return false;
    }
    let parsed = parse_search_paths(raw);
    parsed.braces_balanced && parsed.has_search_paths_entries()
}

#[derive(Debug, Clone)]
enum KvToken {
    OpenBrace,
    CloseBrace,
    Word(String),
}

#[derive(Debug, Clone)]
struct SearchPathEntry {
    line_idx: usize,
    in_filesystem: bool,
    has_braces_on_line: bool,
    key: String,
    value: String,
}

struct ParsedGameInfo {
    entries: Vec<SearchPathEntry>,
    has_filesystem_section: bool,
    braces_balanced: bool,
}

impl ParsedGameInfo {
    fn scoped_entries(&self) -> impl Iterator<Item = &SearchPathEntry> {
        let require_fs = self.has_filesystem_section;
        self.entries
            .iter()
            .filter(move |e| !require_fs || e.in_filesystem)
    }

    fn has_search_paths_entries(&self) -> bool {
        self.scoped_entries().next().is_some()
    }

    fn has_glamour_line(&self) -> bool {
        self.scoped_entries()
            .any(|e| is_glamour_kv(&e.key, &e.value))
    }

    fn glamour_entry_lines(&self) -> Vec<usize> {
        self.scoped_entries()
            .filter(|e| is_glamour_kv(&e.key, &e.value))
            .map(|e| e.line_idx)
            .collect()
    }

    fn first_anchor_line(&self) -> Option<usize> {
        self.scoped_entries()
            .find(|e| !e.has_braces_on_line && is_anchor_kv(&e.key, &e.value))
            .map(|e| e.line_idx)
    }

    fn removable_only_glamour_lines(&self) -> HashSet<usize> {
        self.scoped_entries()
            .filter(|e| !e.has_braces_on_line && is_glamour_kv(&e.key, &e.value))
            .map(|e| e.line_idx)
            .collect()
    }

    fn removable_legacy_synclock_lines(&self) -> HashSet<usize> {
        self.scoped_entries()
            .filter(|e| !e.has_braces_on_line && is_legacy_synclock_kv(&e.key, &e.value))
            .map(|e| e.line_idx)
            .collect()
    }

    fn removable_glamour_lines(&self) -> HashSet<usize> {
        self.scoped_entries()
            .filter(|e| {
                !e.has_braces_on_line
                    && (is_glamour_kv(&e.key, &e.value) || is_legacy_synclock_kv(&e.key, &e.value))
            })
            .map(|e| e.line_idx)
            .collect()
    }
}

fn parse_search_paths(raw: &str) -> ParsedGameInfo {
    let mut section_stack: Vec<String> = Vec::new();
    let mut pending_section: Option<String> = None;
    let mut in_block_comment = false;
    let mut has_filesystem_section = false;
    let mut unmatched_close = false;
    let mut entries: Vec<SearchPathEntry> = Vec::new();

    for (line_idx, raw_line) in raw.lines().enumerate() {
        let line = if line_idx == 0 {
            raw_line.strip_prefix('\u{FEFF}').unwrap_or(raw_line)
        } else {
            raw_line
        };
        let tokens = lex_kv_line(line, &mut in_block_comment);
        if tokens.is_empty() {
            continue;
        }
        let has_braces_on_line = tokens
            .iter()
            .any(|t| matches!(t, KvToken::OpenBrace | KvToken::CloseBrace));

        let mut line_words: Vec<String> = Vec::new();
        for tok in tokens {
            match tok {
                KvToken::Word(w) => {
                    line_words.push(w);
                }
                KvToken::OpenBrace => {
                    let sec_name = if line_words.len() == 2 && is_kv_conditional(&line_words[1]) {
                        let w = line_words.remove(0);
                        line_words.clear();
                        w.to_ascii_lowercase()
                    } else if let Some(w) = line_words.pop() {
                        line_words.clear();
                        w.to_ascii_lowercase()
                    } else {
                        pending_section.take().unwrap_or_default()
                    };
                    if sec_name == "filesystem" {
                        has_filesystem_section = true;
                    }
                    section_stack.push(sec_name);
                }
                KvToken::CloseBrace => {
                    if line_words.len() >= 2 {
                        maybe_record_search_entry(
                            &section_stack,
                            line_idx,
                            has_braces_on_line,
                            &line_words[0],
                            &line_words[1],
                            &mut entries,
                        );
                    }
                    line_words.clear();
                    pending_section = None;
                    if section_stack.pop().is_none() {
                        unmatched_close = true;
                    }
                }
            }
        }

        if line_words.len() == 1
            || (line_words.len() == 2 && is_kv_conditional(&line_words[1]))
        {
            pending_section = Some(line_words[0].to_ascii_lowercase());
        } else if line_words.len() >= 2 {
            pending_section = None;
            maybe_record_search_entry(
                &section_stack,
                line_idx,
                has_braces_on_line,
                &line_words[0],
                &line_words[1],
                &mut entries,
            );
        }
    }

    let braces_balanced = !unmatched_close && section_stack.is_empty() && !in_block_comment;
    ParsedGameInfo {
        entries,
        has_filesystem_section,
        braces_balanced,
    }
}

fn maybe_record_search_entry(
    section_stack: &[String],
    line_idx: usize,
    has_braces_on_line: bool,
    key: &str,
    val: &str,
    entries: &mut Vec<SearchPathEntry>,
) {
    let n = section_stack.len();
    if n == 0 || section_stack[n - 1] != "searchpaths" {
        return;
    }
    let in_filesystem = n >= 2 && section_stack[n - 2] == "filesystem";
    let in_top_gameinfo = n == 1 || (n == 2 && section_stack[0] == "gameinfo");
    if in_filesystem || in_top_gameinfo {
        entries.push(SearchPathEntry {
            line_idx,
            in_filesystem,
            has_braces_on_line,
            key: key.to_string(),
            value: val.to_string(),
        });
    }
}

fn lex_kv_line(line: &str, in_block_comment: &mut bool) -> Vec<KvToken> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < len {
        if *in_block_comment {
            if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            break;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            *in_block_comment = true;
            i += 2;
            continue;
        }
        if b == b'{' {
            tokens.push(KvToken::OpenBrace);
            i += 1;
            continue;
        }
        if b == b'}' {
            tokens.push(KvToken::CloseBrace);
            i += 1;
            continue;
        }
        if b == b'"' {
            i += 1;
            let mut s = String::new();
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    if bytes[i + 1] == b'"' {
                        s.push('"');
                        i += 2;
                        continue;
                    }
                    if bytes[i + 1] == b'\\' {
                        s.push('\\');
                        i += 2;
                        continue;
                    }
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                let ch = line[i..].chars().next().unwrap();
                s.push(ch);
                i += ch.len_utf8();
            }
            tokens.push(KvToken::Word(s));
            continue;
        }

        let start = i;
        while i < len {
            let c = bytes[i];
            if c.is_ascii_whitespace() || c == b'{' || c == b'}' || c == b'"' {
                break;
            }
            if c == b'/' && i + 1 < len && (bytes[i + 1] == b'/' || bytes[i + 1] == b'*') {
                break;
            }
            i += 1;
        }
        tokens.push(KvToken::Word(line[start..i].to_string()));
    }

    tokens
}

fn is_kv_conditional(word: &str) -> bool {
    word.starts_with('[') && word.ends_with(']') && word.len() >= 3
}

fn is_game_search_key(key: &str) -> bool {
    key.split('+')
        .any(|part| part.trim().eq_ignore_ascii_case("Game"))
}

fn normalize_kv_path(val: &str) -> String {
    let mut out = String::with_capacity(val.len());
    let mut prev_slash = false;
    for ch in val.trim().chars() {
        let c = if ch == '\\' {
            '/'
        } else {
            ch.to_ascii_lowercase()
        };
        if c == '/' {
            if !prev_slash {
                out.push('/');
                prev_slash = true;
            }
        } else {
            out.push(c);
            prev_slash = false;
        }
    }
    while out.ends_with('/') {
        out.pop();
    }
    out
}

fn is_glamour_kv(key: &str, val: &str) -> bool {
    is_game_search_key(key) && normalize_kv_path(val) == GLAMOUR_SEARCH_ENTRY
}

fn is_legacy_synclock_kv(key: &str, val: &str) -> bool {
    is_game_search_key(key) && normalize_kv_path(val) == LEGACY_SYNCLOCK_SEARCH_ENTRY
}

fn is_anchor_kv(key: &str, val: &str) -> bool {
    if !is_game_search_key(key) {
        return false;
    }
    let norm = normalize_kv_path(val);
    norm == "citadel/addons" || norm == "citadel"
}
