//! Match lifecycle hooks, multiplayer peer evaluation, LRU blob cache, and peer VPK validation/mounting.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use glamour_safety::validator::{sanitize_display_text, validate_hero_files};
use glamour_vfs::layout::{HeroActiveState, VirtualVpkBank};
use glamour_vrf::remap::{HeroRootPaths, NUM_VO_ROTATING_GENS, remap_hero_mod};
use glamour_vrf::vpk::{MAX_UNTRUSTED_VPK_BYTES, VpkArchive};

use crate::Result;
use crate::config::{
    AudioLayerDescriptor, GlamourSettings, HeroModDescriptor, PeerStateWire, RosterPlayerReport,
};
use crate::identity::{sha256_hex, short_prefix};

use super::{
    ActivePeerRecord, GlamourEngine, MutableState,
    normalize_hero_slug,
};

pub(super) const STATIC_MODE_NEEDS_WINFSP: &str = "Static Mode (Needs WinFsp)";
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CrashRecord {
    pub id: String,
    pub timestamp: u64,
    pub read_hashes: BTreeSet<String>,
}

static PEER_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// RAII guard guaranteeing an armed `HeroSyncGate` is always released using its exact token
/// even if validation, Audio CDR, or VPK mounting exits early via `?`, without ever releasing
/// a newer match epoch's sync gate.
struct HeroSyncGateGuard<'a> {
    bank: &'a VirtualVpkBank,
    hero_slug: &'a str,
    token: Option<u64>,
    armed: bool,
}

impl<'a> HeroSyncGateGuard<'a> {
    fn new(bank: &'a VirtualVpkBank, hero_slug: &'a str, token: Option<u64>) -> Self {
        Self {
            bank,
            hero_slug,
            token,
            armed: token.is_some(),
        }
    }

