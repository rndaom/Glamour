//! Local solo loadout & universal pack selection, library rescanning, and VirtualVpkBank application.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use glamour_safety::audio_cdr::disarm_vsnd_bytes;
use glamour_vfs::layout::HeroActiveState;
use glamour_vrf::hero_catalog::HeroInfo;
use glamour_vrf::remap::{
    HeroRootPaths, NUM_VO_ROTATING_GENS, remap_hero_mod,
};
use glamour_vrf::sound_switch::max_sound_slot_payload_bytes;
use glamour_vrf::vpk::{MAX_UNTRUSTED_VPK_BYTES, VpkArchive};

use crate::config::HeroModDescriptor;
use crate::identity::sha256_hex;
use crate::library::LocalModLibrary;
use crate::{Error, Result};

use super::{ActiveLocalHeroLoadout, MutableState, GlamourEngine};

const BROAD_PACK_MIN_HEROES: usize = 10;

// Reopening a previously verified file must not grant its verification to
// different bytes at the same path. Use the same bounded buffer for parsing.
fn open_verified_blob(path: &Path) -> Result<VpkArchive> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_UNTRUSTED_VPK_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_UNTRUSTED_VPK_BYTES
        || path.file_stem().and_then(|s| s.to_str()) != Some(sha256_hex(&bytes).as_str())
    {
        return Err(Error::InvalidConfig("cached peer file no longer matches its hash".into()));
    }
    Ok(VpkArchive::open_untrusted_inline_from_bytes(bytes, MAX_UNTRUSTED_VPK_BYTES)?)
}

#[derive(PartialEq, Eq)]
struct PeerInput {
    id: String,
    primary: Option<PathBuf>,
    audio: Option<PathBuf>,
    policy: super::peer_sync::PeerLayerTrustPolicy,
}

/// A model, publisher or policy can change during I/O without changing the
/// four-way sound selector. Check the inputs again at the point of publication.
#[derive(PartialEq, Eq)]
struct LoadoutRevision {
    match_epoch: u64,
    audio_epoch: u64,
    local_skin: Option<String>,
    model_gen: u8,
    enabled: bool,
    allow_local: bool,
    peer: Option<PeerInput>,
}

impl LoadoutRevision {
    fn current(st: &MutableState, slug: &str) -> Self {
        Self {
            match_epoch: st.match_epoch,
            audio_epoch: st.sound_gen_epoch,
            local_skin: resolve_selected_skin_id(st, slug),
            model_gen: st.model_gen.get(slug).copied().unwrap_or_default(),
            enabled: st.settings.enabled,
            allow_local: !st.in_match || st.mount_mode.as_deref() == Some("direct")
                || !st.settings.vanilla_when_peer_unmodded
                || st.local_hero_slug.as_deref() == Some(slug),
            peer: st.peers_by_hero.get(slug).map(|p| PeerInput {
                id: p.peer_id.clone(),
                primary: p.cached_vpk_path.clone().filter(|_| p.verified),
                audio: p.cached_audio_vpk_path.clone().filter(|_| p.audio_verified),
                policy: super::peer_sync::peer_layer_trust_policy(st, slug, &p.peer_id, &p.descriptor),
            }),
        }
    }
}

impl GlamourEngine {
    /// Re-scans `addons_dir` and `library_dir` live without restarting Deadlock,
    /// replaces the cached local library, re-applies local loadouts, and pushes a new UI snapshot.
    /// Returns the total number of discovered hero mod entries.
    pub fn rescan_local_library(&self) -> Result<usize> {
        let (new_library, scan_stats) = LocalModLibrary::scan_with_cache(
            &self.stock,
            &self.catalog,
            &self.sound_plans,
            &self.addons_dir,
            &self.library_dir,
            &self.policy,
            Some(&self.cache_dir),
        )?;
        eprintln!(
            "[glamour-scan] rescanned {} VPK(s) in {}ms (cache hits={}, misses={})",
            scan_stats.total_vpks,
            scan_stats.elapsed_ms,
            scan_stats.cache_hits,
            scan_stats.cache_misses
        );
        let total_mods: usize = new_library.by_hero.values().map(Vec::len).sum();
        let mut changed_skins = Vec::new();
        {
            let mut st = self.state.write().unwrap();
            let prev_skins: HashMap<String, Option<String>> = self
                .catalog
                .heroes
                .keys()
                .map(|slug| (slug.clone(), resolve_selected_skin_id(&st, slug)))
                .collect();
            let prev_audios: HashMap<String, Option<String>> = self
                .catalog
                .heroes
                .keys()
                .map(|slug| (slug.clone(), resolve_selected_audio_id(&st, slug)))
                .collect();

            let mut audio_changed = st.library.selected_audio_pack(&st.settings).map(|p| &p.pack_id)
                != new_library.selected_audio_pack(&st.settings).map(|p| &p.pack_id);
            st.library = new_library;

            for slug in self.catalog.heroes.keys() {
                let next_skin = resolve_selected_skin_id(&st, slug);
                if prev_skins.get(slug) != Some(&next_skin) {
                    changed_skins.push(slug);
                }
                let next_audio = resolve_selected_audio_id(&st, slug);
                if prev_audios.get(slug) != Some(&next_audio) {
                    audio_changed = true;
                }
            }
            if !changed_skins.is_empty() {
                st.pending_skin_reload = true;
            }
            if audio_changed {
                self.advance_sound_gen(&mut st);
            }
        }
        self.reapply_all_local_loadouts();
        for slug in changed_skins {
            self.bank.refresh_model_on_next_read(slug);
        }
        let _ = self.loadout_updated_tx.send(());
        self.broadcast_snapshot();
        Ok(total_mods)
    }

