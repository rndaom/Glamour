//! Match lifecycle hooks, multiplayer peer evaluation, LRU blob cache, and peer VPK validation/mounting.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use glamour_safety::validator::{sanitize_display_text, validate_hero_files};
use glamour_vfs::layout::{HeroActiveState, VirtualVpkBank};
use glamour_vrf::remap::{NUM_MODEL_ROTATING_GENS, remap_hero_mod};
use glamour_vrf::vpk::{MAX_UNTRUSTED_VPK_BYTES, VpkArchive};

use crate::Result;
use crate::config::{HeroModDescriptor, PeerStateWire, RosterPlayerReport};
use crate::identity::{sha256_hex, short_prefix};

use super::{ActivePeerRecord, MutableState, GlamourEngine, advance_sound_gen, normalize_hero_slug};

const MAX_SPECULATIVE_PRE_ROSTER_MODS: usize = 6;
static PEER_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// RAII guard guaranteeing an armed `HeroSyncGate` is always released even if validation,
/// Audio CDR, or VPK mounting exits early via `?`.
struct HeroSyncGateGuard<'a> {
    bank: &'a VirtualVpkBank,
    hero_slug: &'a str,
    armed: bool,
}

impl<'a> HeroSyncGateGuard<'a> {
    fn new(bank: &'a VirtualVpkBank, hero_slug: &'a str) -> Self {
        Self {
            bank,
            hero_slug,
            armed: true,
        }
    }

    fn complete(mut self) -> bool {
        self.armed = false;
        self.bank.complete_hero_sync(self.hero_slug)
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for HeroSyncGateGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.bank.complete_hero_sync(self.hero_slug);
        }
    }
}

fn is_terminal_or_inflight_peer_status(status: &str) -> bool {
    matches!(
        status,
        "Loaded"
            | "Downloading"
            | "Verifying"
            | "Vanilla fallback"
            | "Blocked: Safety"
            | "Blocked: Corrupt VPK"
            | "Blocked: Hash Mismatch"
            | "Blocked: Oversized"
            | "Blocked: Unsafe URL"
            | "Blocked: Unsafe Archive"
    )
}

impl GlamourEngine {
    pub(super) fn apply_peer_override(
        &self,
        peer_id: &str,
        hidden: Option<bool>,
        muted: Option<bool>,
        trusted: Option<bool>,
    ) -> Result<Vec<(String, HeroModDescriptor)>> {
        let mut affected_heroes = Vec::new();
        let mut to_fetch = Vec::new();
        let audio_only_change = hidden.is_none() && trusted.is_none() && muted.is_some();
        let (bumped_sound, new_sound_gen) = {
            let mut st = self.state.write().unwrap();
            if let Some(h) = hidden {
                if h {
                    st.settings.hidden_peers.insert(peer_id.to_string());
                } else {
                    st.settings.hidden_peers.remove(peer_id);
                }
            }
            if let Some(m) = muted {
                if m {
                    st.settings.muted_peers.insert(peer_id.to_string());
                } else {
                    st.settings.muted_peers.remove(peer_id);
                }
            }
            if let Some(t) = trusted {
                if t {
                    st.settings.trusted_peers.insert(peer_id.to_string());
                } else {
                    st.settings.trusted_peers.remove(peer_id);
                }
            }
            let _ = st.settings.save(&self.config_path);

            let bumped = if muted.is_some() {
                advance_sound_gen(&mut st);
                true
            } else {
                false
            };
            let is_hidden = st.settings.hidden_peers.contains(peer_id);
            let is_trusted_peer = st.settings.trusted_peers.contains(peer_id);
            let allow_strangers = st.settings.allow_stranger_uploads;
            let hide_nsfw = st.settings.hide_nsfw;
            let streamer_sfw = st.settings.streamer_sfw_only;
            let quarantined = st.settings.quarantined_hashes.clone();
            let prefer_local_map = st.settings.per_hero_prefer_local.clone();

            for (slug, peer) in &mut st.peers_by_hero {
                if peer.peer_id == peer_id {
                    let allowed_src =
                        peer.descriptor.source == "gamebanana" || allow_strangers || is_trusted_peer;
                    let blocked_other = quarantined.contains(&peer.descriptor.slice_sha256)
                        || *prefer_local_map.get(slug).unwrap_or(&false)
                        || (streamer_sfw && !peer.descriptor.verified_sfw)
                        || (hide_nsfw && peer.descriptor.nsfw);
                    if is_hidden {
                        peer.status = "Hidden".into();
                    } else if !allowed_src {
                        peer.status = "Blocked: Unverified Upload".into();
                    } else if !blocked_other {
                        if peer.verified
                            && peer.cached_vpk_path.as_ref().is_some_and(|p| p.exists())
                        {
                            peer.status = "Loaded".into();
                        } else if trusted == Some(true)
                            || (hidden == Some(false)
                                && !is_terminal_or_inflight_peer_status(&peer.status))
                        {
                            peer.status = "Downloading".into();
                            to_fetch.push((slug.clone(), peer.descriptor.clone()));
                        }
                    }
                    affected_heroes.push(slug.clone());
                }
            }
            (bumped, st.sound_gen)
        };

        // Re-apply affected hero slots immediately; when muting rotated `sound_gen`, also refresh
        // audio slots on all other heroes so muting one peer never silences local/other audio.
        let affected_set: HashSet<&str> = affected_heroes.iter().map(String::as_str).collect();
        for slug in &affected_heroes {
            if audio_only_change {
                let _ = self.reapply_hero_audio_only(slug, new_sound_gen);
            } else {
                let _ = self.reapply_hero_effective_state(slug, new_sound_gen);
            }
        }
        if bumped_sound {
            for slug in self.catalog.heroes.keys() {
                if !affected_set.contains(slug.as_str()) {
                    let _ = self.reapply_hero_audio_only(slug, new_sound_gen);
                }
            }
        }
        self.update_crash_sentinel();
        Ok(to_fetch)
    }

