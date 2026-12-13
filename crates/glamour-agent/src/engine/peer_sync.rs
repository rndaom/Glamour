//! Match lifecycle hooks, multiplayer peer evaluation, LRU blob cache, and peer VPK validation/mounting.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use glamour_safety::validator::{sanitize_display_text, validate_hero_files};
use glamour_vfs::layout::{HeroActiveState, VirtualVpkBank};
use glamour_vrf::remap::{HeroRootPaths, NUM_MODEL_ROTATING_GENS, NUM_VO_ROTATING_GENS, remap_hero_mod};
use glamour_vrf::vpk::{MAX_UNTRUSTED_VPK_BYTES, VpkArchive};

use crate::Result;
use crate::config::{
    AudioLayerDescriptor, GlamourSettings, HeroModDescriptor, PeerStateWire, RosterPlayerReport,
};
use crate::identity::{sha256_hex, short_prefix};

use super::{
    ActivePeerRecord, GlamourEngine, MutableState, NUM_ROTATING_GENS, advance_sound_gen,
    normalize_hero_slug,
};

pub(super) const STATIC_MODE_NEEDS_WINFSP: &str = "Static Mode (Needs WinFsp)";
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

            let mut bumped = if muted.is_some() {
                advance_sound_gen(&mut st);
                true
            } else {
                false
            };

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
            if !bumped && need_cached_audio_rotation {
                advance_sound_gen(&mut st);
                bumped = true;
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
                advance_sound_gen(&mut st);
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
            // Bump `model_gen` for any previously mounted peer heroes so back-to-back matches
            // never reuse a stale slot generation or leak Match 1 peer 3D skins into Match 2.
            let prev_peer_heroes: Vec<String> = st.peers_by_hero.iter()
                .filter(|(_, rec)| rec.mounted_in_bank && rec.verified && rec.visuals_allowed)
                .map(|(slug, _)| slug.clone())
                .collect();
            for slug in prev_peer_heroes {
                let g = st.model_gen.entry(slug).or_insert(0);
                *g = (*g + 1) % NUM_MODEL_ROTATING_GENS;
            }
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
            // Rotate sound generation once per match so every hero starts on fresh uncached audio
            // slots (except Windows direct-materialized mode, which remains pinned to r0).
            advance_sound_gen(&mut st);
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
            // Rotate `model_gen` for heroes that actually mounted peer visuals, and rotate
            // `sound_gen` when any peer mounted audio, so returning to Hideout never reuses
            // cached peer skins or peer audio slots from the match that just ended.
            let mut had_mounted_peer_audio = false;
            let prev_peer_heroes: Vec<(String, bool)> = st
                .peers_by_hero
                .iter()
                .filter(|(_, rec)| rec.mounted_in_bank)
                .map(|(slug, rec)| (slug.clone(), rec.verified && rec.visuals_allowed))
                .collect();
            for (slug, visuals) in prev_peer_heroes {
                if self.bank.active_hero_state(&slug)
                    .is_some_and(|state| state.files.keys().any(|k| k.starts_with("sounds/")))
                {
                    had_mounted_peer_audio = true;
                }
                if visuals {
                    let g = st.model_gen.entry(slug).or_insert(0);
                    *g = (*g + 1) % NUM_MODEL_ROTATING_GENS;
                }
            }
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
            if had_mounted_peer_audio {
                advance_sound_gen(&mut st);
            }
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
        *closed = true;
        if clean {
            let _ = std::fs::remove_file(self.cache_dir.join("active_peers.json"));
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
                advance_sound_gen(&mut st);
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
                        let g = st.model_gen.entry(slug.clone()).or_insert(0);
                        *g = (*g + 1) % NUM_MODEL_ROTATING_GENS;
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
        let sync_token = {
            let st = self.state.read().unwrap();
            if !Self::matches_epoch_and_peer(&st, req_epoch, peer_id, descriptor_sha256, hero_slug)
            {
                return Ok(false);
            }
            self.bank.current_sync_token(hero_slug)
        };

        let mut gate_guard = HeroSyncGateGuard::new(&self.bank, hero_slug, sync_token);

        let actual = sha256_hex(raw_vpk_bytes);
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

        // Parse strictly from in-memory bytes BEFORE touching `cache_dir/blobs/` (AGT-C1).
        let peer_vpk = match VpkArchive::open_untrusted_inline_from_bytes(
            raw_vpk_bytes.to_vec(),
            MAX_UNTRUSTED_VPK_BYTES,
        ) {
            Ok(v) => v,
            Err(e) => {
                eprintln!(
                    "[glamour-peer] blocked hero={hero_slug} sha={} reason=corrupt_vpk err={e}",
                    short_prefix(expected_sha256, 8)
                );
                let _ = std::fs::remove_file(self.cached_blob_path(expected_sha256));
                self.mark_peer_status_guarded(
                    req_epoch,
                    peer_id,
                    descriptor_sha256,
                    hero_slug,
                    "Blocked: Corrupt VPK",
                    false,
                );
                let _ = gate_guard.complete();
                self.broadcast_snapshot();
                return Ok(false);
            }
        };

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
            let cur_mg = *st.model_gen.get(hero_slug).unwrap_or(&0);
            (st.sound_gen, (cur_mg + 1) % NUM_MODEL_ROTATING_GENS)
        };

        // Always validate BOTH visuals AND audio present in the peer VPK (even if currently
        // muted/hidden) before caching to disk or marking `verified = true`, so unmuting or
        // unhiding later can never mount unvalidated or un-disarmed assets (AGT-C1).
        let mut check_files = BTreeMap::new();
        let mut stock_sound_lookup = BTreeMap::new();
        let mut remap_error: Option<String> = None;

        let visual_roots = self.visual_only_roots_for(hero_info);
        let visual_bundle = match remap_hero_mod(&self.stock, &peer_vpk, &visual_roots, next_model_gen) {
            Ok(b) => {
                check_files.extend(b.files.clone());
                Some(b)
            }
            Err(e) => {
                eprintln!("[glamour-peer] visual remap error for {hero_slug}: {e}");
                remap_error = Some(format!("visual remap failed: {e}"));
                None
            }
        };
        let vo_roots = self.vo_audio_roots_for(hero_info);
        let vo_bundle = if vo_roots.vo_soundevents_c.is_some()
            || vo_roots.hero_soundevents_c.is_some()
        {
            match remap_hero_mod(&self.stock, &peer_vpk, &vo_roots, sound_gen) {
                Ok(b) => {
                    check_files.extend(b.files.clone());
                    Some(b)
                }
                Err(e) => {
                    eprintln!("[glamour-peer] VO remap error for {hero_slug}: {e}");
                    if remap_error.is_none() {
                        remap_error = Some(format!("VO remap failed: {e}"));
                    }
                    None
                }
            }
        } else {
            None
        };
        let audio_overrides = if let Some(plan) = self.sound_plans.get(hero_slug) {
            match plan.materialize_mod_overrides(sound_gen, &peer_vpk) {
                Ok((files, _)) => {
                    stock_sound_lookup = plan.stock_sound_lookup(sound_gen, &files);
                    check_files.extend(files.clone());
                    Some(files)
                }
                Err(e) => {
                    eprintln!("[glamour-peer] SFX remap error for {hero_slug}: {e}");
                    if remap_error.is_none() {
                        remap_error = Some(format!("SFX remap failed: {e}"));
                    }
                    None
                }
            }
        } else {
            None
        };

        if remap_error.is_some() || check_files.is_empty() {
            let _ = std::fs::remove_file(self.cached_blob_path(expected_sha256));
            self.mark_peer_status_guarded(
                req_epoch,
                peer_id,
                descriptor_sha256,
                hero_slug,
                "Blocked: Corrupt VPK",
                false,
            );
            let _ = gate_guard.complete();
            self.broadcast_snapshot();
            return Ok(false);
        }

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
            eprintln!(
                "[glamour-peer] blocked hero={hero_slug} sha={} reason=safety violations={:?}",
                short_prefix(expected_sha256, 8),
                report.violations
            );
            let _ = std::fs::remove_file(self.cached_blob_path(expected_sha256));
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
            return Ok(false);
        }

        // Run Audio CDR (re-encoding untrusted MP3 bitstreams to clean canonical PCM16 and
        // stripping extraneous VRF blocks/ID3v2) on EVERY peer `.vsnd_c` (SFX + VO) BEFORE
        // persisting to `blobs/` or exposing ANY bytes to Deadlock!
        let mut raw_audio_files = BTreeMap::new();
        let mut vo_fallbacks = BTreeMap::new();
        if let Some(b) = vo_bundle {
            vo_fallbacks.extend(b.slot_stock_fallbacks);
            raw_audio_files.extend(b.files);
        }
        if let Some(a) = audio_overrides {
            raw_audio_files.extend(a);
        }
        let mut prepared_sound_gen = sound_gen;
        let mut prepared_audio = match self.disarm_peer_audio_map(raw_audio_files) {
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
                let _ = gate_guard.complete();
                self.broadcast_snapshot();
                return Ok(false);
            }
        };

        // Persist verified VPK into `blobs/` ONLY AFTER both safety validation and Audio CDR pass!
        let blob_path = self.cached_blob_path(expected_sha256);
        if let Some(parent) = blob_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existing_blob_valid = blob_path.is_file()
            && std::fs::read(&blob_path)
                .ok()
                .is_some_and(|existing| sha256_hex(&existing) == expected_sha256);
        if !existing_blob_valid {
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
                self.mark_peer_status_guarded(
                    req_epoch,
                    peer_id,
                    descriptor_sha256,
                    hero_slug,
                    "Vanilla fallback",
                    false,
                );
                self.broadcast_snapshot();
                return Err(e.into());
            }
            if let Err(e) = std::fs::rename(&tmp, &blob_path) {
                let _ = std::fs::remove_file(&tmp);
                self.mark_peer_status_guarded(
                    req_epoch,
                    peer_id,
                    descriptor_sha256,
                    hero_slug,
                    "Vanilla fallback",
                    false,
                );
                self.broadcast_snapshot();
                return Err(e.into());
            }
        } else {
            self.touch_cached_blob(&blob_path);
        }
        self.enforce_cache_cap_protecting(Some(&blob_path));

        let visual_files = visual_bundle.map(|b| b.files).unwrap_or_default();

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
                let allow_vis = policy.visuals_allowed && !visual_files.is_empty();
                let allow_aud =
                    !use_decoupled_audio && policy.audio_allowed && !prepared_audio.is_empty();
                let after_map_load = st.in_match
                    && !st.in_hideout_during_match
                    && st.current_map.as_deref().is_some_and(|m| m != "dl_hideout");
                let wants_late_audio_rotation = allow_aud
                    && !is_direct
                    && (after_map_load
                        || self.bank.was_hero_audio_read(hero_slug)
                        || self.bank.was_hero_visual_read(hero_slug));
                let target_mount_sg = if wants_late_audio_rotation {
                    (st.sound_gen + 1) % NUM_ROTATING_GENS
                } else {
                    st.sound_gen
                };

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
                        } else {
                            "Loaded".into()
                        };
                    }
                    let _ = gate_guard.complete();
                    drop(st);
                    self.broadcast_snapshot();
                    return Ok(true);
                } else {
                    let rotated_to_sg = if wants_late_audio_rotation {
                        let next_sg = advance_sound_gen(&mut st);
                        Some(next_sg)
                    } else {
                        None
                    };
                    let mount_sound_gen = st.sound_gen;
                    debug_assert!(!allow_aud || prepared_sound_gen == mount_sound_gen);
                    if allow_vis {
                        st.model_gen.insert(hero_slug.to_string(), next_model_gen);
                    }
                    if allow_aud && !vo_fallbacks.is_empty() {
                        self.bank
                            .register_vanilla_fallbacks(hero_slug, &vo_fallbacks);
                    }
                    let mut final_files = BTreeMap::new();
                    if allow_vis {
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
                    let mounted = if allow_vis {
                        let mut next = HeroActiveState::from_files(label, mount_sound_gen, final_files);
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
                    let missed = !is_direct && allow_vis && (gate_missed || already_read);
                    let final_status = if is_hidden {
                        "Hidden"
                    } else if is_direct {
                        STATIC_MODE_NEEDS_WINFSP
                    } else if missed {
                        "Vanilla fallback"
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
                match self.rebuild_legacy_peer_audio(
                    hero_slug, &peer_vpk, &vo_roots, target_sg, &mut vo_fallbacks,
                ) {
                    Ok(clean) => {
                        prepared_audio = clean;
                        prepared_sound_gen = target_sg;
                    }
                    Err(e) => {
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
                let after_map_load = st.in_match
                    && !st.in_hideout_during_match
                    && st.current_map.as_deref().is_some_and(|m| m != "dl_hideout");
                let wants_rotation = !is_direct
                    && (after_map_load
                        || self.bank.was_hero_audio_read(hero_slug)
                        || self.bank.was_hero_visual_read(hero_slug)
                        || peer_rec.mounted_in_bank
                        || peer_rec.verified);
                let target_mount_sg = if wants_rotation {
                    (st.sound_gen + 1) % NUM_ROTATING_GENS
                } else {
                    st.sound_gen
                };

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
                    let rotated_to_sg = if wants_rotation {
                        Some(advance_sound_gen(&mut st))
                    } else {
                        None
                    };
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
        let actual = sha256_hex(raw_vpk_bytes);
        if actual != expected_sha256 {
            return Ok(false);
        }
        let Ok(peer_vpk) = VpkArchive::open_untrusted_inline_from_bytes(
            raw_vpk_bytes.to_vec(),
            MAX_UNTRUSTED_VPK_BYTES,
        ) else {
            return Ok(false);
        };
        let Some(hero_info) = self.catalog.get(hero_slug) else {
            return Ok(false);
        };

        let mut check_files = BTreeMap::new();
        let mut stock_sound_lookup = BTreeMap::new();
        let mut raw_audio_files = BTreeMap::new();

        let visual_roots = self.visual_only_roots_for(hero_info);
        match remap_hero_mod(&self.stock, &peer_vpk, &visual_roots, 0) {
            Ok(b) => check_files.extend(b.files),
            Err(_) => return Ok(false),
        }
        let vo_roots = self.vo_audio_roots_for(hero_info);
        if vo_roots.vo_soundevents_c.is_some() || vo_roots.hero_soundevents_c.is_some() {
            match remap_hero_mod(&self.stock, &peer_vpk, &vo_roots, 0) {
                Ok(b) => {
                    check_files.extend(b.files.clone());
                    raw_audio_files.extend(b.files);
                }
                Err(_) => return Ok(false),
            }
        }
        if let Some(plan) = self.sound_plans.get(hero_slug) {
            match plan.materialize_mod_overrides(0, &peer_vpk) {
                Ok((files, _)) => {
                    stock_sound_lookup = plan.stock_sound_lookup(0, &files);
                    check_files.extend(files.clone());
                    raw_audio_files.extend(files);
                }
                Err(_) => return Ok(false),
            }
        }
        if check_files.is_empty() {
            return Ok(false);
        }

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
            return Ok(false);
        }
        if !raw_audio_files.is_empty() && self.disarm_peer_audio_map(raw_audio_files).is_err() {
            return Ok(false);
        }

        let blob_path = self.cached_blob_path(expected_sha256);
        if let Some(parent) = blob_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existing_valid = blob_path.is_file()
            && std::fs::read(&blob_path)
                .ok()
                .is_some_and(|existing| sha256_hex(&existing) == expected_sha256);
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