    /// Registers a published/resolved descriptor (from GameBanana or R2) for one of our local slices.
    pub fn register_published_descriptor(&self, slice_sha256: String, desc: HeroModDescriptor) {
        {
            let mut st = self.state.write().unwrap();
            st.published_local_descriptors.insert(slice_sha256, desc);
        }
        let _ = self.loadout_updated_tx.send(());
    }

    /// Returns active shareable local loadouts (`hero_slug -> ActiveLocalHeroLoadout`)
    /// so `SyncClient` can resolve/upload single or combined Skin+SFX hero slices.
    pub fn active_shareable_loadouts(&self) -> BTreeMap<String, ActiveLocalHeroLoadout> {
        let st = self.state.read().unwrap();
        let mut out = BTreeMap::new();
        if !st.settings.enabled {
            return out;
        }
        for slug in st.library.by_hero.keys() {
            if !st.settings.is_hero_shared(slug) {
                continue;
            }
            let skin = resolve_selected_skin_id(&st, slug)
                .as_deref()
                .and_then(|id| st.library.find_mod(slug, id).cloned())
                .filter(|m| m.skin_safety_ok && !m.corrupt && m.has_visuals);
            let audio = resolve_selected_audio_id(&st, slug)
                .as_deref()
                .and_then(|id| st.library.find_mod(slug, id).cloned())
                .filter(|m| m.audio_safety_ok && !m.corrupt && m.has_audio);
            let loadout = ActiveLocalHeroLoadout { skin, audio };
            if loadout.slice_key().is_some()
                && loadout.estimated_byte_size() <= MAX_UNTRUSTED_VPK_BYTES as u64
            {
                out.insert(slug.clone(), loadout);
            }
        }
        out
    }

    /// Returns the currently active shareable `slice_key` for `hero_slug`, or `None` if
    /// Glamour is disabled, the hero is unshared, vanilla, unsafe, or oversized.
    pub fn active_shareable_slice_key(&self, hero_slug: &str) -> Option<String> {
        let st = self.state.read().unwrap();
        if !st.settings.enabled || !st.settings.is_hero_shared(hero_slug) {
            return None;
        }
        let skin = resolve_selected_skin_id(&st, hero_slug)
            .as_deref()
            .and_then(|id| st.library.find_mod(hero_slug, id).cloned())
            .filter(|m| m.skin_safety_ok && !m.corrupt && m.has_visuals);
        let audio = resolve_selected_audio_id(&st, hero_slug)
            .as_deref()
            .and_then(|id| st.library.find_mod(hero_slug, id).cloned())
            .filter(|m| m.audio_safety_ok && !m.corrupt && m.has_audio);
        let loadout = ActiveLocalHeroLoadout { skin, audio };
        if loadout.estimated_byte_size() > MAX_UNTRUSTED_VPK_BYTES as u64 {
            return None;
        }
        loadout.slice_key()
    }

    /// Returns true iff `slice_key` already has a published/resolved descriptor in memory.
    pub fn is_slice_key_published(&self, slice_key: &str) -> bool {
        self.published_descriptor(slice_key).is_some()
    }

    pub(crate) fn published_descriptor(&self, slice_key: &str) -> Option<HeroModDescriptor> {
        self.state
            .read()
            .unwrap()
            .published_local_descriptors
            .get(slice_key)
            .cloned()
    }

    /// Returns local shareable mods that have already been resolved/uploaded to the registry
    /// (for sending in match-room `JOIN`). Never fabricates unpublished `/v1/slices/<digest>` URLs
    /// that would 404 on peers; once background uploads complete, `loadout_updated_tx` notifies
    /// `run_match_session` to re-send `JOIN` with the real descriptors.
    pub fn shareable_local_mods(&self) -> (Vec<String>, BTreeMap<String, HeroModDescriptor>) {
        let st = self.state.read().unwrap();
        let mut roster = Vec::new();
        let mut out = BTreeMap::new();
        if !st.settings.enabled {
            return (Vec::new(), out);
        }
        for slug in st.library.by_hero.keys() {
            if !st.settings.is_hero_shared(slug) {
                continue;
            }
            let skin = resolve_selected_skin_id(&st, slug)
                .as_deref()
                .and_then(|id| st.library.find_mod(slug, id).cloned())
                .filter(|m| m.skin_safety_ok && !m.corrupt && m.has_visuals);
            let audio = resolve_selected_audio_id(&st, slug)
                .as_deref()
                .and_then(|id| st.library.find_mod(slug, id).cloned())
                .filter(|m| m.audio_safety_ok && !m.corrupt && m.has_audio);
            let loadout = ActiveLocalHeroLoadout { skin, audio };
            let Some(key) = loadout.slice_key() else {
                continue;
            };
            if let Some(pub_desc) = st.published_local_descriptors.get(&key)
                && pub_desc.byte_size <= MAX_UNTRUSTED_VPK_BYTES as u64
            {
                // The relay preserves roster order even before TopBar confirms a pick.
                // Put dedicated skins ahead of universal packs and audio-only entries.
                let priority = match &loadout.skin {
                    Some(skin) if skin.pack_hero_count <= 1 => 0,
                    Some(_) => 1,
                    None => 2,
                };
                roster.push((priority, slug.clone()));
                out.insert(slug.clone(), pub_desc.clone());
            }
        }
        roster.sort_unstable();
        (roster.into_iter().map(|(_, slug)| slug).collect(), out)
    }

    /// Solo Live No-Restart Switcher: immediately flips `hero_slug` to `mod_id` (`None` = vanilla)
    /// across both slots (convenience wrapper over `select_local_mod_slot`).
    pub fn select_local_mod(&self, hero_slug: &str, mod_id: Option<String>) -> Result<()> {
        self.select_local_mod_slot(hero_slug, mod_id, None)
    }