    pub(super) fn apply_roster_report(
        &self,
        local_hero_slug: Option<String>,
        players: Vec<RosterPlayerReport>,
    ) -> Vec<(String, HeroModDescriptor)> {
        let mut confirmed_to_broadcast: Option<String> = None;
        let mut reapply_stale: Vec<String> = Vec::new();
        let mut to_fetch: Vec<(String, HeroModDescriptor)> = Vec::new();
        let sound_gen;
        {
            let mut st = self.state.write().unwrap();
            sound_gen = st.sound_gen;
            let mut roster_changed = false;

            if let Some(lh) = local_hero_slug {
                let normalized = normalize_hero_slug(&lh);
                if !normalized.is_empty()
                    && st.local_hero_slug.as_deref() != Some(normalized.as_str())
                {
                    st.local_hero_slug = Some(normalized.clone());
                    confirmed_to_broadcast = Some(normalized);
                    roster_changed = true;
                }
            }
            if !players.is_empty() {
                let mut next_roster: HashMap<String, String> = HashMap::with_capacity(players.len());
                for p in players {
                    let slug = normalize_hero_slug(&p.hero_slug);
                    if slug.is_empty() {
                        continue;
                    }
                    let safe_name = sanitize_display_text(&p.player_name, 48);
                    // Preserve `"Player <id>"` fallback instead of replacing with empty/"Unnamed".
                    if safe_name.trim().is_empty() || safe_name.eq_ignore_ascii_case("unnamed") {
                        next_roster.insert(slug, String::new());
                    } else {
                        next_roster.insert(slug, safe_name);
                    }
                }
                if st.roster_names_by_hero != next_roster {
                    st.roster_names_by_hero = next_roster;
                    roster_changed = true;
                }
                let st_mut = &mut *st;
                for (slug, name) in &st_mut.roster_names_by_hero {
                    if !name.is_empty()
                        && let Some(peer) = st_mut.peers_by_hero.get_mut(slug)
                    {
                        peer.player_name = name.clone();
                    }
                }
            }

            // Prune speculative peer slots that collide with our local hero or are absent from
            // the confirmed match roster, then re-evaluate any Waiting peers from `last_room_peers`.
            if st.in_match {
                let stale_slugs: Vec<String> = st
                    .peers_by_hero
                    .iter()
                    .filter(|(slug, rec)| {
                        let is_local = st.local_hero_slug.as_deref() == Some(slug.as_str());
                        let peer_confirmed_here = st
                            .peer_confirmed_heroes
                            .get(&rec.peer_id)
                            .map(String::as_str)
                            == Some(slug.as_str());
                        let outside_roster = !st.roster_names_by_hero.is_empty()
                            && !peer_confirmed_here
                            && !st.roster_names_by_hero.contains_key(*slug);
                        is_local || outside_roster
                    })
                    .map(|(slug, _)| slug.clone())
                    .collect();
                for stale in stale_slugs {
                    st.peers_by_hero.remove(&stale);
                    self.bank.complete_hero_sync(&stale);
                    reapply_stale.push(stale);
                }

                if roster_changed && !st.last_room_peers.is_empty() {
                    let deadline = Instant::now()
                        + Duration::from_millis(st.settings.max_download_wait_ms);
                    let fetched =
                        self.evaluate_room_peers_locked(&mut st, deadline, &mut reapply_stale);
                    for (slug, _peer_id, desc) in fetched {
                        to_fetch.push((slug, desc));
                    }
                }
            }
        }
        if !reapply_stale.is_empty() {
            let unique_stale: HashSet<String> = reapply_stale.into_iter().collect();
            for stale in unique_stale {
                let _ = self.reapply_hero_effective_state(&stale, sound_gen);
            }
            self.update_crash_sentinel();
        }
        if let Some(slug) = confirmed_to_broadcast {
            let _ = self.hero_confirmed_tx.send(slug);
        }
        to_fetch
    }

    /// Called when `console.log` prints `Lobby <lid> for Match <mid> created`.
    pub fn on_match_found(&self, match_id: String) -> Duration {
        self.bank.clear_all_sync_gates();
        self.clear_crash_sentinel();
        let wait_ms = {
            let mut st = self.state.write().unwrap();
            st.match_epoch = st.match_epoch.wrapping_add(1);
            // Bump `model_gen` for any previously mounted peer heroes so back-to-back matches
            // never reuse a stale slot generation or leak Match 1 peer 3D skins into Match 2.
            let prev_peer_heroes: Vec<String> = st.peers_by_hero.keys().cloned().collect();
            for slug in prev_peer_heroes {
                let g = st.model_gen.entry(slug).or_insert(0);
                *g = (*g + 1) % NUM_MODEL_ROTATING_GENS;
            }
            st.in_match = true;
            st.in_hideout_during_match = false;
            st.is_local_server = false;
            st.pending_skin_reload = false;
            st.match_id = Some(match_id);
            st.local_hero_slug = None;
            st.peers_by_hero.clear();
            st.roster_names_by_hero.clear();
            st.peer_confirmed_heroes.clear();
            st.last_room_peers.clear();
            // Rotate sound generation once per match so every hero starts on fresh uncached audio
            // slots (except Windows direct-materialized mode, which remains pinned to r0).
            advance_sound_gen(&mut st);
            st.settings.max_download_wait_ms
        };
        // Reset ALL heroes cleanly to local/vanilla (both 3D models and audio on the new sound_gen)
        // BEFORE broadcasting so Match 1 peer skins can never leak into Match 2.
        self.reapply_all_local_loadouts();
        self.broadcast_snapshot();
        Duration::from_millis(wait_ms)
    }

