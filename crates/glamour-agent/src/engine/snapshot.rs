//! Panorama UI state snapshot generation, settings patches, and Escape-menu UI command dispatch.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use crate::config::{
    BridgeStateSnapshot, HeroModDescriptor, MAX_CACHE_CAP_MB, MAX_DOWNLOAD_WAIT_MS,
    MIN_CACHE_CAP_MB, MIN_DOWNLOAD_WAIT_MS, SettingsPatch, UiCommand, UiGlobalPackEntry,
    UiLocalHeroEntry, UiMatchState, UiPeerEntry, is_valid_server_url,
};
use crate::identity::short_prefix;
use crate::{Error, Result};

use super::loadout::{resolve_selected_audio_id, resolve_selected_skin_id};
use super::{GlamourEngine, UiCommandEffect};

impl GlamourEngine {
    pub fn snapshot(&self) -> BridgeStateSnapshot {
        let st = self.state.read().unwrap();
        let mut local_heroes = Vec::new();

        for (slug, info) in &self.catalog.heroes {
            let mods = st.library.by_hero.get(slug);
            let installed_mods = mods
                .map(|list| list.iter().map(|m| m.to_ui()).collect())
                .unwrap_or_default();
            let active_skin_mod_id = resolve_selected_skin_id(&st, slug);
            let active_audio_mod_id = resolve_selected_audio_id(&st, slug);
            let active_mod_id = active_skin_mod_id
                .clone()
                .or_else(|| active_audio_mod_id.clone());
            local_heroes.push(UiLocalHeroEntry {
                slug: slug.clone(),
                hero_id: info.hero_id,
                display_name: info.display_name.clone(),
                portrait_image: info.portrait_image.clone(),
                installed_mods,
                active_mod_id,
                active_skin_mod_id,
                active_audio_mod_id,
                share_enabled: st.settings.is_hero_shared(slug),
                prefer_local: st.settings.prefers_local_for(slug),
            });
        }

        let mut peers: Vec<UiPeerEntry> = st
            .peers_by_hero
            .values()
            .map(|p| {
                let report_count = p
                    .descriptor
                    .report_count
                    .unwrap_or(0)
                    .saturating_add(
                        p.descriptor
                            .audio_layer
                            .as_ref()
                            .and_then(|al| al.report_count)
                            .unwrap_or(0),
                    );
                UiPeerEntry {
                    peer_id: p.peer_id.clone(),
                    hero_slug: p.hero_slug.clone(),
                    player_name: p.player_name.clone(),
                    mod_name: p.descriptor.display_name.clone(),
                    slice_sha256: p.descriptor.slice_sha256.clone(),
                    gb_mod_id: p.descriptor.gb_mod_id,
                    status: p.status.clone(),
                    hidden: super::peer_sync::is_peer_hidden(&st.settings, &p.peer_id),
                    muted: super::peer_sync::is_peer_muted(&st.settings, &p.peer_id),
                    trusted: super::peer_sync::is_peer_trusted(&st.settings, &p.peer_id),
                    nsfw: p.descriptor.nsfw,
                    missed_window: p.missed_window,
                    source: p.descriptor.source.clone(),
                    has_visuals: p.descriptor.has_visuals,
                    has_audio: p.descriptor.has_audio || p.descriptor.audio_layer.is_some(),
                    byte_size: p.descriptor.byte_size,
                    report_count,
                    audio_pending_approval: p.audio_pending_approval,
                    audio_status: match p.audio_status.as_deref() {
                        Some("Loaded") if st.mount_mode.as_deref() == Some("direct") => {
                            Some(super::peer_sync::STATIC_MODE_NEEDS_WINFSP.into())
                        }
                        _ if p.descriptor.audio_layer.as_ref().is_some_and(|layer| {
                            super::peer_sync::is_hash_quarantined(&st.settings, &layer.slice_sha256)
                        }) => Some("Blocked: Crash Quarantine".into()),
                        _ => p.audio_status.clone(),
                    },
                    audio_layer_hash: p.descriptor.audio_layer.as_ref().map(|al| al.slice_sha256.clone()),
                    audio_layer_name: p
                        .descriptor
                        .audio_layer
                        .as_ref()
                        .map(|al| al.display_name.clone()),
                    audio_layer_bytes: p.descriptor.audio_layer.as_ref().map(|al| al.byte_size),
                }
            })
            .collect();

        // Always surface connected Glamour peers in this match even when they are playing an
        // unmodded hero or haven't confirmed their hero yet, so users can Allow/Mute/Hide them.
        if st.in_match {
            let represented: HashSet<String> = peers.iter().map(|p| p.peer_id.clone()).collect();
            for rp in &st.last_room_peers {
                if rp.device_id == self.identity.device_id || represented.contains(&rp.device_id) {
                    continue;
                }
                let hero_slug = rp.confirmed_hero.clone().unwrap_or_default();
                let player_name = if !hero_slug.is_empty() {
                    st.roster_names_by_hero
                        .get(&hero_slug)
                        .filter(|name| !name.trim().is_empty())
                        .cloned()
                } else {
                    None
                }
                .or_else(|| {
                    st.settings
                        .trusted_peer_names
                        .get(&rp.device_id.to_ascii_lowercase())
                        .filter(|name| !name.trim().is_empty())
                        .cloned()
                })
                .unwrap_or_else(|| format!("Player {}", short_prefix(&rp.device_id, 6)));
                let hidden = super::peer_sync::is_peer_hidden(&st.settings, &rp.device_id);
                let status = if hidden {
                    "Hidden"
                } else if rp.confirmed_hero.is_some() {
                    "No mod"
                } else {
                    "Waiting"
                };
                peers.push(UiPeerEntry {
                    peer_id: rp.device_id.clone(),
                    hero_slug,
                    player_name,
                    mod_name: String::new(),
                    slice_sha256: String::new(),
                    gb_mod_id: None,
                    status: status.into(),
                    hidden,
                    muted: super::peer_sync::is_peer_muted(&st.settings, &rp.device_id),
                    trusted: super::peer_sync::is_peer_trusted(&st.settings, &rp.device_id),
                    nsfw: false,
                    missed_window: false,
                    source: "r2".into(),
                    has_visuals: false,
                    has_audio: false,
                    byte_size: 0,
                    report_count: 0,
                    audio_pending_approval: false,
                    audio_status: None,
                    audio_layer_hash: None,
                    audio_layer_name: None,
                    audio_layer_bytes: None,
                });
            }
        }

        let hero_id_map: BTreeMap<u32, String> = self
            .catalog
            .by_id
            .iter()
            .map(|(&id, slug)| (id, slug.clone()))
            .collect();

        let selected_pack = st.library.selected_audio_pack(&st.settings);
        let global_packs: Vec<UiGlobalPackEntry> = st
            .library
            .universal_packs
            .iter()
            .map(|pack| {
                let mut active_hero_count = 0usize;
                let mut active_skin_count = 0usize;
                let mut active_audio_count = 0usize;
                for (slug, mod_id) in &pack.hero_mods {
                    let skin_on =
                        resolve_selected_skin_id(&st, slug).as_deref() == Some(mod_id.as_str());
                    let audio_on =
                        resolve_selected_audio_id(&st, slug).as_deref() == Some(mod_id.as_str());
                    if skin_on {
                        active_skin_count += 1;
                    }
                    if audio_on {
                        active_audio_count += 1;
                    }
                    if skin_on || audio_on {
                        active_hero_count += 1;
                    }
                }
                UiGlobalPackEntry {
                    pack_id: pack.pack_id.clone(),
                    name: pack.display_name.clone(),
                    hero_count: pack.hero_mods.len(),
                    visual_hero_count: pack.visual_hero_count,
                    audio_hero_count: pack.audio_hero_count,
                    active_hero_count,
                    active_skin_count,
                    active_audio_count,
                    global_audio_active: pack.has_global_audio.then(||
                        selected_pack.is_some_and(|p| p.pack_id == pack.pack_id)
                    ),
                    has_visuals: pack.has_visuals,
                    has_audio: pack.has_audio,
                    safety_ok: pack.safety_ok,
                    unsafe_hero_count: pack.unsafe_hero_count,
                    nsfw: pack.nsfw,
                    source_kind: pack.source_kind.clone(),
                }
            })
            .collect();

        let can_quick_reload_skin = !st.in_match
            && st.is_local_server
            && st.mount_mode.as_deref() != Some("direct")
            && matches!(
                st.current_map.as_deref(),
                Some("dl_hideout" | "new_player_basics" | "hero_testing")
            );

        let mut settings_snap = st.settings.clone();
        if let Some(ref ovr) = st.server_url_override {
            settings_snap.server_url = ovr.clone();
        }

        BridgeStateSnapshot {
            connected: true,
            device_id: self.identity.device_id.clone(),
            sound_gen: st.sound_gen,
            mount_mode: st.mount_mode.clone(),
            audio_restart_pending: self.bank.audio_restart_pending(st.sound_gen)
                || st.direct_audio.as_ref().is_some_and(|ids| *ids != self.audio_selection(&st)),
            sync_progress: st.sync_progress.clone(),
            settings: settings_snap,
            local_heroes,
            global_packs,
            match_state: UiMatchState {
                in_match: st.in_match,
                match_id: st.match_id.clone(),
                local_hero_slug: st.local_hero_slug.clone(),
                current_map: st.current_map.clone(),
                can_quick_reload_skin,
                pending_skin_reload: st.pending_skin_reload,
                peers,
            },
            hero_id_map,
        }
    }