    /// Toggles a multi-hero universal pack (`pack_id`) on or off across every hero it covers
    /// in a single atomic operation (advancing `sound_gen` once when any audio slot changes).
    /// Disabling is non-destructive: heroes using a *different* mod stay untouched.
    pub fn select_global_pack(
        &self,
        pack_id: &str,
        enabled: bool,
        slot: Option<&str>,
    ) -> Result<usize> {
        self.select_global_pack_with_options(pack_id, enabled, slot, false)
    }

    /// Toggles a multi-hero universal pack with explicit `override_custom` control:
    /// - Skips corrupt entries (returns an error if every entry in the pack is corrupt).
    /// - When enabling a broad pack (`>= 10` heroes) with `override_custom = false`, preserves
    ///   any hero that already has an active dedicated single-hero mod (`pack_hero_count <= 1`)
    ///   in that slot.
    pub fn select_global_pack_with_options(
        &self,
        pack_id: &str,
        enabled: bool,
        slot: Option<&str>,
        override_custom: bool,
    ) -> Result<usize> {
        let (skin_affected, total_changed, any_audio_changed, new_sound_gen) = {
            let mut st = self.state.write().unwrap();
            let Some(pack) = st.library.find_universal_pack(pack_id).cloned() else {
                return Err(Error::InvalidConfig(format!(
                    "Unknown universal pack: {pack_id}"
                )));
            };

            let normalized_slot = normalize_slot_arg(slot)?;
            let want_skin = match normalized_slot {
                "skin" => pack.has_visuals,
                "audio" => false,
                _ => pack.has_visuals,
            };
            let want_audio = match normalized_slot {
                "skin" => false,
                "audio" => pack.has_audio,
                _ => pack.has_audio,
            };

            let is_broad_pack = pack.hero_mods.len() >= BROAD_PACK_MIN_HEROES;
            let mut skin_affected: Vec<String> = Vec::new();
            let mut changed_heroes: HashSet<String> = HashSet::new();
            let mut any_skin_changed = false;
            let mut any_audio_changed = false;
            let mut eligible_count = 0usize;
            let mut skipped_corrupt = 0usize;
            let next_pack = if want_audio {
                st.library.audio_pack_after_toggle(&st.settings, &pack, enabled)
            } else {
                None
            };

            for (hero_slug, mod_id) in &pack.hero_mods {
                let Some(local_mod) = st.library.find_mod(hero_slug, mod_id).cloned() else {
                    continue;
                };
                if local_mod.corrupt {
                    skipped_corrupt += 1;
                    continue;
                }
                eligible_count += 1;

                if want_skin && local_mod.has_visuals {
                    let cur = resolve_selected_skin_id(&st, hero_slug);
                    if enabled {
                        let preserve_dedicated = is_broad_pack
                            && !override_custom
                            && cur.as_deref().is_some_and(|cur_id| {
                                cur_id != mod_id.as_str()
                                    && st
                                        .library
                                        .find_mod(hero_slug, cur_id)
                                        .is_some_and(|m| m.pack_hero_count <= 1)
                            });
                        if !preserve_dedicated {
                            st.settings
                                .local_selected_skin
                                .insert(hero_slug.clone(), Some(mod_id.clone()));
                            if cur.as_deref() != Some(mod_id.as_str()) {
                                any_skin_changed = true;
                                skin_affected.push(hero_slug.clone());
                                changed_heroes.insert(hero_slug.clone());
                            }
                        }
                    } else if cur.as_deref() == Some(mod_id.as_str()) {
                        st.settings
                            .local_selected_skin
                            .insert(hero_slug.clone(), None);
                        any_skin_changed = true;
                        skin_affected.push(hero_slug.clone());
                        changed_heroes.insert(hero_slug.clone());
                    }
                }

                if want_audio && local_mod.has_audio {
                    let cur = resolve_selected_audio_id(&st, hero_slug);
                    if enabled {
                        let preserve_dedicated = is_broad_pack
                            && !override_custom
                            && cur.as_deref().is_some_and(|cur_id| {
                                cur_id != mod_id.as_str()
                                    && st
                                        .library
                                        .find_mod(hero_slug, cur_id)
                                        .is_some_and(|m| m.pack_hero_count <= 1)
                            });
                        if !preserve_dedicated {
                            st.settings
                                .local_selected_audio
                                .insert(hero_slug.clone(), Some(mod_id.clone()));
                            if cur.as_deref() != Some(mod_id.as_str()) {
                                any_audio_changed = true;
                                changed_heroes.insert(hero_slug.clone());
                            }
                        }
                    } else if cur.as_deref() == Some(mod_id.as_str()) {
                        st.settings
                            .local_selected_audio
                            .insert(hero_slug.clone(), None);
                        any_audio_changed = true;
                        changed_heroes.insert(hero_slug.clone());
                    }
                }
            }

            if enabled && eligible_count == 0 && skipped_corrupt > 0 {
                return Err(Error::InvalidConfig(
                    "All entries in this pack are blocked or corrupt".into(),
                ));
            }

            if let Some(id) = next_pack {
                any_audio_changed |= st.settings.local_audio_pack.as_ref() != Some(&id);
                st.settings.local_audio_pack = Some(id);
            }
            if any_skin_changed {
                st.pending_skin_reload = true;
            }
            if any_audio_changed {
                self.advance_sound_gen(&mut st);
            }
            if !changed_heroes.is_empty() || want_audio {
                self.save_settings_preserving_disk_names(&mut st)?;
            }
            (
                skin_affected,
                changed_heroes.len(),
                any_audio_changed,
                st.sound_gen,
            )
        };

        let skin_set: HashSet<&str> = skin_affected.iter().map(String::as_str).collect();
        for hero_slug in &skin_affected {
            let _ = self.reapply_hero_effective_state(hero_slug, new_sound_gen);
            self.bank.refresh_model_on_next_read(hero_slug);
        }
        if any_audio_changed {
            self.reapply_local_audio();
            self.bank.reset_audio_read_tracker();
            for slug in self.catalog.heroes.keys() {
                if !skin_set.contains(slug.as_str()) {
                    let _ = self.reapply_hero_audio_only(slug, new_sound_gen);
                }
            }
        }
        if total_changed > 0 {
            let _ = self.loadout_updated_tx.send(());
        }

        Ok(total_changed)
    }