    /// Called when `console.log` reports a map load (`Loading map "..."` or `[Client] Map: "..."`).
    pub fn on_map_loading(&self, map_name: &str) {
        {
            let mut st = self.state.write().unwrap();
            st.current_map = Some(map_name.to_string());
            if map_name != "dl_hideout" {
                st.in_hideout_during_match = false;
            }
            st.pending_skin_reload = false;
        }
        self.broadcast_snapshot();
    }

    /// Called when `console.log` reports returning to `dl_hideout`.
    ///
    /// When a match is still active (no `Lobby ... destroyed` yet — e.g. the player clicked
    /// "Disconnect & Reload Skins" to rejoin with late peer skins), keeps `in_match`,
    /// `peers_by_hero`, and mounted `VirtualVpkBank` peer skins intact for instant Rejoin!
    pub fn on_returned_to_hideout(&self) {
        {
            let mut st = self.state.write().unwrap();
            st.current_map = Some("dl_hideout".to_string());
            st.pending_skin_reload = false;
            if st.in_match {
                st.in_hideout_during_match = true;
            }
        }
        self.broadcast_snapshot();
    }

    /// Called when `console.log` reports a local listen server spawn (`Spawn Server: <map>`).
    pub fn on_local_server_spawned(&self, map_name: &str) {
        {
            let mut st = self.state.write().unwrap();
            st.current_map = Some(map_name.to_string());
            st.is_local_server = !st.in_match;
            st.pending_skin_reload = false;
        }
        self.broadcast_snapshot();
    }

    /// Called when `console.log` reports connecting to a local (`127.0.0.1`) or remote (`=[A:1:...]`) server.
    pub fn on_server_connected(&self, is_local: bool) {
        {
            let mut st = self.state.write().unwrap();
            st.is_local_server = is_local && !st.in_match;
            if !is_local && st.in_match {
                st.in_hideout_during_match = false;
            }
        }
        self.broadcast_snapshot();
    }

    /// Called when match ends (`Lobby ... destroyed`) or user leaves a match for a solo sandbox.
    pub fn on_match_ended(&self) {
        self.bank.clear_all_sync_gates();
        self.clear_crash_sentinel();
        {
            let mut st = self.state.write().unwrap();
            st.match_epoch = st.match_epoch.wrapping_add(1);
            st.in_match = false;
            st.in_hideout_during_match = false;
            st.pending_skin_reload = false;
            st.match_id = None;
            st.local_hero_slug = None;
            st.roster_names_by_hero.clear();
            st.peer_confirmed_heroes.clear();
            st.last_room_peers.clear();
            st.peers_by_hero.clear();
        }
        self.reapply_all_local_loadouts();
        self.broadcast_snapshot();
    }

    /// Removes the active-peer crash sentinel breadcrumb on clean match end or shutdown.
    pub fn clear_crash_sentinel(&self) {
        let _ = std::fs::remove_file(self.cache_dir.join("active_peers.json"));
    }