    pub fn broadcast_snapshot(&self) {
        if let Ok(json) = serde_json::to_string(&serde_json::json!({
            "type": "state_snapshot",
            "data": self.snapshot()
        })) {
            let _ = self.ui_tx.send(json);
        }
    }

    // A local slot can stop shadowing a peer even when our published loadout
    // never changes (for example when sharing is disabled for this hero).
    fn local_loadout_effect(&self, publish: UiCommandEffect) -> UiCommandEffect {
        let fetch = self.refresh_roster_and_loadout(None, Vec::new(), true);
        self.broadcast_snapshot();
        if fetch.is_empty() {
            publish
        } else {
            UiCommandEffect::from_vec(vec![publish, UiCommandEffect::FetchTrustedPeers(fetch)])
        }
    }

    /// Handles a command from the Panorama Escape menu UI.
    pub fn handle_ui_command(&self, cmd: UiCommand) -> Result<UiCommandEffect> {
        match cmd {
            UiCommand::RequestState => {
                self.broadcast_snapshot();
                Ok(UiCommandEffect::None)
            }
            UiCommand::RescanLibrary => {
                self.rescan_local_library()?;
                Ok(self.local_loadout_effect(UiCommandEffect::SyncAllLocalLoadouts))
            }
            UiCommand::SelectLocalMod {
                hero_slug,
                mod_id,
                slot,
            } => {
                self.select_local_mod_slot(&hero_slug, mod_id, slot.as_deref())?;
                Ok(self.local_loadout_effect(UiCommandEffect::SyncHeroLoadout(hero_slug)))
            }
            UiCommand::SelectGlobalPack {
                pack_id,
                enabled,
                slot,
                override_custom,
            } => {
                self.select_global_pack_with_options(
                    &pack_id,
                    enabled,
                    slot.as_deref(),
                    override_custom,
                )?;
                Ok(self.local_loadout_effect(UiCommandEffect::SyncAllLocalLoadouts))
            }
            UiCommand::SetPeerOverride {
                peer_id,
                hidden,
                muted,
                trusted,
            } => {
                let to_fetch = self.apply_peer_override(&peer_id, hidden, muted, trusted)?;
                self.broadcast_snapshot();
                if to_fetch.is_empty() {
                    Ok(UiCommandEffect::None)
                } else {
                    Ok(UiCommandEffect::FetchTrustedPeers(to_fetch))
                }
            }
            UiCommand::FlagMod {
                slice_sha256,
                reason,
                gb_mod_id,
            } => {
                let norm_sha = slice_sha256.trim().to_ascii_lowercase();
                if norm_sha.len() != 64 || !norm_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(Error::InvalidConfig(
                        "Invalid sliceSha256 (expected 64-char hex SHA-256)".into(),
                    ));
                }
                let norm_reason = reason.trim().to_ascii_lowercase();
                if !matches!(norm_reason.as_str(), "nsfw" | "broken" | "cheat") {
                    return Err(Error::InvalidConfig(format!(
                        "Invalid flag reason '{reason}' (expected 'nsfw', 'broken', or 'cheat')"
                    )));
                }
                let resolved_gb_mod_id = gb_mod_id.filter(|&id| id > 0).or_else(|| {
                    let st = self.state.read().unwrap();
                    st.peers_by_hero
                        .values()
                        .find_map(|p| {
                            if p.descriptor.slice_sha256.eq_ignore_ascii_case(&norm_sha) {
                                p.descriptor.gb_mod_id
                            } else if let Some(ref al) = p.descriptor.audio_layer
                                && al.slice_sha256.eq_ignore_ascii_case(&norm_sha)
                            {
                                al.gb_mod_id
                            } else {
                                None
                            }
                        })
                        .filter(|&id| id > 0)
                });
                Ok(UiCommandEffect::FlagMod {
                    slice_sha256: norm_sha,
                    reason: norm_reason,
                    gb_mod_id: resolved_gb_mod_id,
                })
            }
            UiCommand::UpdateSettings { patch } => {
                let effect = self.apply_settings_patch(patch)?;
                self.broadcast_snapshot();
                Ok(effect)
            }
            UiCommand::UnquarantineHash { hash } => {
                let mut to_fetch: Vec<(String, HeroModDescriptor)> = Vec::new();
                let mut reapply_stale: Vec<String> = Vec::new();
                let (sound_gen, rotated_audio) = {
                    let mut st = self.state.write().unwrap();
                    let changed = match hash {
                        Some(raw) => {
                            let norm = raw.trim().to_ascii_lowercase();
                            st.settings.quarantine_times.remove(&norm);
                            st.settings.crash_strikes.remove(&norm);
                            let before = st.settings.quarantined_hashes.len();
                            st.settings
                                .quarantined_hashes
                                .retain(|h| !h.eq_ignore_ascii_case(&norm));
                            st.settings.quarantined_hashes.len() < before
                        }
                        None => {
                            let had = !st.settings.quarantined_hashes.is_empty();
                            st.settings.clear_quarantine();
                            had
                        }
                    };
                    if changed {
                        let _ = self.save_settings_preserving_disk_names(&mut st);
                        if st.in_match && st.settings.enabled && !st.last_room_peers.is_empty() {
                            let deadline = Instant::now()
                                + Duration::from_millis(st.settings.max_download_wait_ms);
                            let fetched = self.evaluate_room_peers_locked(
                                &mut st,
                                deadline,
                                &mut reapply_stale,
                            );
                            for (slug, _peer_id, desc) in fetched {
                                to_fetch.push((slug, desc));
                            }
                        }
                    }
                    let rotated = if !reapply_stale.is_empty()
                        && st.mount_mode.as_deref() != Some("direct")
                    {
                        self.advance_sound_gen(&mut st);
                        true
                    } else {
                        false
                    };
                    (st.sound_gen, rotated)
                };
                if !reapply_stale.is_empty() {
                    let unique: HashSet<String> = reapply_stale.into_iter().collect();
                    for slug in &unique {
                        let _ = self.reapply_hero_effective_state(slug, sound_gen);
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
                if to_fetch.is_empty() {
                    Ok(UiCommandEffect::None)
                } else {
                    Ok(UiCommandEffect::FetchTrustedPeers(to_fetch))
                }
            }
            UiCommand::ReportRoster {
                local_hero_slug,
                players,
            } => {
                let to_fetch = self.refresh_roster_and_loadout(local_hero_slug, players, false);
                self.broadcast_snapshot();
                if to_fetch.is_empty() {
                    Ok(UiCommandEffect::None)
                } else {
                    Ok(UiCommandEffect::FetchTrustedPeers(to_fetch))
                }
            }
        }
    }

    fn apply_settings_patch(&self, patch: SettingsPatch) -> Result<UiCommandEffect> {
        let mut reapply_full: Vec<String> = Vec::new();
        let mut to_fetch: Vec<(String, HeroModDescriptor)> = Vec::new();
        let (
            enabled_changed,
            share_changed,
            server_url_changed,
            cache_cap_decreased,
            bump_all_audio,
            new_sound_gen,
        ) = {
            let mut st = self.state.write().unwrap();
            let prev_enabled = st.settings.enabled;
            let prev_hide_nsfw = st.settings.hide_nsfw;
            let prev_streamer_sfw = st.settings.streamer_sfw_only;
            let prev_allow_strangers = st.settings.allow_stranger_uploads;
            let prev_allow_stranger_skins = st.settings.allow_stranger_custom_skins;
            let prev_allow_stranger_audio = st.settings.allow_stranger_custom_audio;
            let prev_vanilla_unmodded = st.settings.vanilla_when_peer_unmodded;
            let prev_cache_cap = st.settings.cache_cap_mb;

            if let Some(v) = patch.enabled {
                st.settings.enabled = v;
            }
            if let Some(v) = patch.hide_nsfw {
                st.settings.hide_nsfw = v;
            }
            if let Some(v) = patch.streamer_sfw_only {
                st.settings.streamer_sfw_only = v;
            }
            st.settings.apply_stranger_trust_patch(&patch);
            if let Some(v) = patch.vanilla_when_peer_unmodded {
                st.settings.vanilla_when_peer_unmodded = v;
            }
            if let Some(v) = patch.max_download_wait_ms {
                st.settings.max_download_wait_ms =
                    v.clamp(MIN_DOWNLOAD_WAIT_MS, MAX_DOWNLOAD_WAIT_MS);
            }
            if let Some(v) = patch.cache_cap_mb {
                st.settings.cache_cap_mb = v.clamp(MIN_CACHE_CAP_MB, MAX_CACHE_CAP_MB);
            }

            let mut share_changed = false;
            if let Some(map) = patch.per_hero_share {
                for (k, v) in map {
                    let prev = st.settings.is_hero_shared(&k);
                    st.settings.per_hero_share.insert(k, v);
                    if prev != v {
                        share_changed = true;
                    }
                }
            }

            let mut prefer_local_changed: Vec<String> = Vec::new();
            if let Some(map) = patch.per_hero_prefer_local {
                for (k, v) in map {
                    let prev = st.settings.prefers_local_for(&k);
                    st.settings.per_hero_prefer_local.insert(k.clone(), v);
                    if prev != v {
                        prefer_local_changed.push(k);
                    }
                }
            }

            let mut server_url_changed = false;
            if let Some(raw_url) = patch.server_url {
                let trimmed = raw_url.trim().trim_end_matches('/').to_string();
                if is_valid_server_url(&trimmed) && st.settings.server_url != trimmed {
                    st.settings.server_url = trimmed;
                    if st.server_url_override.is_none() {
                        st.published_local_descriptors.clear();
                        server_url_changed = true;
                    }
                }
            }

            let _ = self.save_settings_preserving_disk_names(&mut st);

            let enabled_changed = st.settings.enabled != prev_enabled;
            let enabled_now = st.settings.enabled;
            let peer_filter_changed = st.settings.hide_nsfw != prev_hide_nsfw
                || st.settings.streamer_sfw_only != prev_streamer_sfw
                || st.settings.allow_stranger_uploads != prev_allow_strangers
                || st.settings.allow_stranger_custom_skins != prev_allow_stranger_skins
                || st.settings.allow_stranger_custom_audio != prev_allow_stranger_audio;
            let vanilla_unmodded_changed =
                st.settings.vanilla_when_peer_unmodded != prev_vanilla_unmodded;
            let cache_cap_decreased = st.settings.cache_cap_mb < prev_cache_cap;
            let mut bump_all_audio = false;

            if enabled_changed {
                self.advance_sound_gen(&mut st);
                if !enabled_now {
                    self.bank.clear_all_sync_gates();
                    // Pending jobs stop at the next policy check. Re-enable must
                    // request them again even if the room has not changed.
                    for peer in st.peers_by_hero.values_mut() {
                        if matches!(peer.status.as_str(), "Downloading" | "Verifying") {
                            peer.primary_requested = false;
                        }
                        if matches!(peer.audio_status.as_deref(), Some("Downloading" | "Verifying")) {
                            peer.audio_status = None;
                        }
                    }
                } else if st.in_match && !st.last_room_peers.is_empty() {
                    let deadline = Instant::now()
                        + Duration::from_millis(st.settings.max_download_wait_ms);
                    let mut stale = Vec::new();
                    let fetched = self.evaluate_room_peers_locked(&mut st, deadline, &mut stale);
                    for (slug, _peer_id, desc) in fetched {
                        to_fetch.push((slug, desc));
                    }
                }
                reapply_full = self.catalog.heroes.keys().cloned().collect();
            } else if st.in_match
                && enabled_now
                && (peer_filter_changed || !prefer_local_changed.is_empty() || vanilla_unmodded_changed)
            {
                let mut touched: HashSet<String> = st.peers_by_hero.keys().cloned().collect();
                let deadline = Instant::now() + Duration::from_millis(st.settings.max_download_wait_ms);
                let mut stale = Vec::new();
                let fetched = self.evaluate_room_peers_locked(&mut st, deadline, &mut stale);
                for (slug, _peer_id, desc) in fetched {
                    to_fetch.push((slug, desc));
                }
                touched.extend(stale);
                touched.extend(prefer_local_changed);
                if vanilla_unmodded_changed {
                    // A mounted peer can supply just one slot. Re-evaluate the
                    // other slot's local fallback and any pending pick together.
                    touched.extend(st.library.by_hero.keys().cloned());
                }
                if !touched.is_empty() {
                    self.advance_sound_gen(&mut st);
                    bump_all_audio = true;
                    reapply_full.extend(touched);
                }
            }

            (
                enabled_changed,
                share_changed,
                server_url_changed,
                cache_cap_decreased,
                bump_all_audio,
                st.sound_gen,
            )
        };

        if enabled_changed {
            self.reapply_local_audio();
        }
        if cache_cap_decreased {
            self.enforce_cache_cap();
        }
        if !reapply_full.is_empty() {
            let full_set: HashSet<String> = reapply_full.into_iter().collect();
            for slug in &full_set {
                let _ = self.reapply_hero_effective_state(slug, new_sound_gen);
                let st = self.state.read().unwrap();
                if enabled_changed || st.peers_by_hero.get(slug).is_none_or(|p| !p.visuals_allowed) {
                    self.bank.refresh_model_on_next_read(slug);
                }
            }
            if bump_all_audio {
                self.bank.reset_audio_read_tracker();
                for slug in self.catalog.heroes.keys() {
                    if !full_set.contains(slug) {
                        let _ = self.reapply_hero_audio_only(slug, new_sound_gen);
                    }
                }
            }
            self.update_crash_sentinel();
        }
        if enabled_changed || share_changed || server_url_changed {
            let _ = self.loadout_updated_tx.send(());
        }

        let mut effects = Vec::new();
        if !to_fetch.is_empty() {
            effects.push(UiCommandEffect::FetchTrustedPeers(to_fetch));
        }
        if share_changed || enabled_changed || server_url_changed {
            effects.push(UiCommandEffect::SyncAllLocalLoadouts);
        }
        Ok(UiCommandEffect::from_vec(effects))
    }
}