    /// Solo Live No-Restart Switcher with independent Skin (`"skin"`) and Audio (`"audio"`) slots.
    pub fn select_local_mod_slot(
        &self,
        hero_slug: &str,
        mod_id: Option<String>,
        slot: Option<&str>,
    ) -> Result<()> {
        let normalized_slot = normalize_slot_arg(slot)?;
        let (touch_skin, bumped_sound, new_sound_gen) = {
            let mut st = self.state.write().unwrap();

            let picked = match mod_id.as_deref() {
                Some(id) => {
                    let Some(m) = st.library.find_mod(hero_slug, id).cloned() else {
                        return Err(Error::InvalidConfig(format!(
                            "Unknown mod '{id}' for hero '{hero_slug}'"
                        )));
                    };
                    if m.corrupt {
                        return Err(Error::InvalidConfig(
                            m.safety_reason
                                .clone()
                                .unwrap_or_else(|| "Corrupt or unreadable mod file".into()),
                        ));
                    }
                    match normalized_slot {
                        "skin" if !m.has_visuals => {
                            return Err(Error::InvalidConfig(format!(
                                "Mod '{}' does not contain skin visuals for hero '{hero_slug}'",
                                m.display_name
                            )));
                        }
                        "audio" if !m.has_audio => {
                            return Err(Error::InvalidConfig(format!(
                                "Mod '{}' does not contain audio for hero '{hero_slug}'",
                                m.display_name
                            )));
                        }
                        _ if !m.has_visuals && !m.has_audio => {
                            return Err(Error::InvalidConfig(format!(
                                "Mod '{}' has no swappable assets for hero '{hero_slug}'",
                                m.display_name
                            )));
                        }
                        _ => {}
                    }
                    Some(m)
                }
                None => None,
            };

            let (touch_skin, touch_audio) = match normalized_slot {
                "skin" => (true, false),
                "audio" => (false, true),
                _ => match (&mod_id, &picked) {
                    (None, _) => (true, true),
                    (Some(_), Some(m)) => (m.has_visuals, m.has_audio),
                    (Some(_), None) => unreachable!(),
                },
            };

            let prev_skin_id = resolve_selected_skin_id(&st, hero_slug);

            if touch_skin {
                st.settings
                    .local_selected_skin
                    .insert(hero_slug.to_string(), mod_id.clone());
            }
            if touch_audio {
                st.settings
                    .local_selected_audio
                    .insert(hero_slug.to_string(), mod_id.clone());
            }
            if touch_skin && touch_audio {
                st.settings
                    .local_selected_mod
                    .insert(hero_slug.to_string(), mod_id.clone());
            }
            let _ = self.save_settings_preserving_disk_names(&mut st);

            let new_skin_id = resolve_selected_skin_id(&st, hero_slug);
            if touch_skin && prev_skin_id != new_skin_id {
                st.pending_skin_reload = true;
            }

            let bumped_sound = if touch_audio {
                self.advance_sound_gen(&mut st);
                true
            } else {
                false
            };

            (touch_skin, bumped_sound, st.sound_gen)
        };

        // Always delegate VirtualVpkBank updates through effective-state helpers so
        // `settings.enabled == false`, active peer mods, and `vanilla_when_peer_unmodded`
        // are strictly respected.
        if touch_skin {
            self.reapply_hero_effective_state(hero_slug, new_sound_gen)?;
            self.bank.refresh_model_on_next_read(hero_slug);
        } else {
            self.reapply_hero_audio_only(hero_slug, new_sound_gen)?;
        }

        // When global `sound_gen` rotates (0..3), also populate `new_sound_gen` audio slots for
        // all other heroes without re-remapping any 3D models.
        if bumped_sound {
            self.reapply_local_audio();
            self.bank.reset_audio_read_tracker();
            for other in self.catalog.heroes.keys() {
                if other.as_str() != hero_slug {
                    let _ = self.reapply_hero_audio_only(other, new_sound_gen);
                }
            }
        }
        let _ = self.loadout_updated_tx.send(());
        Ok(())
    }

    pub(super) fn reapply_local_audio(&self) {
        let st = self.state.read().unwrap();
        self.bank.set_local_audio(st.library.local_audio_sources(&st.settings, &self.stock));
        self.notify_bank_mutated();
    }

    pub(super) fn reapply_all_local_loadouts(&self) {
        self.reapply_local_audio();
        let (sound_gen, slugs): (u8, Vec<String>) = {
            let st = self.state.read().unwrap();
            (st.sound_gen, self.catalog.heroes.keys().cloned().collect())
        };
        for slug in slugs {
            let _ = self.reapply_hero_effective_state(&slug, sound_gen);
        }
    }