    pub(super) fn update_crash_sentinel(&self) {
        let active_hashes: Vec<String> = {
            let st = self.state.read().unwrap();
            let unique: BTreeSet<String> = st
                .peers_by_hero
                .values()
                .filter(|p| p.mounted_in_bank)
                .map(|p| p.descriptor.slice_sha256.clone())
                .collect();
            unique.into_iter().collect()
        };
        let path = self.cache_dir.join("active_peers.json");
        if active_hashes.is_empty() {
            let _ = std::fs::remove_file(&path);
        } else if let Ok(json) = serde_json::to_string(&active_hashes) {
            let seq = PEER_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = path.with_file_name(format!(
                "active_peers.json.tmp.{}.{seq}",
                std::process::id()
            ));
            let write_res = (|| -> std::io::Result<()> {
                let mut f = File::create(&tmp)?;
                f.write_all(json.as_bytes())?;
                f.sync_all()?;
                Ok(())
            })();
            if write_res.is_ok() {
                if std::fs::rename(&tmp, &path).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }

    /// Evaluates incoming `room_state` peers against trust/NSFW/streamer/prefer-local settings,
    /// returning the list of `(hero_slug, peer_id, HeroModDescriptor)` downloads needed immediately
    /// and registering bounded sync gates on `VirtualVpkBank` for each downloading hero.
    pub fn process_room_state(
        &self,
        peers: &[PeerStateWire],
        deadline: Instant,
    ) -> Vec<(String, String, HeroModDescriptor)> {
        let mut reapply_stale = Vec::new();
        let (to_fetch, sound_gen) = {
            let mut st = self.state.write().unwrap();
            st.last_room_peers = peers.to_vec();
            let sg = st.sound_gen;
            if !st.settings.enabled {
                return Vec::new();
            }
            let fetched = self.evaluate_room_peers_locked(&mut st, deadline, &mut reapply_stale);
            (fetched, sg)
        };
        if !reapply_stale.is_empty() {
            let unique: HashSet<String> = reapply_stale.into_iter().collect();
            for stale in unique {
                let _ = self.reapply_hero_effective_state(&stale, sound_gen);
            }
            self.update_crash_sentinel();
        }
        self.broadcast_snapshot();
        to_fetch
    }

    pub(super) fn evaluate_room_peers_locked(
        &self,
        st: &mut MutableState,
        deadline: Instant,
        reapply_stale: &mut Vec<String>,
    ) -> Vec<(String, String, HeroModDescriptor)> {
        let mut to_fetch = Vec::new();
        let room_peers = st.last_room_peers.clone();

        // 1. Prune peers that left or disconnected from the match room.
        let connected_ids: HashSet<&str> = room_peers
            .iter()
            .filter(|p| p.device_id != self.identity.device_id)
            .map(|p| p.device_id.as_str())
            .collect();
        st.peer_confirmed_heroes
            .retain(|peer_id, _| connected_ids.contains(peer_id.as_str()));
        let departed_slugs: Vec<String> = st
            .peers_by_hero
            .iter()
            .filter(|(_, rec)| !connected_ids.contains(rec.peer_id.as_str()))
            .map(|(slug, _)| slug.clone())
            .collect();
        for slug in departed_slugs {
            st.peers_by_hero.remove(&slug);
            self.bank.complete_hero_sync(&slug);
            reapply_stale.push(slug);
        }

        // 2. Partition remote peers so confirmed peers are ALWAYS evaluated before speculative
        //    peers, preventing unconfirmed peers from overwriting confirmed hero slots (AGT-M1).
        let mut ordered_peers: Vec<&PeerStateWire> = room_peers
            .iter()
            .filter(|p| p.device_id != self.identity.device_id)
            .collect();
        ordered_peers.sort_by_key(|p| usize::from(p.confirmed_hero.is_none()));

        let mut claimed_confirmed: HashSet<String> = HashSet::new();
        let mut claimed_speculative: HashSet<String> = HashSet::new();

        for peer in ordered_peers {
            let is_confirmed = peer.confirmed_hero.is_some();
            if let Some(ref confirmed) = peer.confirmed_hero {
                st.peer_confirmed_heroes
                    .insert(peer.device_id.clone(), confirmed.clone());
                // Drop any earlier speculative hero slots from this peer now that their hero is confirmed.
                let stale_slugs: Vec<String> = st
                    .peers_by_hero
                    .iter()
                    .filter(|(s, rec)| {
                        rec.peer_id == peer.device_id && s.as_str() != confirmed.as_str()
                    })
                    .map(|(s, _)| s.clone())
                    .collect();
                for stale in stale_slugs {
                    st.peers_by_hero.remove(&stale);
                    self.bank.complete_hero_sync(&stale);
                    reapply_stale.push(stale);
                }
            } else {
                st.peer_confirmed_heroes.remove(&peer.device_id);
            }

            let target_heroes: Vec<&String> = if let Some(ref confirmed) = peer.confirmed_hero {
                vec![confirmed]
            } else if !st.roster_names_by_hero.is_empty() {
                peer.mods
                    .keys()
                    .filter(|slug| st.roster_names_by_hero.contains_key(*slug))
                    .collect()
            } else if peer.mods.len() <= MAX_SPECULATIVE_PRE_ROSTER_MODS {
                peer.mods.keys().collect()
            } else {
                // Avoid blasting 18-44 speculative downloads/sync gates before hero confirmation
                // or HUD roster arrival; peer still renders as a single "Waiting" card in UI.
                Vec::new()
            };

            // Prune any previous slot for this peer that is no longer targeted or no longer modded.
            let target_set: HashSet<&str> = target_heroes
                .iter()
                .filter(|s| peer.mods.contains_key(**s))
                .map(|s| s.as_str())
                .collect();
            let removed_slots: Vec<String> = st
                .peers_by_hero
                .iter()
                .filter(|(s, rec)| {
                    rec.peer_id == peer.device_id && !target_set.contains(s.as_str())
                })
                .map(|(s, _)| s.clone())
                .collect();
            for stale in removed_slots {
                st.peers_by_hero.remove(&stale);
                self.bank.complete_hero_sync(&stale);
                reapply_stale.push(stale);
            }

            for slug in target_heroes {
                if !is_confirmed
                    && (claimed_confirmed.contains(slug) || claimed_speculative.contains(slug))
                {
                    continue;
                }
                let Some(desc) = peer.mods.get(slug) else {
                    continue;
                };
                if st.local_hero_slug.as_deref() == Some(slug.as_str()) {
                    continue;
                }
                if is_confirmed {
                    claimed_confirmed.insert(slug.clone());
                } else {
                    claimed_speculative.insert(slug.clone());
                }

                let mut desc = desc.clone();
                desc.display_name = sanitize_display_text(&desc.display_name, 64);

                let player_name = st
                    .roster_names_by_hero
                    .get(slug)
                    .filter(|name| !name.trim().is_empty())
                    .cloned()
                    .unwrap_or_else(|| format!("Player {}", short_prefix(&peer.device_id, 6)));

                let is_trusted_source = desc.source == "gamebanana"
                    || st.settings.allow_stranger_uploads
                    || st.settings.trusted_peers.contains(&peer.device_id);

                let blocked_reason = if st.settings.hidden_peers.contains(&peer.device_id) {
                    Some("Hidden")
                } else if st.settings.quarantined_hashes.contains(&desc.slice_sha256) {
                    Some("Blocked: Crash Quarantine")
                } else if st.settings.prefers_local_for(slug) {
                    Some("Prefer Local")
                } else if st.settings.streamer_sfw_only && !desc.verified_sfw {
                    Some("Blocked: Streamer SFW")
                } else if st.settings.hide_nsfw && desc.nsfw {
                    Some("Blocked: NSFW")
                } else if !is_trusted_source {
                    Some("Blocked: Unverified Upload")
                } else {
                    None
                };

                if let Some(reason) = blocked_reason {
                    let prev_same = st
                        .peers_by_hero
                        .get(slug)
                        .filter(|e| {
                            e.peer_id == peer.device_id
                                && e.descriptor.slice_sha256 == desc.slice_sha256
                        })
                        .cloned();
                    let was_mounted = st
                        .peers_by_hero
                        .get(slug)
                        .is_some_and(|e| e.mounted_in_bank || e.status == "Loaded");
                    let keep_verified = reason != "Blocked: Crash Quarantine"
                        && prev_same.as_ref().is_some_and(|e| e.verified);
                    let kept_path = if keep_verified {
                        prev_same.and_then(|e| e.cached_vpk_path)
                    } else {
                        None
                    };
                    st.peers_by_hero.insert(
                        slug.clone(),
                        ActivePeerRecord {
                            peer_id: peer.device_id.clone(),
                            hero_slug: slug.clone(),
                            player_name,
                            descriptor: desc.clone(),
                            status: reason.into(),
                            missed_window: false,
                            cached_vpk_path: kept_path,
                            verified: keep_verified,
                            mounted_in_bank: false,
                        },
                    );
                    self.bank.complete_hero_sync(slug);
                    if was_mounted {
                        reapply_stale.push(slug.clone());
                    }
                    continue;
                }

                // Preserve existing in-flight, loaded, or terminal records for the exact same
                // (peer, slice_sha256) so repeated `room_state` broadcasts never trigger duplicate
                // downloads or starve `HeroSyncGate` (AGT-C2).
                if let Some(existing) = st.peers_by_hero.get_mut(slug)
                    && existing.peer_id == peer.device_id
                    && existing.descriptor.slice_sha256 == desc.slice_sha256
                {
                    if is_terminal_or_inflight_peer_status(&existing.status) {
                        existing.player_name = player_name;
                        continue;
                    }
                    if existing.verified
                        && existing.cached_vpk_path.as_ref().is_some_and(|p| p.exists())
                    {
                        existing.player_name = player_name;
                        existing.status = "Loaded".into();
                        existing.missed_window = false;
                        reapply_stale.push(slug.clone());
                        continue;
                    }
                }

                // Never populate `cached_vpk_path` or `verified` before safety + Audio CDR pass!
                let cached = self.cached_blob_path(&desc.slice_sha256);
                let already_cached = cached.exists();
                st.peers_by_hero.insert(
                    slug.clone(),
                    ActivePeerRecord {
                        peer_id: peer.device_id.clone(),
                        hero_slug: slug.clone(),
                        player_name,
                        descriptor: desc.clone(),
                        status: if already_cached {
                            "Verifying".into()
                        } else {
                            "Downloading".into()
                        },
                        missed_window: false,
                        cached_vpk_path: None,
                        verified: false,
                        mounted_in_bank: false,
                    },
                );

                self.bank.begin_hero_sync(slug, deadline);
                to_fetch.push((slug.clone(), peer.device_id.clone(), desc.clone()));
            }
        }

        to_fetch
    }

    pub fn cached_blob_path(&self, sha256: &str) -> PathBuf {
        self.cache_dir.join("blobs").join(format!("{sha256}.vpk"))
    }

    /// Refreshes a cached blob's modification timestamp on cache hit for true LRU eviction.
    pub fn touch_cached_blob(&self, path: &Path) {
        if let Ok(file) = OpenOptions::new().write(true).open(path) {
            let _ = file.set_modified(SystemTime::now());
        }
    }

    /// Validates downloaded peer VPK bytes in memory, runs `glamour-safety` + Audio CDR,
    /// persists ONLY verified bytes to `blobs/`, mounts into `VirtualVpkBank`, and releases
    /// the hero's map-load wait gate.
    pub fn apply_downloaded_peer_mod(
        &self,
        hero_slug: &str,
        expected_sha256: &str,
        raw_vpk_bytes: &[u8],
    ) -> Result<bool> {
        self.apply_downloaded_peer_mod_inner(None, None, None, hero_slug, expected_sha256, raw_vpk_bytes)
    }

    /// Epoch- and peer-guarded version used by `SyncClient` so Match 1 downloads finishing in
    /// Hideout or Match 2 can never mutate state, overwrite skins, or release Match 2 sync gates.
    pub fn apply_downloaded_peer_mod_for_epoch(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        expected_vpk_sha256: &str,
        raw_vpk_bytes: &[u8],
    ) -> Result<bool> {
        self.apply_downloaded_peer_mod_inner(
            Some(req_epoch),
            peer_id,
            descriptor_sha256,
            hero_slug,
            expected_vpk_sha256,
            raw_vpk_bytes,
        )
    }

    fn matches_epoch_and_peer(
        st: &MutableState,
        req_epoch: Option<u64>,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
    ) -> bool {
        if let Some(ep) = req_epoch
            && (!st.in_match || st.match_epoch != ep)
        {
            return false;
        }
        if let Some(expected_peer) = peer_id {
            let Some(rec) = st.peers_by_hero.get(hero_slug) else {
                return false;
            };
            if rec.peer_id != expected_peer {
                return false;
            }
            if let Some(desc_sha) = descriptor_sha256
                && !rec.descriptor.slice_sha256.eq_ignore_ascii_case(desc_sha)
            {
                return false;
            }
        } else if let Some(desc_sha) = descriptor_sha256 {
            let Some(rec) = st.peers_by_hero.get(hero_slug) else {
                return false;
            };
            if !rec.descriptor.slice_sha256.eq_ignore_ascii_case(desc_sha) {
                return false;
            }
        }
        true
    }

    fn apply_downloaded_peer_mod_inner(
        &self,
        req_epoch: Option<u64>,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        expected_sha256: &str,
        raw_vpk_bytes: &[u8],
    ) -> Result<bool> {
        // Early staleness guard BEFORE arming HeroSyncGateGuard so a stale Match 1 worker
        // cannot accidentally release Match 2's active sync gate.
        {
            let st = self.state.read().unwrap();
            if !Self::matches_epoch_and_peer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug) {
                return Ok(false);
            }
        }

        let mut gate_guard = HeroSyncGateGuard::new(&self.bank, hero_slug);

        let actual = sha256_hex(raw_vpk_bytes);
        if actual != expected_sha256 {
            self.mark_peer_status_guarded(
                req_epoch,
                peer_id,
                descriptor_sha256,
                hero_slug,
                "Blocked: Hash Mismatch",
                false,
            );
            gate_guard.disarm();
            self.bank.complete_hero_sync(hero_slug);
            self.broadcast_snapshot();
            return Ok(false);
        }

        // Parse strictly from in-memory bytes BEFORE touching `cache_dir/blobs/` (AGT-C1).
        let peer_vpk = match VpkArchive::open_untrusted_inline_from_bytes(
            raw_vpk_bytes.to_vec(),
            MAX_UNTRUSTED_VPK_BYTES,
        ) {
            Ok(v) => v,
            Err(_) => {
                let _ = std::fs::remove_file(self.cached_blob_path(expected_sha256));
                self.mark_peer_status_guarded(
                    req_epoch,
                    peer_id,
                    descriptor_sha256,
                    hero_slug,
                    "Blocked: Corrupt VPK",
                    false,
                );
                gate_guard.disarm();
                self.bank.complete_hero_sync(hero_slug);
                self.broadcast_snapshot();
                return Ok(false);
            }
        };

        let Some(hero_info) = self.catalog.get(hero_slug) else {
            return Ok(false);
        };

        let (sound_gen, next_model_gen) = {
            let st = self.state.read().unwrap();
            if !Self::matches_epoch_and_peer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug) {
                gate_guard.disarm();
                return Ok(false);
            }
            let cur_mg = *st.model_gen.get(hero_slug).unwrap_or(&0);
            (st.sound_gen, (cur_mg + 1) % NUM_MODEL_ROTATING_GENS)
        };

        // Always validate BOTH visuals AND audio present in the peer VPK (even if currently
        // muted/hidden) before caching to disk or marking `verified = true`, so unmuting or
        // unhiding later can never mount unvalidated or un-disarmed assets (AGT-C1).
        let mut check_files = BTreeMap::new();
        let mut stock_sound_lookup = BTreeMap::new();
        let visual_roots = self.visual_only_roots_for(hero_info);
        let visual_bundle = remap_hero_mod(&self.stock, &peer_vpk, &visual_roots, next_model_gen).ok();
        if let Some(ref b) = visual_bundle {
            check_files.extend(b.files.clone());
        }
        let vo_roots = self.vo_audio_roots_for(hero_info);
        let vo_bundle = if vo_roots.vo_soundevents_c.is_some()
            || vo_roots.hero_soundevents_c.is_some()
        {
            remap_hero_mod(&self.stock, &peer_vpk, &vo_roots, sound_gen).ok()
        } else {
            None
        };
        if let Some(ref b) = vo_bundle {
            check_files.extend(b.files.clone());
        }
        let audio_overrides = if let Some(plan) = self.sound_plans.get(hero_slug)
            && let Ok((files, _)) = plan.materialize_mod_overrides(sound_gen, &peer_vpk)
        {
            for (stock_logical, stem) in &plan.stock_to_slot_stem {
                let slot_p = format!("sounds/glamour/{hero_slug}/r{sound_gen}/{stem}_c");
                if files.contains_key(&slot_p) {
                    stock_sound_lookup.insert(slot_p, format!("{stock_logical}_c"));
                }
            }
            check_files.extend(files.clone());
            Some(files)
        } else {
            None
        };

        let stock_model = hero_info
            .roots
            .model_vmdl_c
            .as_deref()
            .and_then(|p| self.stock.read_entry(p).ok());
        let report = validate_hero_files(
            &self.policy,
            &check_files,
            stock_model.as_deref(),
            Some(&self.stock),
            Some(&stock_sound_lookup),
        );

        if !report.passed {
            let _ = std::fs::remove_file(self.cached_blob_path(expected_sha256));
            self.mark_peer_status_guarded(
                req_epoch,
                peer_id,
                descriptor_sha256,
                hero_slug,
                "Blocked: Safety",
                false,
            );
            gate_guard.disarm();
            self.bank.complete_hero_sync(hero_slug);
            self.broadcast_snapshot();
            return Ok(false);
        }

        // Run Audio CDR (re-encoding untrusted MP3 bitstreams to clean canonical PCM16 and
        // stripping extraneous VRF blocks/ID3v2) on EVERY peer `.vsnd_c` (SFX + VO) BEFORE
        // persisting to `blobs/` or exposing ANY bytes to Deadlock!
        let mut raw_audio_files = BTreeMap::new();
        if let Some(b) = vo_bundle {
            self.bank
                .register_vanilla_fallbacks(hero_slug, &b.slot_stock_fallbacks);
            raw_audio_files.extend(b.files);
        }
        if let Some(a) = audio_overrides {
            raw_audio_files.extend(a);
        }
        let disarmed_audio = match self.disarm_peer_audio_map(raw_audio_files) {
            Ok(clean) => clean,
            Err(_) => {
                let _ = std::fs::remove_file(self.cached_blob_path(expected_sha256));
                self.mark_peer_status_guarded(
                    req_epoch,
                    peer_id,
                    descriptor_sha256,
                    hero_slug,
                    "Blocked: Safety",
                    false,
                );
                gate_guard.disarm();
                self.bank.complete_hero_sync(hero_slug);
                self.broadcast_snapshot();
                return Ok(false);
            }
        };

        // Persist verified VPK into `blobs/` ONLY AFTER both safety validation and Audio CDR pass!
        let blob_path = self.cached_blob_path(expected_sha256);
        if let Some(parent) = blob_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if !blob_path.exists() {
            let seq = PEER_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = blob_path.with_file_name(format!(
                "{expected_sha256}.vpk.tmp.{}.{seq}",
                std::process::id()
            ));
            let write_res = (|| -> std::io::Result<()> {
                let mut f = File::create(&tmp)?;
                f.write_all(raw_vpk_bytes)?;
                f.sync_all()?;
                Ok(())
            })();
            if let Err(e) = write_res {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
            if let Err(e) = std::fs::rename(&tmp, &blob_path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        } else {
            self.touch_cached_blob(&blob_path);
        }
        self.enforce_cache_cap();

        // Re-check epoch, peer identity, hash, and current policy right before mounting (AGT-C3).
        let (allow_vis, allow_aud, mount_sound_gen) = {
            let mut st = self.state.write().unwrap();
            if !Self::matches_epoch_and_peer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug) {
                gate_guard.disarm();
                return Ok(false);
            }
            if !st.settings.enabled {
                return Ok(false);
            }
            let Some(peer_rec) = st.peers_by_hero.get(hero_slug).cloned() else {
                gate_guard.disarm();
                return Ok(false);
            };
            let trusted_src = peer_rec.descriptor.source == "gamebanana"
                || st.settings.allow_stranger_uploads
                || st.settings.trusted_peers.contains(&peer_rec.peer_id);
            let blocked_now = st
                .settings
                .quarantined_hashes
                .contains(&peer_rec.descriptor.slice_sha256)
                || st.settings.quarantined_hashes.contains(expected_sha256)
                || st.settings.prefers_local_for(hero_slug)
                || (st.settings.hide_nsfw && peer_rec.descriptor.nsfw)
                || (st.settings.streamer_sfw_only && !peer_rec.descriptor.verified_sfw)
                || !trusted_src;
            if blocked_now {
                let is_quarantined = st
                    .settings
                    .quarantined_hashes
                    .contains(&peer_rec.descriptor.slice_sha256)
                    || st.settings.quarantined_hashes.contains(expected_sha256);
                if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                    if !is_quarantined {
                        p.verified = true;
                        p.cached_vpk_path = Some(blob_path);
                    }
                    p.mounted_in_bank = false;
                }
                return Ok(false);
            }

            let vis = !st.settings.hidden_peers.contains(&peer_rec.peer_id);
            let aud = !st.settings.muted_peers.contains(&peer_rec.peer_id);
            if !vis && !aud {
                if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                    p.verified = true;
                    p.cached_vpk_path = Some(blob_path);
                    p.mounted_in_bank = false;
                    p.missed_window = false;
                    p.status = "Hidden".into();
                }
                gate_guard.disarm();
                self.bank.complete_hero_sync(hero_slug);
                drop(st);
                self.broadcast_snapshot();
                return Ok(true);
            }
            st.model_gen.insert(hero_slug.to_string(), next_model_gen);
            (vis, aud, st.sound_gen)
        };