    fn complete(mut self) -> bool {
        self.armed = false;
        match self.token {
            Some(tok) => self
                .bank
                .complete_hero_sync_if_token(self.hero_slug, tok)
                .unwrap_or(false),
            None => false,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for HeroSyncGateGuard<'_> {
    fn drop(&mut self) {
        if self.armed
            && let Some(tok) = self.token
        {
            let _ = self.bank.complete_hero_sync_if_token(self.hero_slug, tok);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PeerLayerTrustPolicy {
    pub local_audio: bool,
    pub cache_only_skin: bool,
    pub visuals_allowed: bool,
    pub audio_allowed: bool,
    pub overall_blocked_reason: Option<&'static str>,
    pub audio_pending_approval: bool,
    pub wants_primary: bool,
    pub wants_audio_layer: bool,
}

pub(super) fn is_peer_trusted(settings: &GlamourSettings, peer_id: &str) -> bool {
    if settings.trusted_peers.contains(peer_id) {
        return true;
    }
    let trimmed = peer_id.trim();
    !trimmed.is_empty()
        && settings
            .trusted_peers
            .iter()
            .any(|p| p.eq_ignore_ascii_case(trimmed))
}

pub(super) fn is_peer_hidden(settings: &GlamourSettings, peer_id: &str) -> bool {
    if settings.hidden_peers.contains(peer_id) {
        return true;
    }
    let trimmed = peer_id.trim();
    !trimmed.is_empty()
        && settings
            .hidden_peers
            .iter()
            .any(|p| p.eq_ignore_ascii_case(trimmed))
}

pub(super) fn is_peer_muted(settings: &GlamourSettings, peer_id: &str) -> bool {
    if settings.muted_peers.contains(peer_id) {
        return true;
    }
    let trimmed = peer_id.trim();
    !trimmed.is_empty()
        && settings
            .muted_peers
            .iter()
            .any(|p| p.eq_ignore_ascii_case(trimmed))
}

pub(super) fn is_hash_quarantined(settings: &GlamourSettings, sha256: &str) -> bool {
    if settings.quarantined_hashes.contains(sha256) {
        return true;
    }
    let trimmed = sha256.trim();
    !trimmed.is_empty()
        && settings
            .quarantined_hashes
            .iter()
            .any(|h| h.eq_ignore_ascii_case(trimmed))
}

fn is_trusted_gamebanana_source(
    source: &str,
    download_url: Option<&str>,
    gb_file_id: Option<u64>,
) -> bool {
    if source != "gamebanana" {
        return false;
    }
    if let Some(url_raw) = download_url.map(str::trim).filter(|s| !s.is_empty()) {
        let Ok(url) = reqwest::Url::parse(url_raw) else {
            return false;
        };
        let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
            return false;
        };
        if url.scheme() == "https" && (host == "files.gamebanana.com" || host == "gamebanana.com")
        {
            return true;
        }
        // Allow strictly loopback mirror origins used in offline integration tests (never `/v1/slices/`).
        if matches!(url.scheme(), "http" | "https")
            && matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1")
            && !url.path().starts_with("/v1/slices/")
        {
            return true;
        }
        return false;
    }
    gb_file_id.is_some_and(|id| id > 0)
}

pub(super) fn is_trusted_gamebanana_descriptor(desc: &HeroModDescriptor) -> bool {
    is_trusted_gamebanana_source(&desc.source, desc.download_url.as_deref(), desc.gb_file_id)
}

pub(super) fn is_trusted_gamebanana_audio_layer(layer: &AudioLayerDescriptor) -> bool {
    is_trusted_gamebanana_source(&layer.source, layer.download_url.as_deref(), layer.gb_file_id)
}

/// Evaluates granular skin vs. audio trust, NSFW, Streamer SFW, quarantine, mute/hide, and
/// prefer-local rules for `desc` (including any independent decoupled `desc.audio_layer`).
pub(super) fn peer_layer_trust_policy(
    st: &MutableState,
    hero_slug: &str,
    peer_id: &str,
    desc: &HeroModDescriptor,
) -> PeerLayerTrustPolicy {
    let settings = &st.settings;
    let own_pick = st.local_hero_slug.as_deref() == Some(hero_slug);
    // TopBar can identify our hero only after Source 2 has cached its model. Until
    // then, a background pack must not displace a dedicated local skin. A confirmed
    // player can still supply their own hero, and audio remains independent.
    let pending_pick = st.in_match && st.local_hero_slug.is_none()
        && !settings.vanilla_when_peer_unmodded;
    let local_skin = (own_pick || pending_pick)
        && super::loadout::resolve_selected_skin_id(st, hero_slug).is_some_and(|id| {
            own_pick || (st.peer_confirmed_heroes.get(peer_id).is_none_or(|pick| pick != hero_slug)
                && st.library.find_mod(hero_slug, &id).is_some_and(|m| m.pack_hero_count <= 1))
        });
    let local_audio = own_pick && super::loadout::resolve_selected_audio_id(st, hero_slug).is_some();
    let is_hidden = is_peer_hidden(settings, peer_id);
    let is_muted = is_peer_muted(settings, peer_id);
    let trusted_peer = is_peer_trusted(settings, peer_id);
    let prefer_local = settings.prefers_local_for(hero_slug);

    let primary_quarantined = is_hash_quarantined(settings, &desc.slice_sha256);
    let primary_streamer_blocked = settings.streamer_sfw_only && !desc.verified_sfw;
    let primary_nsfw_blocked = settings.hide_nsfw && desc.nsfw;
    let primary_gb = is_trusted_gamebanana_descriptor(desc);
    let primary_vis_trusted = primary_gb || trusted_peer || settings.allow_stranger_custom_skins;

    // Verify the peer's skin while our pick is unknown, but never displace a
    // dedicated local skin or block its first read on that background download.
    let fetch_visuals = desc.has_visuals
        && (!local_skin || pending_pick)
        && !is_hidden
        && !primary_quarantined
        && !prefer_local
        && !primary_streamer_blocked
        && !primary_nsfw_blocked
        && primary_vis_trusted;
    let visuals_allowed = fetch_visuals && !local_skin;

    let (
        audio_allowed,
        audio_allowed_if_unmuted,
        audio_blocked_only_by_untrusted,
        audio_block_reason,
    ) = if local_audio {
        (false, false, false, Some("Prefer Local"))
    } else if let Some(ref al) = desc.audio_layer {
        let al_quarantined = is_hash_quarantined(settings, &al.slice_sha256);
        let al_streamer_blocked = settings.streamer_sfw_only && !al.verified_sfw;
        let al_nsfw_blocked = settings.hide_nsfw && al.nsfw;
        let al_gb = is_trusted_gamebanana_audio_layer(al);
        let al_trusted = al_gb || trusted_peer || settings.allow_stranger_custom_audio;
        let non_trust_non_mute_ok =
            !al_quarantined && !prefer_local && !al_streamer_blocked && !al_nsfw_blocked;
        let allowed_if_unmuted = !is_hidden && non_trust_non_mute_ok && al_trusted;
        let allowed = allowed_if_unmuted && !is_muted;
        let blocked_only_untrusted =
            !is_hidden && !is_muted && non_trust_non_mute_ok && !al_trusted;
        let reason = if al_quarantined {
            Some("Blocked: Crash Quarantine")
        } else if prefer_local {
            Some("Prefer Local")
        } else if al_streamer_blocked {
            Some("Blocked: Streamer SFW")
        } else if al_nsfw_blocked {
            Some("Blocked: NSFW")
        } else if !al_trusted {
            Some("Blocked: Unverified Upload")
        } else {
            None
        };
        (allowed, allowed_if_unmuted, blocked_only_untrusted, reason)
    } else if desc.has_audio {
        let primary_aud_trusted =
            primary_gb || trusted_peer || settings.allow_stranger_custom_audio;
        let non_trust_non_mute_ok = !primary_quarantined
            && !prefer_local
            && !primary_streamer_blocked
            && !primary_nsfw_blocked;
        let allowed_if_unmuted = !is_hidden && non_trust_non_mute_ok && primary_aud_trusted;
        let allowed = allowed_if_unmuted && !is_muted;
        let blocked_only_untrusted =
            !is_hidden && !is_muted && non_trust_non_mute_ok && !primary_aud_trusted;
        let reason = if primary_quarantined {
            Some("Blocked: Crash Quarantine")
        } else if prefer_local {
            Some("Prefer Local")
        } else if primary_streamer_blocked {
            Some("Blocked: Streamer SFW")
        } else if primary_nsfw_blocked {
            Some("Blocked: NSFW")
        } else if !primary_aud_trusted {
            Some("Blocked: Unverified Upload")
        } else {
            None
        };
        (allowed, allowed_if_unmuted, blocked_only_untrusted, reason)
    } else {
        (false, false, false, None)
    };

    let overall_blocked_reason = if is_hidden {
        Some("Hidden")
    } else if fetch_visuals
        || audio_allowed
        || (desc.audio_layer.is_none() && audio_allowed_if_unmuted)
    {
        None
    } else if prefer_local || (local_skin && desc.has_visuals && !desc.has_audio && desc.audio_layer.is_none()) {
        Some("Prefer Local")
    } else if desc.has_visuals {
        if primary_quarantined {
            Some("Blocked: Crash Quarantine")
        } else if primary_streamer_blocked {
            Some("Blocked: Streamer SFW")
        } else if primary_nsfw_blocked {
            Some("Blocked: NSFW")
        } else if !primary_vis_trusted {
            Some("Blocked: Unverified Upload")
        } else {
            audio_block_reason
        }
    } else if is_muted && audio_allowed_if_unmuted {
        Some("Vanilla fallback")
    } else {
        audio_block_reason
    };

    let wants_primary = if desc.audio_layer.is_some() {
        fetch_visuals
    } else {
        !is_hidden && (fetch_visuals || audio_allowed || audio_allowed_if_unmuted)
    };
    let wants_audio_layer = desc.audio_layer.is_some() && !is_hidden && audio_allowed;
    let audio_pending_approval = visuals_allowed && audio_blocked_only_by_untrusted;

    // The direct fallback rewrites the player's on-disk VPK from the bank.
    // Staging a peer here would replace the local selection on the next refresh.
    if st.mount_mode.as_deref() == Some("direct") {
        return PeerLayerTrustPolicy {
            local_audio,
            cache_only_skin: false,
            visuals_allowed: false,
            audio_allowed: false,
            overall_blocked_reason: overall_blocked_reason.or(Some(STATIC_MODE_NEEDS_WINFSP)),
            audio_pending_approval: false,
            wants_primary: false,
            wants_audio_layer: false,
        };
    }

    PeerLayerTrustPolicy {
        local_audio,
        // A separate audio layer can load independently. It doesn't make
        // the deferred primary a mounted skin.
        cache_only_skin: fetch_visuals && local_skin && (!audio_allowed || desc.audio_layer.is_some()),
        visuals_allowed,
        audio_allowed,
        overall_blocked_reason,
        audio_pending_approval,
        wants_primary,
        wants_audio_layer,
    }
}

fn is_terminal_or_inflight_peer_status(status: &str) -> bool {
    matches!(
        status,
        "Loaded"
            | "Loaded (partial)"
            | "Downloading"
            | "Verifying"
            | "Vanilla fallback"
            | "Static Mode (Needs WinFsp)"
            | "Blocked: Safety"
            | "Blocked: Corrupt VPK"
            | "Blocked: Hash Mismatch"
            | "Blocked: Oversized"
            | "Blocked: Unsafe URL"
            | "Blocked: Unsafe Archive"
    )
}

/// With preassigned stock cues, only the slot name changes when a download
/// finishes after a rotation. Move the validated PCM buffers without decoding
/// the pack again. Legacy event scripts contain paths and need a full rebuild.
pub(super) fn retarget_static_audio<T>(
    slug: &str,
    target: u8,
    files: &mut BTreeMap<String, T>,
) -> bool {
    if !files.keys().all(|path| path.ends_with(".vsnd_c")) {
        return false;
    }
    for (path, bytes) in std::mem::take(files) {
        let cue = path.rsplit('/').next().unwrap();
        let generation = if cue.starts_with("vo_") {
            target % NUM_VO_ROTATING_GENS
        } else {
            target
        };
        files.insert(format!("sounds/glamour/{slug}/r{generation}/{cue}"), bytes);
    }
    true
}

impl GlamourEngine {
    fn rebuild_legacy_peer_audio(
        &self,
        hero_slug: &str,
        vpk: &VpkArchive,
        roots: &HeroRootPaths,
        target: u8,
        fallbacks: &mut BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let bundle = remap_hero_mod(&self.stock, vpk, roots, target)?;
        let mut raw = bundle.files;
        if let Some(plan) = self.sound_plans.get(hero_slug) {
            raw.extend(plan.materialize_mod_overrides(target, vpk)?.0);
        }
        if raw.is_empty() {
            return Err(crate::Error::InvalidConfig(format!("empty audio remap for {hero_slug}")));
        }
        *fallbacks = bundle.slot_stock_fallbacks;
        self.disarm_peer_audio_map(raw)
    }

    pub(super) fn apply_peer_override(
        &self,
        peer_id: &str,
        hidden: Option<bool>,
        muted: Option<bool>,
        trusted: Option<bool>,
    ) -> Result<Vec<(String, HeroModDescriptor)>> {
        let norm_peer_id = peer_id.trim().to_ascii_lowercase();
        let mut affected_heroes = Vec::new();
        let mut to_fetch = Vec::new();
        let mut audio_only_change = hidden.is_none() && trusted.is_none() && muted.is_some();
        let (bumped_sound, new_sound_gen) = {
            let mut st = self.state.write().unwrap();
            if let Some(h) = hidden {
                st.settings
                    .hidden_peers
                    .retain(|p| !p.eq_ignore_ascii_case(&norm_peer_id));
                if h && !norm_peer_id.is_empty() {
                    st.settings.hidden_peers.insert(norm_peer_id.clone());
                }
            }
            if let Some(m) = muted {
                st.settings
                    .muted_peers
                    .retain(|p| !p.eq_ignore_ascii_case(&norm_peer_id));
                if m && !norm_peer_id.is_empty() {
                    st.settings.muted_peers.insert(norm_peer_id.clone());
                }
            }
            if let Some(t) = trusted {
                st.settings
                    .trusted_peers
                    .retain(|p| !p.eq_ignore_ascii_case(&norm_peer_id));
                if t && !norm_peer_id.is_empty() {
                    st.settings.trusted_peers.insert(norm_peer_id.clone());
                } else {
                    st.settings.trusted_peer_names.remove(&norm_peer_id);
                    st.settings.trusted_peer_names.remove(peer_id);
                }
            }
            let _ = self.save_settings_preserving_disk_names(&mut st);

            // Trust or visibility changes can move a contested hero to another publisher.
            let mut replaced = Vec::new();
            if st.in_match && st.settings.enabled && !st.last_room_peers.is_empty() {
                let deadline = Instant::now() + Duration::from_millis(st.settings.max_download_wait_ms);
                for (slug, _, desc) in self.evaluate_room_peers_locked(&mut st, deadline, &mut replaced) {
                    to_fetch.push((slug, desc));
                }
            }
            let is_direct_mode = st.mount_mode.as_deref() == Some("direct");
            let wait_ms = st.settings.max_download_wait_ms;
            let mut need_cached_audio_rotation = !is_direct_mode && !replaced.is_empty();
            if !replaced.is_empty() {
                audio_only_change = false;
                affected_heroes.extend(replaced);
            }

            let affected: Vec<_> = st.peers_by_hero.iter()
                .filter(|(_, peer)| peer.peer_id.eq_ignore_ascii_case(&norm_peer_id))
                .map(|(slug, peer)| (slug.clone(), peer_layer_trust_policy(
                    &st, slug, &peer.peer_id, &peer.descriptor,
                )))
                .collect();
            for (slug, policy) in &affected {
                let peer = st.peers_by_hero.get_mut(slug).unwrap();
                peer.audio_pending_approval = policy.audio_pending_approval;

                if let Some(reason) = policy.overall_blocked_reason {
                    peer.status = reason.into();
                    peer.missed_window = false;
                    if !is_direct_mode && (peer.descriptor.has_audio || peer.descriptor.audio_layer.is_some()) {
                        need_cached_audio_rotation = true;
                    }
                    affected_heroes.push(slug.clone());
                    continue;
                }

                let mut queue_fetch = false;

                if policy.wants_primary {
                    if peer.verified
                        && peer.cached_vpk_path.as_ref().is_some_and(|p| p.exists())
                    {
                        if !matches!(
                            peer.status.as_str(),
                            "Loaded" | "Vanilla fallback" | STATIC_MODE_NEEDS_WINFSP
                        ) {
                            let already_read = policy.visuals_allowed
                                && self.bank.was_hero_visual_read(slug);
                            peer.missed_window = !is_direct_mode && already_read;
                            peer.status = if policy.cache_only_skin {
                                "Prefer Local".into()
                            } else if is_direct_mode {
                                STATIC_MODE_NEEDS_WINFSP.into()
                            } else if already_read {
                                "Vanilla fallback".into()
                            } else {
                                "Loaded".into()
                            };
                        }
                        if !is_direct_mode
                            && peer.descriptor.audio_layer.is_none()
                            && peer.descriptor.has_audio
                        {
                            need_cached_audio_rotation = true;
                        }
                    } else if !is_terminal_or_inflight_peer_status(&peer.status) {
                        peer.status = if self.cached_blob_path(&peer.descriptor.slice_sha256).exists() {
                            "Verifying".into()
                        } else {
                            "Downloading".into()
                        };
                        peer.missed_window = false;
                        if !is_direct_mode
                            && policy.visuals_allowed
                            && !self.bank.was_hero_visual_read(slug)
                        {
                            self.bank.begin_hero_sync(
                                slug,
                                Instant::now() + Duration::from_millis(wait_ms),
                            );
                        }
                        queue_fetch = true;
                    }
                }

                if let Some(ref al) = peer.descriptor.audio_layer {
                    if policy.wants_audio_layer {
                        if peer.audio_verified
                            && peer
                                .cached_audio_vpk_path
                                .as_ref()
                                .is_some_and(|p| p.exists())
                        {
                            peer.audio_status = Some("Loaded".into());
                            if !policy.wants_primary {
                                peer.status = if is_direct_mode { STATIC_MODE_NEEDS_WINFSP } else { "Loaded" }.into();
                            }
                            if !is_direct_mode {
                                need_cached_audio_rotation = true;
                            }
                        } else if !peer
                            .audio_status
                            .as_deref()
                            .is_some_and(is_terminal_or_inflight_peer_status)
                        {
                            let al_status = if self.cached_blob_path(&al.slice_sha256).exists() {
                                "Verifying"
                            } else {
                                "Downloading"
                            };
                            peer.audio_status = Some(al_status.into());
                            if !policy.wants_primary {
                                peer.status = al_status.into();
                            }
                            queue_fetch = true;
                        }
                    } else if peer.audio_verified {
                        // Trust revoked or muted on a previously loaded decoupled audio layer:
                        // drop audio on a fresh sound_gen without disturbing loaded visuals.
                        if peer.audio_status.as_deref() == Some("Loaded") {
                            peer.audio_status = None;
                        }
                        if !is_direct_mode {
                            need_cached_audio_rotation = true;
                        }
                    }
                }

                if queue_fetch {
                    to_fetch.push((slug.clone(), peer.descriptor.clone()));
                }
                affected_heroes.push(slug.clone());
            }
            affected_heroes.sort_unstable();
            affected_heroes.dedup();
            let bumped = muted.is_some() || need_cached_audio_rotation;
            if bumped {
                self.advance_sound_gen(&mut st);
            }
            eprintln!(
                "[glamour-peer] override peer={} hidden={hidden:?} muted={muted:?} trusted={trusted:?} affected={} queued={}",
                short_prefix(peer_id, 8),
                affected_heroes.len(),
                to_fetch.len()
            );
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
                if hidden == Some(true) || trusted == Some(false) {
                    self.bank.refresh_model_on_next_read(slug);
                }
            }
        }
        if bumped_sound {
            self.bank.reset_audio_read_tracker();
            for slug in self.catalog.heroes.keys() {
                if !affected_set.contains(slug.as_str()) {
                    let _ = self.reapply_hero_audio_only(slug, new_sound_gen);
                }
            }
        }
        self.update_crash_sentinel();
        Ok(to_fetch)
    }

    pub(super) fn refresh_roster_and_loadout(
        &self,
        local_hero_slug: Option<String>,
        players: Vec<RosterPlayerReport>,
        loadout_changed: bool,
    ) -> Vec<(String, HeroModDescriptor)> {
        let mut confirmed_to_broadcast: Option<String> = None;
        let mut reapply_stale: Vec<String> = Vec::new();
        let mut to_fetch: Vec<(String, HeroModDescriptor)> = Vec::new();
        let (sound_gen, rotated_audio) = {
            let mut st = self.state.write().unwrap();
            let mut roster_changed = loadout_changed;
            let mut local_hero_needs_audio_rotation = false;

            // Early Panorama snapshots can still use hero_<id> before the
            // dynamic ID map arrives. Never treat a placeholder as our pick.
            let roster_slug = |raw: &str| {
                let slug = normalize_hero_slug(raw);
                if let Some(id) = slug.strip_prefix("hero_").and_then(|id| id.parse::<u32>().ok()) {
                    self.catalog.by_id.get(&id).cloned()
                } else {
                    self.catalog.heroes.contains_key(&slug).then_some(slug)
                }
            };
            if let Some(normalized) = local_hero_slug.as_deref().and_then(roster_slug)
                .or_else(|| players.iter().find(|p| p.is_local).and_then(|p| roster_slug(&p.hero_slug)))
                && st.local_hero_slug.as_deref() != Some(normalized.as_str())
            {
                // The hideout's lone badge can survive even the first "Map: start"
                // report. Wait for a changed pick or the multiplayer TopBar.
                if st.in_match && st.local_hero_slug.is_none()
                    && st.previous_local_hero.as_ref() == Some(&normalized)
                    && matches!(players.as_slice(), [only] if only.is_local)
                {
                    return to_fetch;
                }
                let prev_local = st.local_hero_slug.replace(normalized.clone());
                eprintln!("[glamour-match] local hero={normalized} model_already_read={}",
                    self.bank.was_hero_visual_read(&normalized));
                confirmed_to_broadcast = Some(normalized.clone());
                roster_changed = true;
                // Re-apply our newly confirmed local hero (and any previous local hero) so
                // `vanilla_when_peer_unmodded = true` immediately restores the local player's
                // own skin and audio instead of leaving them vanilla for the entire match.
                if st.in_match {
                    if let Some(prev) = prev_local {
                        reapply_stale.push(prev);
                    }
                    reapply_stale.push(normalized.clone());
                    if st.settings.enabled
                        && st.settings.vanilla_when_peer_unmodded
                        && st.mount_mode.as_deref() != Some("direct")
                        && super::loadout::resolve_selected_audio_id(&st, &normalized).is_some()
                    {
                        local_hero_needs_audio_rotation = true;
                    }
                }
            }
            if !players.is_empty() {
                let mut next_roster: HashMap<String, String> = HashMap::with_capacity(players.len());
                for p in players {
                    let Some(slug) = roster_slug(&p.hero_slug) else {
                        continue;
                    };
                    let safe_name = sanitize_display_text(&p.player_name, 48);
                    // Preserve any previously known non-empty player name rather than clobbering
                    // it with an empty/"Unnamed" transient roster report.
                    if safe_name.trim().is_empty() || safe_name.eq_ignore_ascii_case("unnamed") {
                        let preserved = st
                            .roster_names_by_hero
                            .get(&slug)
                            .filter(|existing| !existing.trim().is_empty())
                            .cloned()
                            .unwrap_or_default();
                        next_roster.insert(slug, preserved);
                    } else {
                        next_roster.insert(slug, safe_name);
                    }
                }
                if st.roster_names_by_hero != next_roster {
                    st.roster_names_by_hero = next_roster;
                    roster_changed = true;
                }
            }

            if st.in_match && st.settings.enabled && roster_changed && !st.last_room_peers.is_empty() {
                let deadline = Instant::now() + Duration::from_millis(st.settings.max_download_wait_ms);
                let fetched = self.evaluate_room_peers_locked(&mut st, deadline, &mut reapply_stale);
                for (slug, _peer_id, desc) in fetched {
                    to_fetch.push((slug, desc));
                }
            }
            let stale_had_mounted_audio = st.mount_mode.as_deref() != Some("direct")
                && reapply_stale.iter().any(|slug| {
                    self.bank
                        .active_hero_state(slug)
                        .is_some_and(|state| state.files.keys().any(|k| k.starts_with("sounds/")))
                });
            let rotated = if local_hero_needs_audio_rotation || stale_had_mounted_audio {
                self.advance_sound_gen(&mut st);
                true
            } else {
                false
            };
            (st.sound_gen, rotated)
        };
        // Tell the room before potentially expensive local audio rematerialization.
        if let Some(slug) = &confirmed_to_broadcast {
            let _ = self.hero_confirmed_tx.send(slug.clone());
        }
        if !reapply_stale.is_empty() {
            let unique_stale: HashSet<String> = reapply_stale.into_iter().collect();
            for stale in &unique_stale {
                let _ = self.reapply_hero_effective_state(stale, sound_gen);
            }
            if let Some(slug) = confirmed_to_broadcast {
                let mut st = self.state.write().unwrap();
                if st.in_match && st.local_hero_slug.as_ref() == Some(&slug)
                    && st.settings.enabled && st.mount_mode.as_deref() != Some("direct")
                    && super::loadout::resolve_selected_skin_id(&st, &slug).is_some()
                    && self.bank.refresh_model_on_next_read(&slug)
                {
                    st.pending_skin_reload = true;
                }
            }
            if rotated_audio {
                self.bank.reset_audio_read_tracker();
                for other_slug in self.catalog.heroes.keys() {
                    if !unique_stale.contains(other_slug) {
                        let _ = self.reapply_hero_audio_only(other_slug, sound_gen);
                    }
                }
            }
            self.update_crash_sentinel();
        }
        to_fetch
    }

    /// Called when `console.log` prints `Lobby <lid> for Match <mid> created`.
    pub fn on_match_found(&self, match_id: String) -> Duration {
        let started = Instant::now();
        self.bank.clear_all_sync_gates();
        self.bank.begin_match_visual_reads();
        self.bank.reset_audio_read_tracker();
        let (wait_ms, epoch, arm_handshake, audio_only) = {
            let mut st = self.state.write().unwrap();
            // This runs before connecting to the room. Keep the already mounted solo
            // skins when the match starts with exactly the same visual selection.
            let keep_skins = !st.in_match && st.peers_by_hero.is_empty()
                && (!st.settings.vanilla_when_peer_unmodded || st.mount_mode.as_deref() == Some("direct"));
            st.match_epoch = st.match_epoch.wrapping_add(1);
            st.blocked_layers.clear();
            st.in_match = true;
            st.in_hideout_during_match = false;
            st.is_local_server = false;
            st.pending_skin_reload = false;
            st.match_id = Some(match_id.clone());
            st.previous_local_hero = st.local_hero_slug.take();
            st.peers_by_hero.clear();
            st.roster_names_by_hero.clear();
            st.peer_confirmed_heroes.clear();
            st.last_room_peers.clear();
            st.r2_fallbacks.clear();
            let can_hs = st.settings.enabled && st.mount_mode.as_deref() != Some("direct");
            (st.settings.max_download_wait_ms, st.match_epoch, can_hs, keep_skins.then_some(st.sound_gen))
        };
        self.update_crash_sentinel();
        // Gate model reads before rebuilding large local loadouts.
        let hs_ms = if arm_handshake {
            let ms = (wait_ms / 2).clamp(500, 1500);
            self.bank
                .begin_match_handshake(Instant::now() + Duration::from_millis(ms));
            ms
        } else {
            0
        };
        if let Some(sound_gen) = audio_only {
            for slug in self.catalog.heroes.keys() {
                let _ = self.reapply_hero_audio_only(slug, sound_gen);
            }
        } else {
            self.reapply_all_local_loadouts();
        }
        eprintln!(
            "[glamour-match] match_found id={match_id} epoch={epoch} handshake_ms={hs_ms} wait_ms={wait_ms} setup_ms={}",
            started.elapsed().as_millis()
        );
        self.broadcast_snapshot();
        Duration::from_millis(wait_ms)
    }

    /// Called when `console.log` reports a map load (`Loading map "..."` or `[Client] Map: "..."`).
    pub fn on_map_loading(&self, map_name: &str) {
        let mut promoted = 0usize;
        let mut refreshed_hs_ms: Option<u64> = None;
        {
            let mut st = self.state.write().unwrap();
            let was_in_hideout_rejoin = st.in_match && st.in_hideout_during_match;
            let is_direct = st.mount_mode.as_deref() == Some("direct");
            st.current_map = Some(map_name.to_string());
            if map_name != "dl_hideout" {
                st.in_hideout_during_match = false;
                if was_in_hideout_rejoin {
                    self.bank.begin_match_visual_reads();
                    self.bank.reset_audio_read_tracker();
                    if !is_direct {
                        for peer in st.peers_by_hero.values_mut() {
                            if peer.mounted_in_bank && peer.verified && peer.visuals_allowed && peer.missed_window {
                                peer.missed_window = false;
                                if peer.status == "Vanilla fallback" {
                                    peer.status = "Loaded".into();
                                }
                                promoted += 1;
                            }
                        }
                    }
                } else if st.in_match && st.settings.enabled && !is_direct {
                    // Refresh the bounded match handshake barrier right as the match map starts
                    // loading (since `Lobby created` -> `remoteconnect` -> `Map: "start"` often
                    // takes longer than the initial 1.5s barrier) if skins haven't arrived.
                    let has_remote_visuals = st
                        .last_room_peers
                        .iter()
                        .any(|p| p.device_id != self.identity.device_id
                            && p.mods.values().any(|m| m.has_visuals));
                    if !has_remote_visuals {
                        let ms = (st.settings.max_download_wait_ms / 2).clamp(500, 1500);
                        self.bank
                            .begin_match_handshake(Instant::now() + Duration::from_millis(ms));
                        refreshed_hs_ms = Some(ms);
                    }
                }
            }
            st.pending_skin_reload = false;
        }
        if let Some(ms) = refreshed_hs_ms {
            eprintln!(
                "[glamour-match] map_loading={map_name} armed_handshake_ms={ms}"
            );
        }
        if promoted > 0 {
            eprintln!(
                "[glamour-match] rejoin map={map_name} promoted_late_peers={promoted}"
            );
        }
        self.broadcast_snapshot();
    }

    /// Called when `console.log` reports returning to `dl_hideout`.
    ///
    /// When a match is still active (no `Lobby ... destroyed` yet — e.g. the player clicked
    /// "Disconnect & Reload Skins" to rejoin with late peer skins), keeps `in_match`,
    /// `peers_by_hero`, and mounted `VirtualVpkBank` peer skins intact for instant Rejoin!
    pub fn on_returned_to_hideout(&self) {
        self.bank.reset_visual_read_tracker();
        self.bank.reset_audio_read_tracker();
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
            st.last_server_was_local = true;
            st.is_local_server = !st.in_match;
            st.pending_skin_reload = false;
        }
        self.broadcast_snapshot();
    }

    /// Called when `console.log` reports connecting to a local (`127.0.0.1`) or remote (`=[A:1:...]`) server.
    ///
    /// NOTE: Must NOT clear `in_hideout_during_match` here! During "Disconnect & Reload Skins -> Rejoin",
    /// Deadlock emits `ConnectToAddress` and `CL: Connected to` BEFORE `[Client] Map: "start"`; clearing
    /// `in_hideout_during_match` here would prevent `on_map_loading("start")` from recognizing the rejoin
    /// and promoting late peers to `Loaded`.
    pub fn on_server_connected(&self, is_local: bool) {
        {
            let mut st = self.state.write().unwrap();
            st.last_server_was_local = is_local;
            st.is_local_server = is_local && !st.in_match;
        }
        self.broadcast_snapshot();
    }

    /// Called when match ends (`Lobby ... destroyed`) or user leaves a match for a solo sandbox.
    pub fn on_match_ended(&self) {
        self.bank.clear_all_sync_gates();
        self.bank.reset_visual_read_tracker();
        self.bank.reset_audio_read_tracker();
        eprintln!("[glamour-match] match_ended");
        {
            let mut st = self.state.write().unwrap();
            st.match_epoch = st.match_epoch.wrapping_add(1);
            st.in_match = false;
            st.in_hideout_during_match = false;
            st.is_local_server = st.last_server_was_local;
            st.pending_skin_reload = false;
            st.match_id = None;
            st.local_hero_slug = None;
            st.previous_local_hero = None;
            st.roster_names_by_hero.clear();
            st.peer_confirmed_heroes.clear();
            st.last_room_peers.clear();
            st.r2_fallbacks.clear();
            st.peers_by_hero.clear();
        }
        self.update_crash_sentinel();
        self.reapply_all_local_loadouts();
        self.broadcast_snapshot();
    }

    /// Remove the breadcrumb without stopping subsequent match updates.
    pub fn clear_crash_sentinel(&self) {
        let closed = self.sentinel_closed.lock().unwrap();
        if !*closed {
            let _ = std::fs::remove_file(self.cache_dir.join("active_peers.json"));
        }
    }

    /// Blocking download tasks can outlive their match session. Freeze the last
    /// active set on a crash and never let a late write undo a clean shutdown.
    pub fn finish_crash_sentinel(&self, clean: bool) {
        let mut closed = self.sentinel_closed.lock().unwrap();
        if *closed {
            return;
        }
        *closed = true;
        let path = self.cache_dir.join("active_peers.json");
        let mut st = self.state.write().unwrap();
        if clean || !st.in_match || st.in_hideout_during_match {
            let _ = std::fs::remove_file(path);
            if !st.settings.crash_strikes.is_empty() {
                st.settings.crash_strikes.clear();
                if let Err(e) = self.save_settings_preserving_disk_names(&mut st) {
                    eprintln!("[glamour-sentinel] strike reset failed {e}");
                }
            }
            return;
        }
        let mut read_hashes = BTreeSet::new();
        for peer in st.peers_by_hero.values().filter(|p| p.mounted_in_bank) {
            let Some(active) = self.bank.active_hero_state(&peer.hero_slug) else { continue };
            if peer.visuals_allowed && active.visual_used.load(Ordering::Relaxed) {
                read_hashes.insert(peer.descriptor.slice_sha256.clone());
            }
            if peer.mounted_audio_path.is_some() && active.audio_used.load(Ordering::Relaxed) {
                let hash = peer.descriptor.audio_layer.as_ref()
                    .filter(|_| peer.audio_verified && peer.mounted_audio_path == peer.cached_audio_vpk_path)
                    .map_or(&peer.descriptor.slice_sha256, |a| &a.slice_sha256);
                read_hashes.insert(hash.clone());
            }
        }
        drop(st);
        let record = CrashRecord {
            id: crate::identity::random_session_token(),
            timestamp: crate::identity::unix_now_secs(),
            read_hashes,
        };
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        if let Err(e) = std::fs::write(&tmp, serde_json::to_vec(&record).unwrap())
            .and_then(|_| std::fs::rename(&tmp, path))
        {
            eprintln!("[glamour-sentinel] crash record failed {e}");
        }
    }

    pub(super) fn update_crash_sentinel(&self) {
        let closed = self.sentinel_closed.lock().unwrap();
        if *closed {
            return;
        }
        let active_hashes: Vec<String> = {
            let st = self.state.read().unwrap();
            let mut unique: BTreeSet<String> = BTreeSet::new();
            for p in st.peers_by_hero.values() {
                if !p.mounted_in_bank {
                    continue;
                }
                let policy = peer_layer_trust_policy(
                    &st,
                    &p.hero_slug,
                    &p.peer_id,
                    &p.descriptor,
                );
                let mounted_audio = p.mounted_audio_path.is_some() && policy.audio_allowed;
                if p.verified && (policy.visuals_allowed || (mounted_audio && p.descriptor.audio_layer.is_none())) {
                    unique.insert(p.descriptor.slice_sha256.clone());
                }
                if let Some(ref al) = p.descriptor.audio_layer
                    && p.audio_verified
                    && mounted_audio
                    && p.mounted_audio_path == p.cached_audio_vpk_path
                {
                    unique.insert(al.slice_sha256.clone());
                }
            }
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
        self.process_room_state_inner(None, peers, deadline)
    }

    /// Epoch-guarded version of `process_room_state` so late WS frames from a closing match
    /// session can never overwrite Match 2's peer state or sync gates.
    pub fn process_room_state_for_epoch(
        &self,
        req_epoch: u64,
        peers: &[PeerStateWire],
        deadline: Instant,
    ) -> Vec<(String, String, HeroModDescriptor)> {
        self.process_room_state_inner(Some(req_epoch), peers, deadline)
    }

    fn process_room_state_inner(
        &self,
        req_epoch: Option<u64>,
        peers: &[PeerStateWire],
        deadline: Instant,
    ) -> Vec<(String, String, HeroModDescriptor)> {
        let mut reapply_stale = Vec::new();
        let (to_fetch, sound_gen, rotated_audio) = {
            let mut st = self.state.write().unwrap();
            if let Some(ep) = req_epoch
                && (!st.in_match || st.match_epoch != ep)
            {
                return Vec::new();
            }
            st.last_room_peers = peers.to_vec();
            if !st.settings.enabled {
                self.bank.release_match_handshake();
                return Vec::new();
            }
            let fetched = self.evaluate_room_peers_locked(&mut st, deadline, &mut reapply_stale);
            let remote_peers: Vec<&PeerStateWire> = peers
                .iter()
                .filter(|p| p.device_id != self.identity.device_id)
                .collect();
            // Arm per-hero HeroSyncGates BEFORE releasing the match handshake barrier so any
            // blocked hero visual read transitions straight into its per-hero download gate.
            if !remote_peers.is_empty() {
                // A peer can join while still publishing. Keep the existing bounded
                // deadline through empty or audio-only snapshots, without extending it.
                if remote_peers.iter().any(|p| p.mods.values().any(|m| m.has_visuals)) {
                    self.bank.release_match_handshake();
                }
                let summary: Vec<String> = remote_peers
                    .iter()
                    .map(|p| {
                        format!(
                            "{}(hero={} mods={})",
                            short_prefix(&p.device_id, 6),
                            p.confirmed_hero.as_deref().unwrap_or("?"),
                            p.mods.len()
                        )
                    })
                    .collect();
                eprintln!(
                    "[glamour-room] remote_peers=[{}] queued_downloads={} active_records={}",
                    summary.join(", "),
                    fetched.len(),
                    st.peers_by_hero.len()
                );
            }
            let stale_had_mounted_audio = st.mount_mode.as_deref() != Some("direct")
                && reapply_stale.iter().any(|slug| {
                    self.bank
                        .active_hero_state(slug)
                        .is_some_and(|state| state.files.keys().any(|k| k.starts_with("sounds/")))
                });
            let rotated = if stale_had_mounted_audio {
                self.advance_sound_gen(&mut st);
                true
            } else {
                false
            };
            (fetched, st.sound_gen, rotated)
        };
        if !reapply_stale.is_empty() {
            let unique: HashSet<String> = reapply_stale.into_iter().collect();
            for stale in &unique {
                let _ = self.reapply_hero_effective_state(stale, sound_gen);
            }
            if rotated_audio {
                self.bank.reset_audio_read_tracker();
                for other_slug in self.catalog.heroes.keys() {
                    if !unique.contains(other_slug) {
                        let _ = self.reapply_hero_audio_only(other_slug, sound_gen);
                    }
                }
            }
            self.update_crash_sentinel();
        }
        self.broadcast_snapshot();
        to_fetch
    }

    /// Recheck priority as each download finishes. Hero confirmations and the
    /// game's first model reads often arrive after the initial room snapshot.
    pub(crate) fn next_peer_download(
        &self,
        pending: &mut Vec<(String, String, HeroModDescriptor)>,
    ) -> Option<(String, String, HeroModDescriptor)> {
        let st = self.state.read().unwrap();
        if !st.settings.enabled {
            return None;
        }
        pending.retain(|(slug, peer, desc)| {
            st.peers_by_hero.get(slug).is_some_and(|record| {
                record.peer_id == *peer && record.descriptor.slice_sha256 == desc.slice_sha256
                    && (record.primary_requested || record.audio_status.is_some())
            })
        });
        let (index, _) = pending.iter().enumerate().min_by_key(|(_, (slug, peer, _))| {
            // Standalone SFX packs also arrive as primary slices. They can
            // switch live, while a model has only its first read to load.
            let record = &st.peers_by_hero[slug];
            let needs_model = record.visuals_allowed && !record.verified;
            let priority = if self.bank.has_waiting_visual_read(slug) {
                0
            } else if st.peer_confirmed_heroes.get(peer) == Some(slug) {
                1
            } else if st.roster_names_by_hero.contains_key(slug) {
                2
            } else {
                3
            };
            (!needs_model, priority)
        })?;
        Some(pending.remove(index))
    }

    pub(super) fn evaluate_room_peers_locked(
        &self,
        st: &mut MutableState,
        deadline: Instant,
        reapply_stale: &mut Vec<String>,
    ) -> Vec<(String, String, HeroModDescriptor)> {
        let mut to_fetch = Vec::new();
        // Evaluate the source we actually fetched, including when a repeated
        // room snapshot still advertises the original GameBanana URL.
        for peer in &mut st.last_room_peers {
            if let Some(hashes) = st.r2_fallbacks.get(&peer.device_id) {
                for desc in peer.mods.values_mut() {
                    super::apply_r2_origins(desc, hashes);
                }
            }
        }
        let room_peers = st.last_room_peers.clone();

        if st.settings.refresh_quarantine(crate::identity::unix_now_secs())
            && let Err(e) = self.save_settings_preserving_disk_names(st)
        {
            eprintln!("[glamour-sentinel] expiry save failed {e}");
        }
        let mut blocked = HashSet::new();
        for peer in &room_peers {
            if peer.device_id == self.identity.device_id {
                continue;
            }
            for (slug, desc) in &peer.mods {
                let policy = peer_layer_trust_policy(st, slug, &peer.device_id, desc);
                if let Some(reason) = policy.overall_blocked_reason {
                    blocked.insert((slug.clone(), desc.slice_sha256.clone(), reason.to_owned()));
                }
                if let Some(layer) = &desc.audio_layer
                    && is_hash_quarantined(&st.settings, &layer.slice_sha256)
                {
                    blocked.insert((slug.clone(), layer.slice_sha256.clone(), "Blocked: Crash Quarantine".into()));
                }
            }
        }
        if st.blocked_layers != blocked {
            for (slug, hash, reason) in &blocked {
                eprintln!("[glamour-peer] blocked hero={slug} sha={} reason={reason}", short_prefix(hash, 8));
            }
            st.blocked_layers = blocked;
        }

        // Pick one publisher per hero before touching the bank. A confirmation gives
        // priority only on that hero. Room ordering must never change the winner.
        st.peer_confirmed_heroes.clear();
        let mut winners = BTreeMap::new();
        for peer in &room_peers {
            if peer.device_id == self.identity.device_id {
                continue;
            }
            if let Some(confirmed) = &peer.confirmed_hero {
                st.peer_confirmed_heroes.insert(peer.device_id.clone(), confirmed.clone());
            }
            for (slug, desc) in &peer.mods {
                if !self.catalog.heroes.contains_key(slug) {
                    continue;
                }
                let policy = peer_layer_trust_policy(st, slug, &peer.device_id, desc);
                if policy.overall_blocked_reason == Some("Prefer Local")
                    && st.local_hero_slug.as_ref() == Some(slug)
                {
                    continue;
                }
                let rank = (
                    !policy.visuals_allowed && !policy.audio_allowed,
                    peer.confirmed_hero.as_ref() != Some(slug),
                    !is_peer_trusted(&st.settings, &peer.device_id),
                    &peer.device_id,
                );
                let winner = winners.entry(slug).or_insert((rank, peer));
                if rank < winner.0 {
                    *winner = (rank, peer);
                }
            }
        }
        st.peers_by_hero.retain(|slug, rec| {
            let keep = winners.get(slug).is_some_and(|(_, peer)| {
                peer.device_id == rec.peer_id
                    && peer.mods[slug].slice_sha256 == rec.descriptor.slice_sha256
            });
            if !keep {
                if winners.contains_key(slug) {
                    self.bank.retarget_hero_sync(slug);
                } else {
                    self.bank.complete_hero_sync(slug);
                }
                reapply_stale.push(slug.clone());
            }
            keep
        });

        // Queue confirmed and roster heroes first so background packs don't delay them.
        let mut targets = [Vec::new(), Vec::new(), Vec::new()];
        for (slug, (_, peer)) in winners {
            let priority = if peer.confirmed_hero.as_ref() == Some(slug) {
                0
            } else if st.roster_names_by_hero.contains_key(slug) {
                1
            } else {
                2
            };
            targets[priority].push((slug, peer));
        }
        for mut group in targets {
            group.sort_by_key(|(slug, peer)| {
                peer.roster_heroes.iter().position(|hero| hero == *slug).unwrap_or(usize::MAX)
            });
            for (slug, peer) in group {
                let mut desc = peer.mods[slug].clone();
                desc.display_name = sanitize_display_text(&desc.display_name, 64);
                if let Some(ref mut al) = desc.audio_layer {
                    al.display_name = sanitize_display_text(&al.display_name, 64);
                }

                let player_name = peer.confirmed_hero.as_ref()
                    .and_then(|hero| st.roster_names_by_hero.get(hero))
                    .filter(|name| !name.trim().is_empty())
                    .cloned()
                    .or_else(|| {
                        st.settings
                            .trusted_peer_names
                            .get(&peer.device_id.to_ascii_lowercase())
                            .filter(|name| !name.trim().is_empty())
                            .cloned()
                    })
                    .unwrap_or_else(|| format!("Player {}", short_prefix(&peer.device_id, 6)));

                let policy =
                    peer_layer_trust_policy(st, slug, &peer.device_id, &desc);

                if let Some(reason) = policy.overall_blocked_reason {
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
                        prev_same.as_ref().and_then(|e| e.cached_vpk_path.clone())
                    } else {
                        None
                    };
                    let same_audio_layer = prev_same.as_ref().is_some_and(|e| {
                        e.descriptor.audio_layer.as_ref().map(|a| a.slice_sha256.as_str())
                            == desc.audio_layer.as_ref().map(|a| a.slice_sha256.as_str())
                    });
                    let audio_quarantined = desc
                        .audio_layer
                        .as_ref()
                        .is_some_and(|al| is_hash_quarantined(&st.settings, &al.slice_sha256));
                    let keep_audio_verified = same_audio_layer
                        && !audio_quarantined
                        && prev_same.as_ref().is_some_and(|e| e.audio_verified);
                    let kept_audio_path = if keep_audio_verified {
                        prev_same
                            .as_ref()
                            .and_then(|e| e.cached_audio_vpk_path.clone())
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
                            primary_requested: false,
                            visuals_allowed: false,
                            missed_window: false,
                            cached_vpk_path: kept_path,
                            verified: keep_verified,
                            cached_audio_vpk_path: kept_audio_path,
                            audio_verified: keep_audio_verified,
                            mounted_audio_path: None,
                            audio_status: None,
                            audio_pending_approval: policy.audio_pending_approval,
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
                // downloads or starve `HeroSyncGate` (AGT-C2), while independently managing any
                // decoupled `audio_layer` state transitions.
                let is_direct = st.mount_mode.as_deref() == Some("direct");
                if let Some(existing) = st.peers_by_hero.get_mut(slug)
                    && existing.peer_id == peer.device_id
                    && existing.descriptor.slice_sha256 == desc.slice_sha256
                {
                    let prev_audio_sha = existing
                        .descriptor
                        .audio_layer
                        .as_ref()
                        .map(|a| a.slice_sha256.clone());
                    let next_audio_sha = desc.audio_layer.as_ref().map(|a| a.slice_sha256.clone());
                    existing.player_name = player_name;
                    existing.descriptor = desc.clone();
                    existing.audio_pending_approval = policy.audio_pending_approval;
                    if prev_audio_sha != next_audio_sha {
                        existing.cached_audio_vpk_path = None;
                        existing.audio_verified = false;
                        existing.audio_status = None;
                        reapply_stale.push(slug.clone());
                    }

                    let mut need_fetch = false;
                    // A combined slice may already be verified for audio while
                    // its model was held back pending the local pick.
                    let visuals_changed = existing.visuals_allowed != policy.visuals_allowed;
                    existing.visuals_allowed = policy.visuals_allowed;
                    if visuals_changed && !policy.visuals_allowed {
                        // Our pick can claim the model while we still need
                        // this peer's combined slice for its sound pack.
                        self.bank.complete_hero_sync(slug);
                    }
                    if visuals_changed && existing.verified {
                        reapply_stale.push(slug.clone());
                    } else if visuals_changed && policy.visuals_allowed && !is_direct
                        && !self.bank.was_hero_visual_read(slug)
                        && matches!(existing.status.as_str(), "Downloading" | "Verifying")
                    {
                        self.bank.begin_hero_sync(slug, deadline);
                    }
                    let primary_requested = existing.primary_requested;
                    existing.primary_requested = policy.wants_primary;
                    if policy.wants_primary {
                        if primary_requested && !(visuals_changed && existing.verified)
                            && (is_terminal_or_inflight_peer_status(&existing.status)
                                || (policy.cache_only_skin && existing.verified && existing.status == "Prefer Local"))
                        {
                            // Keep existing terminal or in-flight status intact.
                        } else if existing.verified
                            && existing
                                .cached_vpk_path
                                .as_ref()
                                .is_some_and(|p| p.exists())
                        {
                            let already_read = policy.visuals_allowed
                                && self.bank.was_hero_visual_read(slug);
                            existing.missed_window = !is_direct && already_read;
                            existing.status = if policy.cache_only_skin {
                                "Prefer Local".into()
                            } else if is_direct {
                                STATIC_MODE_NEEDS_WINFSP.into()
                            } else if already_read {
                                "Vanilla fallback".into()
                            } else {
                                "Loaded".into()
                            };
                            reapply_stale.push(slug.clone());
                        } else {
                            let primary_cached =
                                self.cached_blob_path(&desc.slice_sha256).exists();
                            existing.status = if primary_cached {
                                "Verifying".into()
                            } else {
                                "Downloading".into()
                            };
                            existing.missed_window = false;
                            if policy.visuals_allowed {
                                self.bank.begin_hero_sync(slug, deadline);
                            }
                            need_fetch = true;
                        }
                    }

                    if let Some(ref al) = desc.audio_layer {
                        if policy.wants_audio_layer {
                            if existing.audio_verified
                                && existing
                                    .cached_audio_vpk_path
                                    .as_ref()
                                    .is_some_and(|p| p.exists())
                            {
                                if existing.audio_status.as_deref() != Some("Loaded") {
                                    existing.audio_status = Some("Loaded".into());
                                    reapply_stale.push(slug.clone());
                                }
                            } else if !existing
                                .audio_status
                                .as_deref()
                                .is_some_and(is_terminal_or_inflight_peer_status)
                            {
                                let al_status =
                                    if self.cached_blob_path(&al.slice_sha256).exists() {
                                        "Verifying"
                                    } else {
                                        "Downloading"
                                    };
                                existing.audio_status = Some(al_status.into());
                                need_fetch = true;
                            }
                            if !policy.wants_primary && let Some(status) = &existing.audio_status {
                                // Our pick can take over the skin after its first read.
                                // Keep the audio and drop the obsolete skin reload warning.
                                existing.missed_window = false;
                                existing.status = if is_direct && status == "Loaded" {
                                    STATIC_MODE_NEEDS_WINFSP.into()
                                } else {
                                    status.clone()
                                };
                            }
                        } else if matches!(existing.audio_status.as_deref(), Some("Downloading" | "Verifying" | "Loaded")) {
                            // A queued layer can be skipped when policy changes between
                            // the skin and audio stages. Allow the next approval to requeue it.
                            existing.audio_status = None;
                            if existing.audio_verified {
                                reapply_stale.push(slug.clone());
                            }
                        }
                    }

                    if need_fetch {
                        to_fetch.push((slug.clone(), peer.device_id.clone(), desc.clone()));
                    }
                    continue;
                }

                // Never populate `cached_vpk_path` or `verified` before safety + Audio CDR pass!
                let primary_cached = self.cached_blob_path(&desc.slice_sha256).exists();
                let audio_cached = desc
                    .audio_layer
                    .as_ref()
                    .is_some_and(|al| self.cached_blob_path(&al.slice_sha256).exists());
                let init_status = if policy.wants_primary {
                    if primary_cached {
                        "Verifying"
                    } else {
                        "Downloading"
                    }
                } else if audio_cached {
                    "Verifying"
                } else {
                    "Downloading"
                };
                let init_audio_status = if policy.wants_audio_layer {
                    Some(
                        if audio_cached {
                            "Verifying"
                        } else {
                            "Downloading"
                        }
                        .into(),
                    )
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
                        status: init_status.into(),
                        primary_requested: policy.wants_primary,
                        visuals_allowed: policy.visuals_allowed,
                        missed_window: false,
                        cached_vpk_path: None,
                        verified: false,
                        cached_audio_vpk_path: None,
                        audio_verified: false,
                        mounted_audio_path: None,
                        audio_status: init_audio_status,
                        audio_pending_approval: policy.audio_pending_approval,
                        mounted_in_bank: false,
                    },
                );

                if policy.visuals_allowed {
                    self.bank.begin_hero_sync(slug, deadline);
                } else {
                    self.bank.complete_hero_sync(slug);
                }
                to_fetch.push((slug.clone(), peer.device_id.clone(), desc.clone()));
            }
        }

        to_fetch
    }

    fn peer_sound_reader(&self, path: &Path, verified: &[u8]) -> Option<glamour_vfs::layout::PeerSoundReader> {
        let file = File::open(path).ok()?;
        let index = VpkArchive::inline_index(path, verified).ok()?;
        let handles = std::sync::Mutex::new(BTreeMap::from([(glamour_vrf::vpk::VPK_INLINE_ARCHIVE, file)]));
        let duration = self.policy.max_loop_audio_duration_secs.max(self.policy.max_audio_duration_secs);
        Some(std::sync::Arc::new(move |key, slot| {
            let raw = index.read_entry_cached(key, &mut *handles.lock().ok()?).ok()?;
            let limit = glamour_vrf::sound_switch::max_sound_slot_payload_bytes(slot);
            glamour_safety::audio_cdr::disarm_vsnd_bytes(&raw, limit, duration).ok()
        }))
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
        self.apply_downloaded_peer_mod_inner(None, None, None, hero_slug, expected_sha256, raw_vpk_bytes, false)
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
            false,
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

    #[allow(clippy::too_many_arguments)]
    fn apply_downloaded_peer_mod_inner(
        &self,
        req_epoch: Option<u64>,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        expected_sha256: &str,
        raw_vpk_bytes: &[u8],
        cached: bool,
    ) -> Result<bool> {
        // Early staleness guard BEFORE arming HeroSyncGateGuard so a stale Match 1 worker
        // cannot accidentally release Match 2's active sync gate.
        let sync_token = {
            let st = self.state.read().unwrap();
            if !Self::matches_epoch_and_peer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug)
            {
                return Ok(false);
            }
            self.bank.current_sync_token(hero_slug)
        };

        let mut gate_guard = HeroSyncGateGuard::new(&self.bank, hero_slug, sync_token);

        let actual = if cached { expected_sha256.to_owned() } else { sha256_hex(raw_vpk_bytes) };
        if actual != expected_sha256 {
            eprintln!(
                "[glamour-peer] blocked hero={hero_slug} reason=hash_mismatch expected={} actual={}",
                short_prefix(expected_sha256, 8),
                short_prefix(&actual, 8)
            );
            self.mark_peer_status_guarded(
                req_epoch,
                peer_id,
                descriptor_sha256,
                hero_slug,
                "Blocked: Hash Mismatch",
                false,
            );
            let _ = gate_guard.complete();
            self.broadcast_snapshot();
            return Ok(false);
        }

        let Some(hero_info) = self.catalog.get(hero_slug) else {
            return Ok(false);
        };

        let (sound_gen, next_model_gen) = {
            let st = self.state.read().unwrap();
            if !Self::matches_epoch_and_peer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug)
            {
                gate_guard.disarm();
                return Ok(false);
            }
            (st.sound_gen, self.model_target(&st, hero_slug, expected_sha256))
        };

        let visual_available = next_model_gen.is_some();
        let next_model_gen = next_model_gen.unwrap_or_default();
        let blob_path = self.cached_blob_path(expected_sha256);
        let vo_roots = self.vo_audio_roots_for(hero_info);
        let mut early = None;
        let mut early_read_flag = None;
        let result = self.prepare_layers(hero_slug, expected_sha256, raw_vpk_bytes, sound_gen, next_model_gen, cached, |files| {
            if !visual_available || files.is_empty() {
                return Ok(());
            }
            let mut st = self.state.write().unwrap();
            if !Self::matches_epoch_and_peer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug)
                || !st.settings.enabled || !st.in_match
            {
                return Ok(());
            }
            let Some(peer) = st.peers_by_hero.get(hero_slug) else { return Ok(()) };
            let policy = peer_layer_trust_policy(&st, hero_slug, &peer.peer_id, &peer.descriptor);
            if !policy.visuals_allowed || policy.overall_blocked_reason.is_some()
                || is_hash_quarantined(&st.settings, expected_sha256)
                || is_hash_quarantined(&st.settings, &peer.descriptor.slice_sha256)
            {
                return Ok(());
            }
            let already_read = self.bank.was_hero_visual_read(hero_slug);
            let label = format!("peer:{}@r{}", short_prefix(expected_sha256, 8), st.sound_gen);
            let mut next = HeroActiveState::from_files(label, st.sound_gen, files.clone());
            if let Some(active) = self.bank.active_hero_state(hero_slug)
                && active.generation == st.sound_gen
            {
                next.files.extend(active.files.into_iter().filter(|(k,_)| k.starts_with("sounds/") || k.ends_with(".vsndevts_c")));
                next.sfx_gen = active.sfx_gen;
                next.vo_gen = active.vo_gen;
            }
            let read_flag = next.visual_used.clone();
            self.bank.set_hero_state(hero_slug, next).map_err(|_| "Blocked: Corrupt VPK")?;
            early_read_flag = Some(read_flag);
            st.model_history.insert((hero_slug.into(), next_model_gen), expected_sha256.into());
            st.model_gen.insert(hero_slug.to_string(), next_model_gen);
            gate_guard.disarm();
            let missed_gate = self.bank.current_sync_token(hero_slug)
                .and_then(|token| self.bank.complete_hero_sync_if_token(hero_slug, token)).unwrap_or(false);
            let direct = st.mount_mode.as_deref() == Some("direct");
            let missed = !direct && (missed_gate || already_read);
            early = Some(missed);
            if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                p.mounted_in_bank = true;
                p.missed_window = missed;
                p.status = if direct { STATIC_MODE_NEEDS_WINFSP } else if missed { "Vanilla fallback" } else { "Loaded" }.into();
            }
            drop(st);
            self.notify_bank_mutated();
            Ok(())
        });
        let (prepared, mut vo_fallbacks, peer_vpk) = match result {
            Ok(data) => data,
            Err(reason) => {
                let _ = std::fs::remove_file(&blob_path);
                if early.is_some() {
                    eprintln!("[glamour-peer] hero={hero_slug} audio skipped {reason}");
                    self.keep_early_visuals(req_epoch, peer_id, descriptor_sha256, hero_slug, reason);
                    return Ok(true);
                }
                self.mark_peer_status_guarded(req_epoch, peer_id, descriptor_sha256, hero_slug, reason, false);
                let _ = gate_guard.complete();
                self.broadcast_snapshot();
                return Ok(false);
            }
        };
        let Prepared { partial, visuals: visual_files, audio: mut prepared_audio } = prepared;
        let mut prepared_sound_gen = sound_gen;

        // Atomically verify epoch, peer identity, policy, AND `sound_gen`, then mount into
        // `VirtualVpkBank`, release the matching sync gate, and update `peers_by_hero` under a
        // single `state.write()` critical section (eliminating TOCTOU races across match transitions).
        //
        // When `allow_aud` mounts AFTER map load or after Deadlock has already read audio/visual
        // slots for this hero, rotate `sound_gen` so `soundsystem.dll` switches away from cached
        // vanilla `.vsnd_c` handles without requiring a rejoin.
        const MAX_SOUND_GEN_SYNC_ATTEMPTS: usize = 8;
        let mut attempts = 0usize;
        loop {
            let need_audio_regen: Option<u8> = {
                let mut st = self.state.write().unwrap();
                if !Self::matches_epoch_and_peer(
                    &st,
                    req_epoch,
                    peer_id,
                    descriptor_sha256,
                    hero_slug,
                ) {
                    gate_guard.disarm();
                    return Ok(false);
                }
                // The pick can make a previously cache-only skin eligible
                // during validation. The matching record still owns the gate.
                gate_guard.token = self.bank.current_sync_token(hero_slug);
                gate_guard.armed = gate_guard.token.is_some();
                if !st.settings.enabled {
                    if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                        p.verified = true;
                        p.cached_vpk_path = Some(blob_path);
                        p.mounted_in_bank = false;
                        p.status = "Vanilla fallback".into();
                    }
                    let _ = gate_guard.complete();
                    drop(st);
                    self.broadcast_snapshot();
                    return Ok(false);
                }
                let Some(peer_rec) = st.peers_by_hero.get(hero_slug).cloned() else {
                    gate_guard.disarm();
                    return Ok(false);
                };
                let is_quarantined = is_hash_quarantined(
                    &st.settings,
                    &peer_rec.descriptor.slice_sha256,
                ) || is_hash_quarantined(&st.settings, expected_sha256);
                let policy = peer_layer_trust_policy(
                    &st,
                    hero_slug,
                    &peer_rec.peer_id,
                    &peer_rec.descriptor,
                );
                let blocked_reason: Option<&'static str> = if is_quarantined {
                    Some("Blocked: Crash Quarantine")
                } else {
                    policy
                        .overall_blocked_reason
                        .filter(|&reason| reason != "Hidden")
                };
                let peer_audio_layer_mounted = |p: &ActivePeerRecord| {
                    policy.audio_allowed
                        && p.descriptor.audio_layer.is_some()
                        && p.audio_verified
                        && p.audio_status.as_deref() == Some("Loaded")
                };
                if let Some(reason) = blocked_reason {
                    if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                        if !is_quarantined {
                            p.verified = true;
                            p.cached_vpk_path = Some(blob_path);
                        }
                        p.mounted_in_bank = peer_audio_layer_mounted(p);
                        p.missed_window = false;
                        p.status = reason.into();
                        p.audio_pending_approval = policy.audio_pending_approval;
                    }
                    let _ = gate_guard.complete();
                    drop(st);
                    self.broadcast_snapshot();
                    return Ok(false);
                }