    /// Runs deterministic Audio CDR (`disarm_vsnd_bytes`) on every untrusted peer `.vsnd_c`
    /// file (both SFX and VO) prior to mounting in `VirtualVpkBank`.
    pub(super) fn disarm_peer_audio_map(
        &self,
        raw_audio_files: BTreeMap<String, Vec<u8>>,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        if raw_audio_files.len() < 256 {
            return self.disarm_audio_batch(raw_audio_files);
        }
        // Large voice packs contain thousands of independent clips. Bound each
        // mount to one extra worker and publish only after both batches pass.
        let mut first = raw_audio_files;
        let midpoint = first.keys().nth(first.len() / 2).unwrap().clone();
        let second = first.split_off(&midpoint);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| self.disarm_audio_batch(second));
            let result = self.disarm_audio_batch(first);
            let remaining = worker.join()
                .map_err(|_| Error::InvalidConfig("Audio CDR worker failed".into()))??;
            let mut files = result?;
            files.extend(remaining);
            Ok(files)
        })
    }

    fn disarm_audio_batch(
        &self,
        raw_audio_files: BTreeMap<String, Vec<u8>>,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let cdr_max_dur = self
            .policy
            .max_loop_audio_duration_secs
            .max(self.policy.max_audio_duration_secs);
        let mut disarmed = BTreeMap::new();
        for (slot_path, raw_bytes) in raw_audio_files {
            if !slot_path.ends_with(".vsnd_c") {
                disarmed.insert(slot_path, raw_bytes);
                continue;
            }
            let max_slot = max_sound_slot_payload_bytes(&slot_path);
            match disarm_vsnd_bytes(&raw_bytes, max_slot, cdr_max_dur) {
                Ok(clean_snd) if clean_snd.len() <= max_slot => {
                    disarmed.insert(slot_path, clean_snd);
                }
                Ok(clean_snd) => {
                    return Err(Error::InvalidConfig(format!(
                        "Audio CDR output for '{slot_path}' ({} bytes) exceeded slot cap ({max_slot})",
                        clean_snd.len()
                    )));
                }
                Err(e) => {
                    return Err(Error::InvalidConfig(format!(
                        "Audio CDR rejected '{slot_path}': {e}"
                    )));
                }
            }
        }
        Ok(disarmed)
    }

    fn extract_hero_audio_files(
        &self,
        hero_slug: &str,
        hero_info: &HeroInfo,
        vpk: &VpkArchive,
        sound_gen: u8,
    ) -> BTreeMap<String, Vec<u8>> {
        let mut audio_files = BTreeMap::new();
        if let Some(plan) = self.sound_plans.get(hero_slug) {
            match plan.materialize_mod_overrides(sound_gen, vpk) {
                Ok((files, _)) => audio_files.extend(files),
                Err(e) => {
                    eprintln!("[glamour-engine] audio materialize failed for {hero_slug}: {e}");
                }
            }
        }
        let vo_roots = self.vo_audio_roots_for(hero_info);
        if vo_roots.vo_soundevents_c.is_some() || vo_roots.hero_soundevents_c.is_some() {
            match remap_hero_mod(&self.stock, vpk, &vo_roots, sound_gen) {
                Ok(vo_bundle) => {
                    self.bank
                        .register_vanilla_fallbacks(hero_slug, &vo_bundle.slot_stock_fallbacks);
                    audio_files.extend(vo_bundle.files);
                }
                Err(e) => {
                    eprintln!("[glamour-engine] VO audio remap failed for {hero_slug}: {e}");
                }
            }
        }
        audio_files
    }

    fn extract_local_audio_files(
        &self,
        slug: &str,
        info: &HeroInfo,
        vpk: &VpkArchive,
        sound_gen: u8,
    ) -> BTreeMap<String, Vec<u8>> {
        let mut files = self.extract_hero_audio_files(slug, info, vpk, sound_gen);
        let base = {
            let st = self.state.read().unwrap();
            resolve_selected_audio_id(&st, slug)
                .and_then(|id| st.library.find_mod(slug, &id))
                .filter(|m| m.pack_hero_count == 1)
                .and_then(|m| st.library.fallback_audio_pack(st.library.selected_audio_pack(&st.settings), m))
                .cloned()
        };
        if let (Some(plan), Some(base)) = (self.sound_plans.get(slug), base)
            && let Ok((defaults, _)) = plan.materialize_mod_overrides(sound_gen, &base)
        {
            for (path, bytes) in defaults {
                files.entry(path).or_insert(bytes);
            }
        }
        files
    }

    /// Re-materializes ONLY audio overrides (ability SFX + VO) for `hero_slug` into `sound_gen`,
    /// preserving currently mounted 3D model/material/texture slots without touching them.
    ///
    /// Security invariant (AGT-C1): ONLY verified peer blobs (`peer.verified == true`) may be
    /// mounted. Static slots can reuse the same verified, disarmed buffers on rotation.
    /// Reopening a blob requires another digest check and audio reconstruction.
    pub(super) fn reapply_hero_audio_only(&self, hero_slug: &str, sound_gen: u8) -> Result<()> {
        let Some(hero_info) = self.catalog.get(hero_slug) else {
            return Ok(());
        };
        let (peer_audio, peer_visuals_active, local_audio_vpk, local_label, revision) = {
            let st = self.state.read().unwrap();
            if st.sound_gen != sound_gen {
                // A newer sound_gen rotation has already superseded this refresh loop.
                return Ok(());
            }
            let revision = LoadoutRevision::current(&st, hero_slug);
            if !revision.enabled {
                drop(st);
                return self.reapply_hero_effective_state(hero_slug, sound_gen);
            }
            let mut peer_visuals_active = None;
            let mut p_audio = None;
            if let Some(input) = &revision.peer {
                let p = &st.peers_by_hero[hero_slug];
                let policy = input.policy;
                if p.mounted_in_bank && policy.visuals_allowed && p.verified && !policy.local_audio
                    && (p.descriptor.has_audio || p.descriptor.audio_layer.is_some())
                {
                    peer_visuals_active = Some(p.descriptor.display_name.clone());
                }
                if policy.audio_allowed {
                    p_audio = if let Some(al) = &p.descriptor.audio_layer {
                        input.audio.clone().map(|path| (path, al.display_name.clone()))
                    } else {
                        input.primary.clone().map(|path| (path, p.descriptor.display_name.clone()))
                    };
                    if let Some((path, label)) = &p_audio
                        && p.mounted_in_bank && p.mounted_audio_path.as_ref() == Some(path)
                        && self.rotate_verified_audio(hero_slug, sound_gen, label)?
                    {
                        return Ok(());
                    }
                }
            }
            let allow_local = revision.allow_local;
            let skin_mod = if allow_local {
                resolve_selected_skin_id(&st, hero_slug)
                    .as_deref()
                    .and_then(|id| st.library.find_mod(hero_slug, id).cloned())
                    .filter(|m| !m.corrupt && m.has_visuals)
            } else {
                None
            };
            let audio_mod = if allow_local {
                resolve_selected_audio_id(&st, hero_slug)
                    .as_deref()
                    .and_then(|id| st.library.find_mod(hero_slug, id).cloned())
                    .filter(|m| !m.corrupt && m.has_audio)
            } else {
                None
            };
            let a_vpk = audio_mod
                .as_ref()
                .and_then(|m| st.library.checked_audio.get(&m.source_vpk_path).cloned());
            let l_lbl = ActiveLocalHeroLoadout {
                skin: skin_mod,
                audio: audio_mod,
            }
            .display_name();
            (p_audio, peer_visuals_active, a_vpk, l_lbl, revision)
        };

        let mut mounted_audio = None;
        let (audio_files, label) = if let Some((cached_path, peer_lbl)) = peer_audio {
            match self.reopen_peer_audio_or_skin(hero_slug, &cached_path, &revision) {
                Ok(peer_vpk) => {
                    let raw_peer_audio =
                        self.extract_hero_audio_files(hero_slug, hero_info, &peer_vpk, sound_gen);
                    match self.disarm_peer_audio_map(raw_peer_audio) {
                        Ok(clean_peer_audio) => {
                            if !clean_peer_audio.is_empty() {
                                mounted_audio = Some(cached_path);
                            }
                            (clean_peer_audio, peer_lbl)
                        }
                        Err(e) => {
                            eprintln!(
                                "[glamour-engine] peer Audio CDR failed on rotation for {hero_slug}: {e}"
                            );
                            if let Some(vis_lbl) = peer_visuals_active {
                                (BTreeMap::new(), vis_lbl)
                            } else {
                                let local_files = local_audio_vpk
                                    .as_deref()
                                    .map(|vpk| {
                                        self.extract_local_audio_files(
                                            hero_slug, hero_info, vpk, sound_gen,
                                        )
                                    })
                                    .unwrap_or_default();
                                (local_files, local_label)
                            }
                        }
                    }
                }
                Err(e) => {
                    eprintln!(
                        "[glamour-engine] cached peer VPK unreadable on audio rotation for {hero_slug}: {e}"
                    );
                    return self.reapply_hero_effective_state(hero_slug, sound_gen);
                }
            }
        } else if let Some(vis_lbl) = peer_visuals_active {
            // Peer visuals are mounted while peer audio is muted or pending approval: keep audio vanilla.
            (BTreeMap::new(), vis_lbl)
        } else {
            let local_files = local_audio_vpk
                .as_deref()
                .map(|vpk| self.extract_local_audio_files(hero_slug, hero_info, vpk, sound_gen))
                .unwrap_or_default();
            (local_files, local_label)
        };

        {
            let mut st = self.state.write().unwrap();
            if LoadoutRevision::current(&st, hero_slug) != revision {
                return Ok(());
            }
            if let Err(e) = self.bank.replace_hero_audio_layer(
                hero_slug,
                format!("{label}@r{sound_gen}"),
                sound_gen,
                audio_files,
            ) {
                eprintln!("[glamour-engine] replace_hero_audio_layer({hero_slug}) failed: {e}");
                return Err(e.into());
            }
            if let Some(peer) = st.peers_by_hero.get_mut(hero_slug) {
                let mounted_skin = peer.mounted_in_bank && peer.verified && peer.visuals_allowed;
                peer.mounted_in_bank = mounted_skin || mounted_audio.is_some();
                peer.mounted_audio_path = mounted_audio;
            }
        }
        self.notify_bank_mutated();
        Ok(())
    }

    // The caller holds the state read lock and has matched the verified source
    // against the current policy. Only move Arc handles, never an event script.
    fn rotate_verified_audio(&self, slug: &str, target: u8, label: &str) -> Result<bool> {
        let Some(mut active) = self.bank.active_hero_state(slug) else {
            return Ok(false);
        };
        if active.files.keys().any(|p| p.ends_with(".vsndevts_c")) {
            return Ok(false);
        }
        let mut audio = BTreeMap::new();
        active.files.retain(|path, bytes| {
            if path.ends_with(".vsnd_c") {
                audio.insert(path.clone(), bytes.clone());
                return false;
            }
            true
        });
        if audio.is_empty() || !super::peer_sync::retarget_static_audio(slug, target, &mut audio) {
            return Ok(false);
        }
        active.files.extend(audio);
        active.label = format!("{label}@r{target}");
        active.generation = target;
        active.sfx_gen = target;
        active.vo_gen = target % NUM_VO_ROTATING_GENS;
        self.bank.set_hero_state(slug, active)?;
        self.notify_bank_mutated();
        Ok(true)
    }

    fn reopen_peer_audio_or_skin(
        &self,
        slug: &str,
        path: &Path,
        revision: &LoadoutRevision,
    ) -> Result<VpkArchive> {
        open_verified_blob(path).inspect_err(|error| {
            let mut st = self.state.write().unwrap();
            if LoadoutRevision::current(&st, slug) != *revision {
                return;
            }
            let Some(peer) = st.peers_by_hero.get_mut(slug) else { return };
            let reason = match error {
                Error::InvalidConfig(_) => "Blocked: Hash Mismatch",
                _ => "Vanilla fallback",
            };
            if peer.cached_vpk_path.as_deref() == Some(path) {
                peer.verified = false;
                peer.cached_vpk_path = None;
                peer.primary_requested = false;
                peer.status = reason.into();
                peer.missed_window = false;
            }
            if peer.cached_audio_vpk_path.as_deref() == Some(path) {
                peer.audio_verified = false;
                peer.cached_audio_vpk_path = None;
                // A failed local read is retryable. A terminal rejection of the
                // publisher's bytes would prevent re-fetching this layer.
                peer.audio_status = Some("Cached audio unavailable".into());
                if !peer.visuals_allowed {
                    peer.status = reason.into();
                }
            }
        })
    }

    pub(super) fn reapply_hero_effective_state(
        &self,
        hero_slug: &str,
        _sound_gen: u8,
    ) -> Result<()> {
        for _ in 0..4 {
            let (revision, peer_info, local_skin_vpk, local_audio_vpk, local_label, sound_gen) = {
                let st = self.state.read().unwrap();
                let revision = LoadoutRevision::current(&st, hero_slug);
                let p_info = revision.peer.as_ref().and_then(|input| {
                    let p = &st.peers_by_hero[hero_slug];
                    let skin = input.primary.clone().filter(|_| input.policy.visuals_allowed);
                    let audio = if !input.policy.audio_allowed {
                        None
                    } else if p.descriptor.audio_layer.is_some() {
                        input.audio.clone()
                    } else {
                        input.primary.clone()
                    };
                    let local_audio = input.policy.local_audio
                        || (!p.descriptor.has_audio && p.descriptor.audio_layer.is_none());
                    (skin.is_some() || audio.is_some())
                        .then(|| (skin, audio, p.descriptor.display_name.clone(), local_audio))
                });
                let allow_local = revision.allow_local && revision.enabled;
                let skin_mod = if allow_local {
                    resolve_selected_skin_id(&st, hero_slug)
                        .as_deref()
                        .and_then(|id| st.library.find_mod(hero_slug, id).cloned())
                        .filter(|m| !m.corrupt && m.has_visuals)
                } else {
                    None
                };
                let audio_mod = if allow_local {
                    resolve_selected_audio_id(&st, hero_slug)
                        .as_deref()
                        .and_then(|id| st.library.find_mod(hero_slug, id).cloned())
                        .filter(|m| !m.corrupt && m.has_audio)
                } else {
                    None
                };
                let s_vpk = skin_mod
                    .as_ref()
                    .and_then(|m| st.library.archives.get(&m.source_vpk_path).cloned());
                let a_vpk = audio_mod
                    .as_ref()
                    .and_then(|m| st.library.checked_audio.get(&m.source_vpk_path).cloned());
                let l_lbl = ActiveLocalHeroLoadout {
                    skin: skin_mod,
                    audio: audio_mod,
                }
                .display_name();
                (revision, p_info, s_vpk, a_vpk, l_lbl, st.sound_gen)
            };

            if revision.enabled && let Some((skin_path, audio_path, label, use_local_audio)) = peer_info {
                let reopen = |path: &Path| self.reopen_peer_audio_or_skin(hero_slug, path, &revision).ok();
                let skin = skin_path.as_deref().and_then(reopen);
                let same_file = skin_path.is_some() && skin_path == audio_path;
                let separate = audio_path.as_deref().filter(|_| !same_file)
                    .and_then(reopen);
                let audio = if same_file { skin.as_ref() } else { separate.as_ref() };
                if skin.is_some() || audio.is_some() {
                    match self.apply_hero_vpks(
                        hero_slug,
                        skin.as_ref().or(local_skin_vpk.as_deref()),
                        if use_local_audio { local_audio_vpk.as_deref() } else { audio },
                        &label,
                        sound_gen,
                        &revision,
                        skin.is_some(),
                        audio_path.as_deref().filter(|_| !use_local_audio && audio.is_some()),
                    ) {
                        Ok(ApplyHeroVpkOutcome::Applied) => return Ok(()),
                        Ok(ApplyHeroVpkOutcome::Stale) => continue,
                        Ok(ApplyHeroVpkOutcome::Empty) => {}
                        Err(e) => eprintln!("[glamour-engine] refusing peer VPK for {hero_slug}: {e}"),
                    }
                }
            }
            if !matches!(self.apply_hero_vpks(
                hero_slug,
                local_skin_vpk.as_deref(),
                local_audio_vpk.as_deref(),
                &local_label,
                sound_gen,
                &revision,
                false,
                None,
            )?, ApplyHeroVpkOutcome::Stale) {
                return Ok(());
            }
        }
        Ok(())
    }

    pub(super) fn visual_only_roots_for(&self, hero_info: &HeroInfo) -> HeroRootPaths {
        HeroRootPaths {
            slug: hero_info.roots.slug.clone(),
            model_vmdl_c: hero_info.roots.model_vmdl_c.clone(),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        }
    }

    pub(super) fn vo_audio_roots_for(&self, hero_info: &HeroInfo) -> HeroRootPaths {
        let plan = self.sound_plans.get(&hero_info.slug);
        HeroRootPaths {
            slug: hero_info.roots.slug.clone(),
            model_vmdl_c: None,
            hero_soundevents_c: if plan.is_some() {
                None
            } else {
                hero_info.roots.hero_soundevents_c.clone()
            },
            vo_soundevents_c: if plan.is_some_and(|p| p.voice.is_some()) {
                None
            } else {
                hero_info.roots.vo_soundevents_c.clone()
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_hero_vpks(
        &self,
        hero_slug: &str,
        skin_vpk: Option<&VpkArchive>,
        audio_vpk: Option<&VpkArchive>,
        label: &str,
        sound_gen: u8,
        revision: &LoadoutRevision,
        peer_skin: bool,
        peer_audio: Option<&Path>,
    ) -> Result<ApplyHeroVpkOutcome> {
        let Some(hero_info) = self.catalog.get(hero_slug) else {
            return Ok(ApplyHeroVpkOutcome::Empty);
        };
        let mut files = BTreeMap::new();
        let mut visual = None;
        if let Some(vpk) = skin_vpk {
            let st = self.state.read().unwrap();
            let id = if peer_skin {
                st.peers_by_hero.get(hero_slug).map(|peer| peer.descriptor.slice_sha256.clone())
            } else {
                resolve_selected_skin_id(&st, hero_slug).and_then(|id| st.library.find_mod(hero_slug, &id))
                    .map(|m| m.slice_sha256.clone())
            };
            visual = id.and_then(|id| self.model_target(&st, hero_slug, &id).map(|g| (g, id)));
            drop(st);
            if let Some((generation, _)) = visual.as_ref() {
                let visual_roots = self.visual_only_roots_for(hero_info);
                match remap_hero_mod(&self.stock, vpk, &visual_roots, *generation) {
                    Ok(bundle) => files.extend(bundle.files),
                    Err(e) => eprintln!("[glamour-engine] visual remap failed for {hero_slug}: {e}"),
                }
            }
        }
        let mounted_skin = peer_skin && !files.is_empty();
        let mut mounted_audio = None;
        if let Some(vpk) = audio_vpk {
            if let Some(path) = peer_audio {
                let raw_audio = self.extract_hero_audio_files(hero_slug, hero_info, vpk, sound_gen);
                let clean = self.disarm_peer_audio_map(raw_audio)?;
                if !clean.is_empty() {
                    mounted_audio = Some(path.to_owned());
                }
                files.extend(clean);
            } else {
                files.extend(self.extract_local_audio_files(hero_slug, hero_info, vpk, sound_gen));
            }
        }
        let mounted = mounted_skin || mounted_audio.is_some();
        if (peer_skin || peer_audio.is_some()) && !mounted {
            return Ok(ApplyHeroVpkOutcome::Empty);
        }
        let state = if files.is_empty() {
            HeroActiveState::vanilla()
        } else {
            HeroActiveState::from_files(format!("{label}@r{sound_gen}"), sound_gen, files)
        };
        {
            let mut st = self.state.write().unwrap();
            if LoadoutRevision::current(&st, hero_slug) != *revision {
                return Ok(ApplyHeroVpkOutcome::Stale);
            }
            let mut state = state;
            if revision.enabled && let Some(peer) = st.peers_by_hero.get(hero_slug)
                && peer.mounted_in_bank && peer.visuals_allowed && !peer.verified
                && let Some(early) = self.bank.active_hero_state(hero_slug)
                && st.model_history.get(&(hero_slug.into(), early.model_gen)) == Some(&peer.descriptor.slice_sha256)
            {
                state.files.retain(|p, _| p.starts_with("sounds/") || p.ends_with(".vsndevts_c"));
                state.files.extend(early.files.into_iter().filter(|(p, _)| !p.starts_with("sounds/") && !p.ends_with(".vsndevts_c")));
                state.visual_used = early.visual_used;
                state.model_gen = early.model_gen;
                self.bank.set_hero_state(hero_slug, state)?;
                self.notify_bank_mutated();
                return Ok(ApplyHeroVpkOutcome::Applied);
            }
            self.bank.set_hero_state(hero_slug, state)?;
            if let Some((generation, id)) = visual {
                st.model_history.insert((hero_slug.into(), generation), id);
                st.model_gen.insert(hero_slug.into(), generation);
            }
            if let Some(peer) = st.peers_by_hero.get_mut(hero_slug) {
                peer.mounted_in_bank = mounted;
                peer.mounted_audio_path = mounted_audio;
            }
        }
        self.notify_bank_mutated();
        Ok(ApplyHeroVpkOutcome::Applied)
    }
}

enum ApplyHeroVpkOutcome {
    Applied,
    Empty,
    Stale,
}

fn normalize_slot_arg(slot: Option<&str>) -> Result<&'static str> {
    match slot.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("both") | Some("") => Ok("both"),
        Some("skin") => Ok("skin"),
        Some("audio") => Ok("audio"),
        Some(other) => Err(Error::InvalidConfig(format!(
            "Invalid slot '{other}' (expected 'skin', 'audio', or 'both')"
        ))),
    }
}

pub(super) fn resolve_selected_skin_id(st: &MutableState, slug: &str) -> Option<String> {
    st.library.selected_slot_id(
        slug,
        st.settings.local_selected_skin.get(slug)
            .or_else(|| st.settings.local_selected_mod.get(slug)),
        |m| m.has_visuals,
    )
}

pub(super) fn resolve_selected_audio_id(st: &MutableState, slug: &str) -> Option<String> {
    st.library.selected_audio_id(&st.settings, slug)
}