        // If `sound_gen` rotated mid-download, re-materialize & re-disarm audio for `mount_sound_gen`.
        let mounted_audio = if !allow_aud {
            BTreeMap::new()
        } else if mount_sound_gen == sound_gen {
            disarmed_audio
        } else {
            let mut refreshed_raw = BTreeMap::new();
            if (vo_roots.vo_soundevents_c.is_some() || vo_roots.hero_soundevents_c.is_some())
                && let Ok(b) = remap_hero_mod(&self.stock, &peer_vpk, &vo_roots, mount_sound_gen)
            {
                self.bank
                    .register_vanilla_fallbacks(hero_slug, &b.slot_stock_fallbacks);
                refreshed_raw.extend(b.files);
            }
            if let Some(plan) = self.sound_plans.get(hero_slug)
                && let Ok((files, _)) = plan.materialize_mod_overrides(mount_sound_gen, &peer_vpk)
            {
                refreshed_raw.extend(files);
            }
            self.disarm_peer_audio_map(refreshed_raw)?
        };

        let mut final_files = BTreeMap::new();
        if allow_vis
            && let Some(b) = visual_bundle
        {
            final_files.extend(b.files);
        }
        final_files.extend(mounted_audio);

        let label = format!("peer:{}@r{mount_sound_gen}", short_prefix(expected_sha256, 8));
        self.bank.set_hero_state(
            hero_slug,
            HeroActiveState::from_files(label, mount_sound_gen, final_files),
        )?;
        self.notify_bank_mutated();