                let is_hidden = is_peer_hidden(&st.settings, &peer_rec.peer_id);
                let is_direct = st.mount_mode.as_deref() == Some("direct");
                let use_decoupled_audio = peer_rec.descriptor.audio_layer.is_some();
                let wants_visual = policy.visuals_allowed && !visual_files.is_empty();
                let allow_vis = visual_available && wants_visual;
                let visual_deferred = wants_visual && !visual_available;
                let allow_aud =
                    !use_decoupled_audio && policy.audio_allowed && !prepared_audio.is_empty();
                let mut wanted = self.audio_selection(&st);
                wanted.insert(hero_slug.into(), expected_sha256.into());
                let target_mount_sg = if allow_aud { self.sound_target(&st, &wanted) } else { st.sound_gen };

                if allow_aud && prepared_sound_gen != target_mount_sg
                    && vo_fallbacks.is_empty()
                    && retarget_static_audio(hero_slug, target_mount_sg, &mut prepared_audio)
                {
                    prepared_sound_gen = target_mount_sg;
                }
                if allow_aud && prepared_sound_gen != target_mount_sg {
                    if attempts < MAX_SOUND_GEN_SYNC_ATTEMPTS {
                        Some(target_mount_sg)
                    } else {
                        // Exhausted retries under sustained concurrent `sound_gen` contention:
                        // never mount audio keyed to a stale generation.
                        if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                            p.verified = true;
                            p.cached_vpk_path = Some(blob_path);
                            p.mounted_in_bank = peer_audio_layer_mounted(p);
                            p.status = "Vanilla fallback".into();
                            p.audio_pending_approval = policy.audio_pending_approval;
                        }
                        let _ = gate_guard.complete();
                        drop(st);
                        self.broadcast_snapshot();
                        return Ok(false);
                    }
                } else if !allow_vis && !allow_aud {
                    if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                        p.verified = true;
                        p.cached_vpk_path = Some(blob_path);
                        p.mounted_in_bank = peer_audio_layer_mounted(p);
                        p.missed_window = false;
                        p.audio_pending_approval = policy.audio_pending_approval;
                        p.status = if is_hidden {
                            "Hidden".into()
                        } else if policy.cache_only_skin {
                            "Prefer Local".into()
                        } else if visual_deferred {
                            "Vanilla fallback".into()
                        } else {
                            "Loaded".into()
                        };
                    }
                    let _ = gate_guard.complete();
                    drop(st);
                    self.broadcast_snapshot();
                    return Ok(true);
                } else {
                    let rotated_to_sg = (target_mount_sg != st.sound_gen).then_some(target_mount_sg);
                    if allow_aud {
                        self.record_sound(&mut st, target_mount_sg, wanted);
                        if let Some(reader) = self.peer_sound_reader(&blob_path, raw_vpk_bytes) {
                            self.bank.register_peer_audio_source(hero_slug, reader);
                        }
                    }
                    let mount_sound_gen = st.sound_gen;
                    debug_assert!(!allow_aud || prepared_sound_gen == mount_sound_gen);
                    if allow_vis {
                        st.model_history.insert((hero_slug.into(), next_model_gen), expected_sha256.into());
                        st.model_gen.insert(hero_slug.to_string(), next_model_gen);
                    }
                    if allow_aud && !vo_fallbacks.is_empty() {
                        self.bank
                            .register_vanilla_fallbacks(hero_slug, &vo_fallbacks);
                    }
                    let mut final_files = BTreeMap::new();
                    if allow_vis && (early.is_none() || !allow_aud) {
                        final_files.extend(visual_files);
                    }
                    if allow_aud {
                        final_files.extend(prepared_audio);
                    }
                    let wants_decoupled_audio =
                        use_decoupled_audio && peer_rec.audio_verified && policy.audio_allowed;
                    let use_local_audio = policy.local_audio
                        || (!peer_rec.descriptor.has_audio && !use_decoupled_audio);
                    // A skin may finish after a mute, a pick, or a change of audio pack.
                    // Preserve only the source that is still selected.
                    let preserve_audio = match &peer_rec.mounted_audio_path {
                        Some(path) => wants_decoupled_audio
                            && peer_rec.cached_audio_vpk_path.as_ref() == Some(path),
                        None => use_local_audio,
                    };
                    let mut preserved_audio = false;
                    let label =
                        format!("peer:{}@r{mount_sound_gen}", short_prefix(expected_sha256, 8));
                    // Sample `already_read` BEFORE publishing `set_hero_state` and waking parked
                    // VFS readers via `gate_guard.complete()`, so a reader unblocked by `complete()`
                    // that immediately serves the newly mounted modded bytes cannot set
                    // `was_hero_visual_read(hero_slug) = true` and falsely mark the peer missed.
                    let already_read = allow_vis && self.bank.was_hero_visual_read(hero_slug);
                    let mounted = if allow_vis && (early.is_none() || !allow_aud) {
                        let mut next = HeroActiveState::from_files(label, mount_sound_gen, final_files);
                        // Reads served between the two stages still count for this peer.
                        if let Some(flag) = &early_read_flag {
                            next.visual_used = flag.clone();
                        }
                        if preserve_audio
                            && rotated_to_sg.is_none()
                            && let Some(active) = self.bank.active_hero_state(hero_slug)
                            && active.generation == mount_sound_gen
                        {
                            for (k, v) in active.files {
                                if k.starts_with("sounds/") || k.ends_with(".vsndevts_c") {
                                    next.files.insert(k, v);
                                    preserved_audio = true;
                                }
                            }
                            next.sfx_gen = active.sfx_gen;
                            next.vo_gen = active.vo_gen;
                        }
                        self.bank.set_hero_state(hero_slug, next)
                    } else {
                        self.bank.replace_hero_audio_layer(hero_slug, label, mount_sound_gen, final_files)
                    };
                    if let Err(e) = mounted {
                        if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                            p.mounted_in_bank = peer_audio_layer_mounted(p);
                            p.status = "Blocked: Corrupt VPK".into();
                        }
                        let _ = gate_guard.complete();
                        drop(st);
                        self.broadcast_snapshot();
                        return Err(e.into());
                    }

                    let gate_missed = gate_guard.complete();
                    let missed = early.unwrap_or(!is_direct && allow_vis && (gate_missed || already_read));
                    let final_status = if is_hidden {
                        "Hidden"
                    } else if is_direct {
                        STATIC_MODE_NEEDS_WINFSP
                    } else if missed {
                        "Vanilla fallback"
                    } else if partial || visual_deferred {
                        "Loaded (partial)"
                    } else {
                        "Loaded"
                    };
                    let reapply_audio = !preserved_audio && (wants_decoupled_audio
                        || (use_local_audio && super::loadout::resolve_selected_audio_id(&st, hero_slug).is_some()));
                    if let Some(peer) = st.peers_by_hero.get_mut(hero_slug) {
                        if allow_aud {
                            peer.mounted_audio_path = Some(blob_path.clone());
                        } else if !preserved_audio {
                            peer.mounted_audio_path = None;
                        }
                        peer.cached_vpk_path = Some(blob_path);
                        peer.verified = true;
                        peer.mounted_in_bank = true;
                        peer.missed_window = missed;
                        peer.audio_pending_approval = policy.audio_pending_approval;
                        peer.status = final_status.into();
                    }
                    eprintln!(
                        "[glamour-peer] mounted hero={hero_slug} sha={} vis={allow_vis} aud={allow_aud} sound_gen=r{mount_sound_gen} rotated={} missed={missed} (gate_missed={gate_missed} already_read={already_read}) direct={is_direct} status={final_status:?} audio_pending={}",
                        short_prefix(expected_sha256, 8),
                        rotated_to_sg.is_some(),
                        policy.audio_pending_approval
                    );
                    drop(st);
                    if reapply_audio {
                        let _ = self.reapply_hero_audio_only(hero_slug, mount_sound_gen);
                    }
                    if let Some(new_sg) = rotated_to_sg {
                        self.bank.reset_audio_read_tracker();
                        for other_slug in self.catalog.heroes.keys() {
                            if other_slug != hero_slug {
                                let _ = self.reapply_hero_audio_only(other_slug, new_sg);
                            }
                        }
                    }
                    self.notify_bank_mutated();
                    self.update_crash_sentinel();
                    self.broadcast_snapshot();
                    return Ok(true);
                }
            };

            if let Some(target_sg) = need_audio_regen {
                attempts += 1;
                let Some(source) = peer_vpk.as_ref() else {
                    if early.is_some() {
                        self.keep_early_visuals(req_epoch, peer_id, descriptor_sha256, hero_slug, "Vanilla fallback");
                        return Ok(true);
                    }
                    self.mark_peer_status_guarded(req_epoch, peer_id, descriptor_sha256, hero_slug, "Vanilla fallback", false);
                    let _ = gate_guard.complete();
                    self.broadcast_snapshot();
                    return Ok(false);
                };
                match self.rebuild_legacy_peer_audio(
                    hero_slug, source, &vo_roots, target_sg, &mut vo_fallbacks,
                ) {
                    Ok(clean) => {
                        prepared_audio = clean;
                        prepared_sound_gen = target_sg;
                    }
                    Err(e) => {
                        if early.is_some() {
                            self.keep_early_visuals(req_epoch, peer_id, descriptor_sha256, hero_slug, "Blocked: Safety");
                            return Err(e);
                        }
                        self.mark_peer_status_guarded(
                            req_epoch,
                            peer_id,
                            descriptor_sha256,
                            hero_slug,
                            "Blocked: Safety",
                            false,
                        );
                        let _ = gate_guard.complete();
                        self.broadcast_snapshot();
                        return Err(e);
                    }
                }
            }
        }
    }

    /// The audio stage failed after the visual stage mounted. The visuals stay in the bank,
    /// so the record keeps counting as mounted for generation rotation and crash attribution.
    fn keep_early_visuals(
        &self,
        req_epoch: Option<u64>,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        reason: &str,
    ) {
        let mut st = self.state.write().unwrap();
        if Self::matches_epoch_and_peer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug)
            && let Some(p) = st.peers_by_hero.get_mut(hero_slug)
        {
            p.verified = true;
            p.mounted_in_bank = true;
            p.audio_status = Some(reason.into());
            if p.status == "Loaded" {
                p.status = "Loaded (partial)".into();
            }
        }
        drop(st);
        self.update_crash_sentinel();
        self.broadcast_snapshot();
    }

    fn matches_audio_layer(
        st: &MutableState,
        epoch: Option<u64>,
        peer: Option<&str>,
        primary: Option<&str>,
        slug: &str,
        wire_sha: &str,
    ) -> bool {
        Self::matches_epoch_and_peer(st, epoch, peer, primary, slug)
            && st.peers_by_hero.get(slug)
                .and_then(|p| p.descriptor.audio_layer.as_ref())
                .is_some_and(|layer| layer.slice_sha256.eq_ignore_ascii_case(wire_sha))
    }

    /// Validates, CDR-disarms, caches, and mounts a decoupled `audio_layer` VPK onto an active
    /// peer hero without disturbing already-mounted visuals, rotating `sound_gen` so audio takes
    /// effect immediately mid-match.
    pub fn apply_downloaded_peer_audio_layer(
        &self,
        hero_slug: &str,
        expected_audio_sha256: &str,
        raw_vpk_bytes: &[u8],
    ) -> Result<bool> {
        self.apply_downloaded_peer_audio_layer_inner(
            None,
            None,
            None,
            hero_slug,
            expected_audio_sha256,
            expected_audio_sha256,
            raw_vpk_bytes,
        )
    }

    /// Epoch- and peer-guarded version used by `SyncClient` when fetching a decoupled `audio_layer`.
    pub fn apply_downloaded_peer_audio_layer_for_epoch(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        expected_audio_sha256: &str,
        raw_vpk_bytes: &[u8],
    ) -> Result<bool> {
        self.apply_downloaded_peer_audio_layer_inner(
            Some(req_epoch),
            peer_id,
            descriptor_sha256,
            hero_slug,
            expected_audio_sha256,
            expected_audio_sha256,
            raw_vpk_bytes,
        )
    }

    // The advertised digest covers the wire bundle, which can differ from the decoded VPK.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_downloaded_peer_audio_layer_inner(
        &self,
        req_epoch: Option<u64>,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        wire_audio_sha: &str,
        expected_audio_sha256: &str,
        raw_vpk_bytes: &[u8],
    ) -> Result<bool> {
        let sound_gen = {
            let st = self.state.read().unwrap();
            if !Self::matches_audio_layer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug, wire_audio_sha)
            {
                return Ok(false);
            }
            st.sound_gen
        };

        let actual = sha256_hex(raw_vpk_bytes);
        if actual != expected_audio_sha256 {
            eprintln!(
                "[glamour-peer] blocked audio_layer hero={hero_slug} reason=hash_mismatch expected={} actual={}",
                short_prefix(expected_audio_sha256, 8),
                short_prefix(&actual, 8)
            );
            self.mark_peer_audio_status_guarded(
                req_epoch,
                peer_id,
                descriptor_sha256,
                hero_slug,
                wire_audio_sha,
                "Blocked: Hash Mismatch",
            );
            self.broadcast_snapshot();
            return Ok(false);
        }

        let audio_vpk = match VpkArchive::open_untrusted_inline_from_bytes(
            raw_vpk_bytes.to_vec(),
            MAX_UNTRUSTED_VPK_BYTES,
        ) {
            Ok(v) => v,
            Err(e) => {
                eprintln!(
                    "[glamour-peer] blocked audio_layer hero={hero_slug} sha={} reason=corrupt_vpk err={e}",
                    short_prefix(expected_audio_sha256, 8)
                );
                let _ = std::fs::remove_file(self.cached_blob_path(expected_audio_sha256));
                self.mark_peer_audio_status_guarded(
                    req_epoch,
                    peer_id,
                    descriptor_sha256,
                    hero_slug,
                    wire_audio_sha,
                    "Blocked: Corrupt VPK",
                );
                self.broadcast_snapshot();
                return Ok(false);
            }
        };

        let Some(hero_info) = self.catalog.get(hero_slug) else {
            return Ok(false);
        };

        // Extract ONLY audio (VO + ability SFX) — any visual files smuggled into an audio layer
        // are ignored and never mounted.
        let mut check_files = BTreeMap::new();
        let mut stock_sound_lookup = BTreeMap::new();
        let mut raw_audio_files = BTreeMap::new();
        let mut vo_fallbacks = BTreeMap::new();
        let mut remap_error: Option<String> = None;

        let vo_roots = self.vo_audio_roots_for(hero_info);
        if vo_roots.vo_soundevents_c.is_some() || vo_roots.hero_soundevents_c.is_some() {
            match remap_hero_mod(&self.stock, &audio_vpk, &vo_roots, sound_gen) {
                Ok(b) => {
                    check_files.extend(b.files.clone());
                    vo_fallbacks.extend(b.slot_stock_fallbacks);
                    raw_audio_files.extend(b.files);
                }
                Err(e) => {
                    eprintln!("[glamour-peer] audio_layer VO remap error for {hero_slug}: {e}");
                    remap_error = Some(format!("VO remap failed: {e}"));
                }
            }
        }
        if let Some(plan) = self.sound_plans.get(hero_slug) {
            match plan.materialize_mod_overrides(sound_gen, &audio_vpk) {
                Ok((files, _)) => {
                    stock_sound_lookup = plan.stock_sound_lookup(sound_gen, &files);
                    check_files.extend(files.clone());
                    raw_audio_files.extend(files);
                }
                Err(e) => {
                    eprintln!("[glamour-peer] audio_layer SFX remap error for {hero_slug}: {e}");
                    if remap_error.is_none() {
                        remap_error = Some(format!("SFX remap failed: {e}"));
                    }
                }
            }
        }

        if remap_error.is_some() || check_files.is_empty() {
            let _ = std::fs::remove_file(self.cached_blob_path(expected_audio_sha256));
            self.mark_peer_audio_status_guarded(
                req_epoch,
                peer_id,
                descriptor_sha256,
                hero_slug,
                wire_audio_sha,
                "Blocked: Corrupt VPK",
            );
            self.broadcast_snapshot();
            return Ok(false);
        }

        let report = validate_hero_files(
            &self.policy,
            &check_files,
            None,
            Some(&self.stock),
            Some(&stock_sound_lookup),
        );
        if !report.passed {
            eprintln!(
                "[glamour-peer] blocked audio_layer hero={hero_slug} sha={} reason=safety violations={:?}",
                short_prefix(expected_audio_sha256, 8),
                report.violations
            );
            let _ = std::fs::remove_file(self.cached_blob_path(expected_audio_sha256));
            self.mark_peer_audio_status_guarded(
                req_epoch,
                peer_id,
                descriptor_sha256,
                hero_slug,
                wire_audio_sha,
                "Blocked: Safety",
            );
            self.broadcast_snapshot();
            return Ok(false);
        }

        let mut prepared_sound_gen = sound_gen;
        let mut prepared_audio = match self.disarm_peer_audio_map(raw_audio_files) {
            Ok(clean) => clean,
            Err(_) => {
                let _ = std::fs::remove_file(self.cached_blob_path(expected_audio_sha256));
                self.mark_peer_audio_status_guarded(
                    req_epoch,
                    peer_id,
                    descriptor_sha256,
                    hero_slug,
                    wire_audio_sha,
                    "Blocked: Safety",
                );
                self.broadcast_snapshot();
                return Ok(false);
            }
        };

        // Persist verified audio layer blob into `blobs/` ONLY AFTER safety + Audio CDR pass.
        let blob_path = self.cached_blob_path(expected_audio_sha256);
        if let Some(parent) = blob_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existing_blob_valid = blob_path.is_file()
            && std::fs::read(&blob_path)
                .ok()
                .is_some_and(|existing| sha256_hex(&existing) == expected_audio_sha256);
        if !existing_blob_valid {
            let seq = PEER_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = blob_path.with_file_name(format!(
                "{expected_audio_sha256}.vpk.tmp.{}.{seq}",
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
        self.enforce_cache_cap_protecting(Some(&blob_path));

        const MAX_SOUND_GEN_SYNC_ATTEMPTS: usize = 8;
        let mut attempts = 0usize;
        loop {
            let need_audio_regen: Option<u8> = {
                let mut st = self.state.write().unwrap();
                if !Self::matches_audio_layer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug, wire_audio_sha) {
                    return Ok(false);
                }
                if !st.settings.enabled {
                    if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                        p.cached_audio_vpk_path = Some(blob_path);
                        p.audio_verified = true;
                        p.audio_status = Some("Vanilla fallback".into());
                    }
                    drop(st);
                    self.broadcast_snapshot();
                    return Ok(false);
                }
                let Some(peer_rec) = st.peers_by_hero.get(hero_slug).cloned() else {
                    return Ok(false);
                };
                let Some(ref al) = peer_rec.descriptor.audio_layer else {
                    return Ok(false);
                };
                let is_quarantined = is_hash_quarantined(&st.settings, &al.slice_sha256)
                    || is_hash_quarantined(&st.settings, expected_audio_sha256);
                let policy = peer_layer_trust_policy(
                    &st,
                    hero_slug,
                    &peer_rec.peer_id,
                    &peer_rec.descriptor,
                );
                if is_quarantined || !policy.audio_allowed {
                    if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                        if !is_quarantined {
                            p.cached_audio_vpk_path = Some(blob_path);
                            p.audio_verified = true;
                        }
                        p.audio_pending_approval = policy.audio_pending_approval;
                        p.audio_status = if is_quarantined {
                            Some("Blocked: Crash Quarantine".into())
                        } else {
                            None
                        };
                    }
                    drop(st);
                    self.broadcast_snapshot();
                    return Ok(false);
                }

                let is_direct = st.mount_mode.as_deref() == Some("direct");
                let mut wanted = self.audio_selection(&st);
                wanted.insert(hero_slug.into(), expected_audio_sha256.into());
                let target_mount_sg = self.sound_target(&st, &wanted);

                if prepared_sound_gen != target_mount_sg
                    && vo_fallbacks.is_empty()
                    && retarget_static_audio(hero_slug, target_mount_sg, &mut prepared_audio)
                {
                    prepared_sound_gen = target_mount_sg;
                }
                if prepared_sound_gen != target_mount_sg {
                    if attempts < MAX_SOUND_GEN_SYNC_ATTEMPTS {
                        Some(target_mount_sg)
                    } else {
                        if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                            p.cached_audio_vpk_path = Some(blob_path);
                            p.audio_verified = true;
                            p.audio_status = Some("Vanilla fallback".into());
                        }
                        drop(st);
                        self.broadcast_snapshot();
                        return Ok(false);
                    }
                } else {
                    let rotated_to_sg = (target_mount_sg != st.sound_gen).then_some(target_mount_sg);
                    self.record_sound(&mut st, target_mount_sg, wanted);
                    if let Some(reader) = self.peer_sound_reader(&blob_path, raw_vpk_bytes) {
                        self.bank.register_peer_audio_source(hero_slug, reader);
                    }
                    let mount_sound_gen = st.sound_gen;
                    debug_assert!(prepared_sound_gen == mount_sound_gen);
                    if !vo_fallbacks.is_empty() {
                        self.bank
                            .register_vanilla_fallbacks(hero_slug, &vo_fallbacks);
                    }
                    let label = format!(
                        "peer-audio:{}@r{mount_sound_gen}",
                        short_prefix(expected_audio_sha256, 8)
                    );
                    let mount_res = self.bank.replace_hero_audio_layer(
                        hero_slug,
                        label,
                        mount_sound_gen,
                        prepared_audio,
                    );
                    if let Err(e) = mount_res {
                        if let Some(p) = st.peers_by_hero.get_mut(hero_slug) {
                            p.audio_status = Some("Blocked: Corrupt VPK".into());
                        }
                        drop(st);
                        self.broadcast_snapshot();
                        return Err(e.into());
                    }

                    let is_hidden = is_peer_hidden(&st.settings, &peer_rec.peer_id);
                    if let Some(peer) = st.peers_by_hero.get_mut(hero_slug) {
                        peer.mounted_audio_path = Some(blob_path.clone());
                        peer.cached_audio_vpk_path = Some(blob_path);
                        peer.audio_verified = true;
                        peer.audio_status = Some("Loaded".into());
                        peer.audio_pending_approval = false;
                        peer.mounted_in_bank = true;
                        if !policy.wants_primary {
                            peer.status = if is_hidden {
                                "Hidden".into()
                            } else if is_direct {
                                STATIC_MODE_NEEDS_WINFSP.into()
                            } else {
                                "Loaded".into()
                            };
                        }
                    }
                    eprintln!(
                        "[glamour-peer] mounted audio_layer hero={hero_slug} sha={} sound_gen=r{mount_sound_gen} rotated={}",
                        short_prefix(expected_audio_sha256, 8),
                        rotated_to_sg.is_some()
                    );
                    drop(st);
                    if let Some(new_sg) = rotated_to_sg {
                        self.bank.reset_audio_read_tracker();
                        for other_slug in self.catalog.heroes.keys() {
                            if other_slug != hero_slug {
                                let _ = self.reapply_hero_audio_only(other_slug, new_sg);
                            }
                        }
                    }
                    self.notify_bank_mutated();
                    self.update_crash_sentinel();
                    self.broadcast_snapshot();
                    return Ok(true);
                }
            };

            if let Some(target_sg) = need_audio_regen {
                attempts += 1;
                match self.rebuild_legacy_peer_audio(
                    hero_slug, &audio_vpk, &vo_roots, target_sg, &mut vo_fallbacks,
                ) {
                    Ok(clean) => {
                        prepared_audio = clean;
                        prepared_sound_gen = target_sg;
                    }
                    Err(e) => {
                        self.mark_peer_audio_status_guarded(
                            req_epoch,
                            peer_id,
                            descriptor_sha256,
                            hero_slug,
                            wire_audio_sha,
                            "Blocked: Safety",
                        );
                        self.broadcast_snapshot();
                        return Err(e);
                    }
                }
            }
        }
    }

    /// Marks a decoupled `audio_layer` download as failed without disturbing an already-loaded
    /// primary GameBanana skin.
    pub fn mark_peer_audio_download_failed_for_epoch(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        wire_audio_sha: &str,
        reason: &str,
    ) {
        if self.mark_peer_audio_status_guarded(
            Some(req_epoch),
            peer_id,
            descriptor_sha256,
            hero_slug,
            wire_audio_sha,
            reason,
        ) {
            self.broadcast_snapshot();
        }
    }

    fn mark_peer_audio_status_guarded(
        &self,
        req_epoch: Option<u64>,
        peer_id: Option<&str>,
        descriptor_sha256: Option<&str>,
        hero_slug: &str,
        wire_audio_sha: &str,
        status: &str,
    ) -> bool {
        let mut st = self.state.write().unwrap();
        if !Self::matches_audio_layer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug, wire_audio_sha) {
            return false;
        }
        if let Some(peer) = st.peers_by_hero.get(hero_slug) {
            let policy = peer_layer_trust_policy(&st, hero_slug, &peer.peer_id, &peer.descriptor);
            let peer = st.peers_by_hero.get_mut(hero_slug).unwrap();
            peer.audio_status = Some(status.to_string());
            peer.audio_pending_approval = policy.audio_pending_approval;
            if !policy.wants_primary {
                peer.status = status.to_string();
                peer.missed_window = false;
                peer.mounted_in_bank = false;
            }
            return true;
        }
        false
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
        let token = self.bank.current_sync_token(hero_slug);
        let updated = self.mark_peer_status_guarded(
            req_epoch,
            peer_id,
            descriptor_sha256,
            hero_slug,
            reason,
            false,
        );
        if updated || req_epoch.is_none() {
            if let Some(token) = token {
                self.bank.complete_hero_sync_if_token(hero_slug, token);
            }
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
            // Preserve `mounted_in_bank` when an independent decoupled audio_layer is mounted.
            peer.mounted_in_bank = peer.descriptor.audio_layer.is_some()
                && peer.audio_verified
                && peer.audio_status.as_deref() == Some("Loaded");
            self.bank.complete_hero_sync(hero_slug);
            return true;
        }
        false
    }

    /// Returns policy-allowed unconfirmed remote peer mods targeting `hero_slug` during an active
    /// match map load so a background task can safely pre-download and cache verified blobs on disk
    /// WITHOUT mounting them onto unconfirmed heroes or blocking `read_chunk`.
    pub fn unconfirmed_peer_mods_for_hero(
        &self,
        hero_slug: &str,
    ) -> Vec<(u64, String, HeroModDescriptor)> {
        let norm_slug = normalize_hero_slug(hero_slug);
        if norm_slug.is_empty() || !self.catalog.heroes.contains_key(&norm_slug) {
            return Vec::new();
        }
        let st = self.state.read().unwrap();
        if !st.in_match
            || st.in_hideout_during_match
            || !st.settings.enabled
            || st.mount_mode.as_deref() == Some("direct")
            || st.current_map.as_deref().is_none_or(|m| m == "dl_hideout")
            || st.local_hero_slug.as_deref() == Some(norm_slug.as_str())
            || st.settings.prefers_local_for(&norm_slug)
        {
            return Vec::new();
        }

        let mut out = Vec::new();
        let mut seen_hashes = HashSet::new();
        for peer in &st.last_room_peers {
            if peer.device_id == self.identity.device_id || peer.confirmed_hero.is_some() {
                continue;
            }
            if st.settings.hidden_peers.contains(&peer.device_id) {
                continue;
            }
            let Some(desc) = peer.mods.get(&norm_slug) else {
                continue;
            };
            let policy =
                peer_layer_trust_policy(&st, &norm_slug, &peer.device_id, desc);
            if !policy.wants_primary {
                continue;
            }
            if st.peers_by_hero.get(&norm_slug).is_some_and(|rec| {
                rec.peer_id == peer.device_id
                    && rec.descriptor.slice_sha256.eq_ignore_ascii_case(&desc.slice_sha256)
            }) {
                continue;
            }
            let sha_low = desc.slice_sha256.to_ascii_lowercase();
            if !seen_hashes.insert(sha_low.clone()) || self.cached_blob_path(&sha_low).exists() {
                continue;
            }
            out.push((st.match_epoch, peer.device_id.clone(), desc.clone()));
        }
        out
    }

    /// Validates an untrusted peer VPK in memory (SHA-256 + VPK parse + remap + safety validator +
    /// Audio CDR) and persists ONLY verified bytes to `cache_dir/blobs/<sha256>.vpk` WITHOUT
    /// mounting anything into `VirtualVpkBank`, mutating `peers_by_hero`, or touching sync gates.
    pub fn validate_and_cache_peer_blob_only(
        &self,
        hero_slug: &str,
        expected_sha256: &str,
        raw_vpk_bytes: &[u8],
    ) -> Result<bool> {
        if sha256_hex(raw_vpk_bytes) != expected_sha256 {
            return Ok(false);
        }
        self.prepare_unmounted(hero_slug, expected_sha256, raw_vpk_bytes, false)
    }

    pub(crate) fn warm_cached_peer(&self, slug: &str, sha: &str) {
        if let Some(bytes) = self.read_verified_blob(sha) {
            let _ = self.prepare_unmounted(slug, sha, &bytes, true);
        }
    }

    fn prepare_unmounted(&self, hero_slug: &str, expected_sha256: &str, raw_vpk_bytes: &[u8], cached: bool) -> Result<bool> {
        let (sg, mg) = {
            let st = self.state.read().unwrap();
            (st.sound_gen, self.model_target(&st, hero_slug, expected_sha256).unwrap_or_default())
        };
        if let Err(reason) = self.prepare_layers(hero_slug, expected_sha256, raw_vpk_bytes, sg, mg, cached, |_| Ok(())) {
            eprintln!("[glamour-prefetch] hero={hero_slug} {reason}");
            return Ok(false);
        }
        eprintln!(
            "[glamour-prefetch] cached verified unconfirmed blob hero={hero_slug} sha={} ({} bytes, not mounted)",
            short_prefix(expected_sha256, 8),
            raw_vpk_bytes.len()
        );
        Ok(true)
    }

    pub(super) fn enforce_cache_cap(&self) {
        self.enforce_cache_cap_protecting(None);
    }

    fn enforce_cache_cap_protecting(&self, extra_protected: Option<&Path>) {
        let cap_bytes = self
            .state
            .read()
            .unwrap()
            .settings
            .cache_cap_mb
            .saturating_mul(1024 * 1024);
        self.enforce_cache_cap_bytes_inner(cap_bytes, extra_protected);
    }

    /// Enforces a byte-level LRU cache cap over `cache_dir/blobs`, protecting any blob currently
    /// referenced by active `peers_by_hero` and pruning orphaned `derived/*.sha256` pointers.
    pub fn enforce_cache_cap_bytes(&self, cap_bytes: u64) {
        self.enforce_cache_cap_bytes_inner(cap_bytes, None);
    }

    fn enforce_cache_cap_bytes_inner(&self, cap_bytes: u64, extra_protected: Option<&Path>) {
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
                if let Some(ref audio_path) = p.cached_audio_vpk_path {
                    protected.insert(audio_path.clone());
                }
                if let Some(ref al) = p.descriptor.audio_layer {
                    protected.insert(self.cached_blob_path(&al.slice_sha256));
                }
            }
            if let Some(extra) = extra_protected {
                protected.insert(extra.to_path_buf());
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
                if name_str.contains(".tmp") || !(name_str.ends_with(".vpk") || name_str.ends_with(".prepared")) {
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

type PeerFiles = BTreeMap<String, Vec<u8>>;
const PEER_PIPELINE: u32 = glamour_vrf::remap::BANK_LAYOUT_VERSION;
const PREPARED_LIMIT: usize = 512 * 1024 * 1024;

#[derive(Clone, Default)]
struct Prepared {
    partial: bool,
    visuals: PeerFiles,
    audio: PeerFiles,
}

impl Prepared {
    fn size(&self) -> usize {
        self.visuals.values().chain(self.audio.values()).map(Vec::len).sum()
    }
}

#[derive(Default)]
pub(super) struct PreparedCache {
    entries: std::collections::VecDeque<(String, std::sync::Arc<Prepared>)>,
    verified: HashMap<PathBuf, (SystemTime, u64)>,
    scope: Option<String>,
    writer: Option<std::sync::mpsc::SyncSender<(String, std::sync::Arc<Prepared>, PathBuf)>>,
}

impl GlamourEngine {
    /// Identifies everything a prepared entry depends on besides the peer blob: the build
    /// that validated it, the safety policy and the indexed stock game files.
    fn prepared_scope(&self) -> String {
        use sha2::Digest;
        let mut cache = self.prepared.lock().unwrap();
        if let Some(scope) = &cache.scope {
            return scope.clone();
        }
        let mut hasher = sha2::Sha256::new();
        hasher.update(env!("CARGO_PKG_VERSION"));
        hasher.update(format!("{:?}", self.policy));
        for (path, entry) in &self.stock.entries {
            hasher.update(path);
            hasher.update([0]);
            hasher.update(entry.crc32.to_le_bytes());
            hasher.update(entry.entry_length.to_le_bytes());
            hasher.update(entry.archive_index.to_le_bytes());
            hasher.update(entry.entry_offset.to_le_bytes());
        }
        let scope = crate::identity::to_hex(&hasher.finalize()[..8]);
        cache.scope = Some(scope.clone());
        scope
    }

    fn remember_prepared(&self, key: &str, data: std::sync::Arc<Prepared>) {
        if data.size() > PREPARED_LIMIT {
            return;
        }
        let mut cache = self.prepared.lock().unwrap();
        cache.entries.retain(|(k, _)| k != key);
        cache.entries.push_back((key.into(), data));
        while cache.entries.len() > 16
            || cache.entries.iter().map(|(_, p)| p.size()).sum::<usize>() > PREPARED_LIMIT
        {
            cache.entries.pop_front();
        }
    }

    fn read_prepared(&self, key: &str) -> Option<Prepared> {
        let hit = self.prepared.lock().unwrap().entries.iter()
            .find(|(k, _)| k == key).map(|(_, p)| p.clone());
        if let Some(p) = hit {
            return Some((*p).clone());
        }
        let path = self.cache_dir.join("blobs").join(key);
        if std::fs::metadata(&path).ok()?.len() > (PREPARED_LIMIT + 4 * 1024 * 1024) as u64 {
            return None;
        }
        let raw = std::fs::read(&path).ok()?;
        let (sig, body) = raw.split_at_checked(128)?;
        if !crate::identity::DeviceIdentity::verify_signature(
            &self.identity.pub_key_hex, 0, key, &sha256_hex(body), std::str::from_utf8(sig).ok()?,
        ) {
            return None;
        }
        let end = body.iter().position(|&b| b == b'\n')?;
        let index: Vec<(bool, String, usize)> = serde_json::from_slice(&body[..end]).ok()?;
        let mut bytes = &body[end + 1..];
        let mut data = Prepared::default();
        for (audio, path, size) in index {
            let (file, tail) = bytes.split_at_checked(size)?;
            bytes = tail;
            let files = if audio { &mut data.audio } else { &mut data.visuals };
            files.insert(path, file.to_vec());
        }
        if !bytes.is_empty() {
            return None;
        }
        self.touch_cached_blob(&path);
        self.remember_prepared(key, std::sync::Arc::new(data.clone()));
        Some(data)
    }

    /// Removes prepared temp files left behind by a process that died mid-write.
    fn sweep_prepared_temp_files(&self) {
        let Ok(dir) = std::fs::read_dir(self.cache_dir.join("blobs")) else { return };
        let own = std::process::id().to_string();
        for entry in dir.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let mut parts = name.rsplitn(4, '.');
            let (Some(seq), Some(pid), Some("tmp"), Some(stem)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if stem.starts_with('v') && seq.parse::<u64>().is_ok() && pid.parse::<u32>().is_ok() && pid != own {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    pub(super) fn start_prepared_writer(self: &std::sync::Arc<Self>) {
        self.sweep_prepared_temp_files();
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        self.prepared.lock().unwrap().writer = Some(tx);
        let weak = std::sync::Arc::downgrade(self);
        std::thread::spawn(move || {
            for (key, data, blob) in rx {
                let Some(engine) = weak.upgrade() else { break };
                if !blob.exists() {
                    continue;
                }
                if let Err(e) = engine.save_prepared(&key, &data) {
                    eprintln!("[glamour-peer] prepared cache write failed {e}");
                }
                engine.enforce_cache_cap_protecting(Some(&blob));
            }
        });
    }

    fn save_prepared(&self, key: &str, data: &Prepared) -> std::io::Result<()> {
        if data.size() > PREPARED_LIMIT {
            return Ok(());
        }
        let path = self.cache_dir.join("blobs").join(key);
        let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), PEER_TMP_SEQ.fetch_add(1, Ordering::Relaxed)));
        let index: Vec<_> = data.visuals.iter().map(|(p,b)| (false,p,b.len()))
            .chain(data.audio.iter().map(|(p,b)| (true,p,b.len()))).collect();
        let mut body = Vec::with_capacity(data.size() + 256 * 1024);
        serde_json::to_writer(&mut body, &index)?;
        body.push(b'\n');
        for file in data.visuals.values().chain(data.audio.values()) {
            body.extend_from_slice(file);
        }
        let (_, sig) = self.identity.sign_request_at(0, key, &sha256_hex(&body));
        let result = (|| {
            let mut f = File::create_new(&tmp)?;
            f.write_all(sig.as_bytes())?;
            f.write_all(&body)?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(tmp);
        }
        result
    }

    pub(crate) fn read_verified_blob(&self, sha: &str) -> Option<Vec<u8>> {
        let path = self.cached_blob_path(sha);
        let mut file = File::open(&path).ok()?;
        let meta = file.metadata().ok()?;
        if meta.len() > MAX_UNTRUSTED_VPK_BYTES as u64 {
            return None;
        }
        let stamp = (meta.modified().ok()?, meta.len());
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        std::io::Read::read_to_end(&mut file, &mut bytes).ok()?;
        if self.prepared.lock().unwrap().verified.get(&path) != Some(&stamp)
            && sha256_hex(&bytes) != sha
        {
            return None;
        }
        if file.metadata().ok()?.modified().ok()? != stamp.0 || bytes.len() as u64 != stamp.1 {
            return None;
        }
        let mut cache = self.prepared.lock().unwrap();
        if cache.verified.len() >= 256 {
            cache.verified.clear();
        }
        cache.verified.insert(path, stamp);
        Some(bytes)
    }
}

type PreparedLayers = (Prepared, BTreeMap<String, String>, Option<VpkArchive>);

impl GlamourEngine {
    pub(crate) fn apply_cached_peer(&self, epoch: u64, peer: Option<&str>, descriptor: &str, slug: &str, sha: &str) -> Option<Result<bool>> {
        let bytes = self.read_verified_blob(sha)?;
        Some(self.apply_downloaded_peer_mod_inner(Some(epoch), peer, Some(descriptor), slug, sha, &bytes, true))
    }

    fn persist_peer(&self, expected_sha256: &str, raw_vpk_bytes: &[u8]) -> Result<()> {
        let blob_path = self.cached_blob_path(expected_sha256);
        if let Some(parent) = blob_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existing_valid = self.read_verified_blob(expected_sha256).is_some();
        if !existing_valid {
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
        self.enforce_cache_cap_protecting(Some(&blob_path));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_layers(
        &self, slug: &str, sha: &str, bytes: &[u8], sg: u8, mg: u8, cached: bool,
        mount: impl FnOnce(&PeerFiles) -> std::result::Result<(), &'static str>,
    ) -> std::result::Result<PreparedLayers, &'static str> {
        const CORRUPT: &str = "Blocked: Corrupt VPK";
        const UNSAFE: &str = "Blocked: Safety";
        let hero = self.catalog.get(slug).ok_or(CORRUPT)?;
        let key = format!("v{PEER_PIPELINE}-{}-{sha}-{}-{mg}.prepared", self.prepared_scope(), hero.slug);
        if let Some(mut data) = self.read_prepared(&key) {
            mount(&data.visuals)?;
            retarget_static_audio(slug, sg, &mut data.audio);
            if !cached {
                self.persist_peer(sha, bytes).map_err(|_| "Vanilla fallback")?;
            }
            return Ok((data, BTreeMap::new(), None));
        }
        let corrupt = |stage: &str, error: &dyn std::fmt::Display| {
            eprintln!("[glamour-peer] hero={slug} {stage} failed: {error}");
            CORRUPT
        };
        let vpk = VpkArchive::open_untrusted_inline_from_slice(bytes, MAX_UNTRUSTED_VPK_BYTES)
            .map_err(|e| corrupt("parse", &e))?;
        let bundle = glamour_vrf::remap::remap_with_catalog(&self.stock, &vpk, &self.visual_only_roots_for(hero), mg, Some(&self.catalog))
            .map_err(|e| corrupt("visual remap", &e))?;
        let partial = !bundle.dropped_visuals.is_empty();
        if partial {
            eprintln!("[glamour-peer] hero={slug} visual slots exceeded {:?}", bundle.dropped_visuals);
        }
        let visuals = bundle.files;
        let stock = hero.roots.model_vmdl_c.as_deref().and_then(|p| self.stock.read_entry(p).ok());
        let report = validate_hero_files(&self.policy, &visuals, stock.as_deref(), Some(&self.stock), None);
        if !report.passed {
            eprintln!("[glamour-peer] hero={slug} visual violations={:?}", report.violations);
            return Err(UNSAFE);
        }
        mount(&visuals)?;
        let vo = remap_hero_mod(&self.stock, &vpk, &self.vo_audio_roots_for(hero), sg)
            .map_err(|e| corrupt("voice remap", &e))?;
        let mut audio = vo.files;
        let mut lookup = BTreeMap::new();
        if let Some(plan) = self.sound_plans.get(slug) {
            let (files, _) = plan.materialize_mod_overrides(sg, &vpk).map_err(|e| corrupt("sound remap", &e))?;
            lookup = plan.stock_sound_lookup(sg, &files);
            audio.extend(files);
        }
        if audio.is_empty() && visuals.is_empty() {
            return Err(CORRUPT);
        }
        if audio.values().map(Vec::len).sum::<usize>() > self.policy.max_bundle_bytes.saturating_sub(report.total_bytes) {
            return Err(UNSAFE);
        }
        let report = validate_hero_files(&self.policy, &audio, None, Some(&self.stock), Some(&lookup));
        if !report.passed {
            eprintln!("[glamour-peer] hero={slug} audio violations={:?}", report.violations);
            return Err(UNSAFE);
        }
        let audio = self.disarm_peer_audio_map(audio).map_err(|_| UNSAFE)?;
        if !cached {
            self.persist_peer(sha, bytes).map_err(|_| "Vanilla fallback")?;
        }
        let data = Prepared { partial, visuals, audio };
        if !partial && vo.slot_stock_fallbacks.is_empty() && data.audio.keys().all(|p| p.ends_with(".vsnd_c")) {
            let prepared = std::sync::Arc::new(data.clone());
            self.remember_prepared(&key, prepared.clone());
            if let Some(writer) = &self.prepared.lock().unwrap().writer
                && writer.try_send((key, prepared, self.cached_blob_path(sha))).is_err()
            {
                eprintln!("[glamour-peer] hero={slug} prepared disk queue full");
            }
        }
        Ok((data, vo.slot_stock_fallbacks, Some(vpk)))
    }
}