        let missed = gate_guard.complete();
        {
            let mut st = self.state.write().unwrap();
            if Self::matches_epoch_and_peer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug)
                && let Some(peer) = st.peers_by_hero.get_mut(hero_slug)
            {
                peer.cached_vpk_path = Some(blob_path);
                peer.verified = true;
                peer.mounted_in_bank = true;
                peer.missed_window = missed;
                peer.status = if !allow_vis {
                    "Hidden".into()
                } else if missed {
                    "Vanilla fallback".into()
                } else {
                    "Loaded".into()
                };
            }
        }
        self.update_crash_sentinel();
        self.broadcast_snapshot();
        Ok(true)
    }

    pub fn mark_peer_download_failed(&self, hero_slug: &str, reason: &str) {
        self.mark_peer_download_failed_inner(None, None, None, hero_slug, reason);
    }

    pub fn mark_peer_download_failed_for_epoch(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        reason: &str,
    ) {
        self.mark_peer_download_failed_inner(
            Some(req_epoch),
            peer_id,
            descriptor_sha256,
            hero_slug,
            reason,
        );
    }

    fn mark_peer_download_failed_inner(
        &self,
        req_epoch: Option<u64>,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        reason: &str,
    ) {
        // PAN-H7: `missed_window` MUST be `false` on hard-blocked/failed downloads; only set
        // `true` when a valid mod genuinely completed after Deadlock's sync window expired.
        let updated = self.mark_peer_status_guarded(
            req_epoch,
            peer_id,
            descriptor_sha256,
            hero_slug,
            reason,
            false,
        );
        if updated || req_epoch.is_none() {
            self.bank.complete_hero_sync(hero_slug);
            self.broadcast_snapshot();
        }
    }

    fn mark_peer_status_guarded(
        &self,
        req_epoch: Option<u64>,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        status: &str,
        missed: bool,
    ) -> bool {
        let mut st = self.state.write().unwrap();
        if !Self::matches_epoch_and_peer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug) {
            return false;
        }
        if let Some(peer) = st.peers_by_hero.get_mut(hero_slug) {
            peer.status = status.to_string();
            peer.missed_window = missed;
            peer.mounted_in_bank = false;
            return true;
        }
        false
    }

    pub(super) fn enforce_cache_cap(&self) {
        let cap_bytes = self
            .state
            .read()
            .unwrap()
            .settings
            .cache_cap_mb
            .saturating_mul(1024 * 1024);
        self.enforce_cache_cap_bytes(cap_bytes);
    }

    /// Enforces a byte-level LRU cache cap over `cache_dir/blobs`, protecting any blob currently
    /// referenced by active `peers_by_hero` and pruning orphaned `derived/*.sha256` pointers.
    pub fn enforce_cache_cap_bytes(&self, cap_bytes: u64) {
        let _evict_guard = self
            .cache_evict_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let protected_blobs: HashSet<PathBuf> = {
            let st = self.state.read().unwrap();
            let mut protected = HashSet::new();
            for p in st.peers_by_hero.values() {
                if let Some(ref path) = p.cached_vpk_path {
                    protected.insert(path.clone());
                }
                protected.insert(self.cached_blob_path(&p.descriptor.slice_sha256));
            }
            protected
        };
        let blobs_dir = self.cache_dir.join("blobs");
        let Ok(entries) = std::fs::read_dir(&blobs_dir) else {
            return;
        };
        let mut files: Vec<(PathBuf, u64, SystemTime)> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name();
                let name_str = name.to_str()?;
                // Skip in-flight temporary files so concurrent writes are never deleted.
                if name_str.contains(".tmp") || !name_str.ends_with(".vpk") {
                    return None;
                }
                let meta = e.metadata().ok()?;
                if !meta.is_file() {
                    return None;
                }
                let mtime = meta.modified().ok()?;
                Some((e.path(), meta.len(), mtime))
            })
            .collect();
        let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
        if total > cap_bytes {
            // Evict oldest unprotected blobs first (true LRU with mtime touch on hit).
            files.sort_by_key(|(_, _, mtime)| *mtime);
            for (path, len, _) in files {
                if total <= cap_bytes {
                    break;
                }
                if protected_blobs.contains(&path) {
                    continue;
                }
                if std::fs::remove_file(&path).is_ok() {
                    total = total.saturating_sub(len);
                }
            }
        }

        // Prune orphaned `derived/*.sha256` pointers whose target blob no longer exists.
        let derived_dir = self.cache_dir.join("derived");
        if let Ok(derived_entries) = std::fs::read_dir(&derived_dir) {
            for entry in derived_entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if name.contains(".tmp") || !name.ends_with(".sha256") {
                    continue;
                }
                let remove_orphan = match std::fs::read_to_string(&path) {
                    Ok(raw) => {
                        let target_sha = raw.trim().to_ascii_lowercase();
                        target_sha.len() != 64
                            || !target_sha.bytes().all(|b| b.is_ascii_hexdigit())
                            || !self.cached_blob_path(&target_sha).exists()
                    }
                    Err(_) => true,
                };
                if remove_orphan {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
}
