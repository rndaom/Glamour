//! Runtime Source 2 Panorama host-layout patcher (`panorama/layout/hud_personal_best.vxml_c`).
//!
//! Allows release builds (which ship without Valve's proprietary `hud_personal_best.vxml_c`
//! so zero Valve game assets are redistributed) to patch the user's own local `pak01_dir.vpk`
//! `hud_personal_best.vxml_c` cleanly in memory at launch.

use crate::kv3_ast::{Kv3Document, Kv3Node};
use crate::vpk::crc32;
use crate::vrf::VrfResource;
use crate::{Error, Result};

pub const HOST_LAYOUT_PATH: &str = "panorama/layout/hud_personal_best.vxml_c";
pub const HOST_PANEL_NAME: &str = "CitadelHudPersonalBest";
pub const HOST_SCRIPT_PATHS: &[&str] = &[
    "panorama/scripts/synclock_config.vjs",
    "panorama/scripts/synclock.vjs",
];

fn include_ref_node(script_path: &str) -> Kv3Node {
    Kv3Node::object(vec![
        ("eType".into(), Kv3Node::string("INCLUDE")),
        (
            "child".into(),
            Kv3Node::object(vec![
                ("eType".into(), Kv3Node::string("REFERENCE_COMPILED")),
                ("name".into(), Kv3Node::string(script_path)),
            ]),
        ),
    ])
}

fn include_child_name(node: &Kv3Node) -> Option<&str> {
    node.get("child")?.get("name")?.as_str()
}

/// Patches stock `panorama/layout/hud_personal_best.vxml_c` in memory to include Synclock's
/// compiled Panorama scripts (`synclock_config.vjs`, `synclock.vjs`) inside `<SCRIPTS>`.
///
/// Idempotent: skips scripts already present and recomputes the `DATA` CRC32 over `LaCo`.
pub fn patch_host_layout_scripts(stock_bytes: &[u8]) -> Result<Vec<u8>> {
    let mut vrf = VrfResource::parse(stock_bytes)?;
    let laco_idx = vrf
        .blocks
        .iter()
        .position(|b| &b.tag == b"LaCo")
        .ok_or_else(|| Error::InvalidVrf("host layout missing LaCo block".into()))?;
    let data_idx = vrf
        .blocks
        .iter()
        .position(|b| &b.tag == b"DATA")
        .ok_or_else(|| Error::InvalidVrf("host layout missing DATA block".into()))?;
    if vrf.blocks[data_idx].data.len() < 4 {
        return Err(Error::InvalidVrf(format!(
            "host layout DATA block shorter than 4 bytes ({})",
            vrf.blocks[data_idx].data.len()
        )));
    }

    let mut doc = Kv3Document::parse(&vrf.blocks[laco_idx].data)?;
    let root = doc
        .root
        .get_mut("m_AST")
        .and_then(|ast| ast.get_mut("m_pRoot"))
        .ok_or_else(|| Error::InvalidKv3("host layout missing m_AST.m_pRoot".into()))?;
    if root.get("eType").and_then(Kv3Node::as_str) != Some("ROOT") {
        return Err(Error::InvalidKv3("host layout m_pRoot.eType is not ROOT".into()));
    }

    let kids = root
        .get_mut("vecChildren")
        .and_then(Kv3Node::as_array_mut)
        .ok_or_else(|| Error::InvalidKv3("host layout ROOT missing vecChildren array".into()))?;

    let panel_count = kids
        .iter()
        .filter(|k| k.get("eType").and_then(Kv3Node::as_str) == Some("PANEL"))
        .count();
    let has_expected_panel = kids.iter().any(|k| {
        k.get("eType").and_then(Kv3Node::as_str) == Some("PANEL")
            && k.get("name").and_then(Kv3Node::as_str) == Some(HOST_PANEL_NAME)
    });
    if panel_count != 1 || !has_expected_panel {
        return Err(Error::InvalidKv3(format!(
            "expected single top PANEL '{HOST_PANEL_NAME}' in host layout"
        )));
    }

    let styles_positions: Vec<usize> = kids
        .iter()
        .enumerate()
        .filter_map(|(idx, k)| {
            (k.get("eType").and_then(Kv3Node::as_str) == Some("STYLES")).then_some(idx)
        })
        .collect();
    if styles_positions.len() != 1 {
        return Err(Error::InvalidKv3(format!(
            "expected 1 STYLES section in host layout, found {}",
            styles_positions.len()
        )));
    }
    let styles_idx = styles_positions[0];

    if let Some(scripts_node) = kids
        .iter_mut()
        .find(|k| k.get("eType").and_then(Kv3Node::as_str) == Some("SCRIPTS"))
    {
        if scripts_node.get("vecChildren").is_none() {
            let single = scripts_node.get("child").cloned();
            if let Some(obj) = scripts_node.as_object_mut() {
                obj.retain(|(k, _)| k != "child");
            }
            let initial = single.into_iter().collect();
            scripts_node.set_field("vecChildren", Kv3Node::array(initial))?;
        }
        let arr = scripts_node
            .get_mut("vecChildren")
            .and_then(Kv3Node::as_array_mut)
            .ok_or_else(|| Error::InvalidKv3("SCRIPTS vecChildren is not an array".into()))?;
        for &script_path in HOST_SCRIPT_PATHS {
            let already = arr
                .iter()
                .any(|item| include_child_name(item) == Some(script_path));
            if !already {
                arr.push(include_ref_node(script_path));
            }
        }
    } else {
        let includes: Vec<Kv3Node> = HOST_SCRIPT_PATHS
            .iter()
            .map(|&p| include_ref_node(p))
            .collect();
        kids.insert(
            styles_idx + 1,
            Kv3Node::object(vec![
                ("eType".into(), Kv3Node::string("SCRIPTS")),
                ("vecChildren".into(), Kv3Node::array(includes)),
            ]),
        );
    }

    let new_laco = doc.serialize(false)?;
    // Structural round-trip check before updating DATA CRC32.
    let _ = Kv3Document::parse(&new_laco)?;

    let new_crc = crc32(&new_laco);
    vrf.blocks[data_idx].data[0..4].copy_from_slice(&new_crc.to_le_bytes());
    vrf.blocks[laco_idx].data = new_laco;
    vrf.serialize()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::vpk::VpkArchive;

    const DEADLOCK_STOCK_VPK: &str =
        "/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel/pak01_dir.vpk";

    #[test]
    fn runtime_patch_host_layout_roundtrips_real_stock_vxml() {
        if !Path::new(DEADLOCK_STOCK_VPK).exists() {
            return;
        }
        let stock = VpkArchive::open(DEADLOCK_STOCK_VPK).unwrap();
        let raw = stock.read_entry(HOST_LAYOUT_PATH).unwrap();
        let patched = patch_host_layout_scripts(&raw).unwrap();

        let vrf = VrfResource::parse(&patched).unwrap();
        let laco = vrf.blocks.iter().find(|b| &b.tag == b"LaCo").unwrap();
        let data = vrf.blocks.iter().find(|b| &b.tag == b"DATA").unwrap();
        let expected_crc = crc32(&laco.data);
        let actual_crc = u32::from_le_bytes(data.data[0..4].try_into().unwrap());
        assert_eq!(actual_crc, expected_crc);

        let doc = Kv3Document::parse(&laco.data).unwrap();
        let kids = doc
            .root
            .get("m_AST")
            .unwrap()
            .get("m_pRoot")
            .unwrap()
            .get("vecChildren")
            .unwrap();
        let crate::kv3_ast::Kv3Value::Array(arr) = &kids.value else {
            panic!("vecChildren must be an array");
        };
        let scripts = arr
            .iter()
            .find(|k| k.get("eType").and_then(Kv3Node::as_str) == Some("SCRIPTS"))
            .expect("SCRIPTS node must be inserted");
        let crate::kv3_ast::Kv3Value::Array(inc) = &scripts.get("vecChildren").unwrap().value
        else {
            panic!("SCRIPTS.vecChildren must be an array");
        };
        for &want in HOST_SCRIPT_PATHS {
            assert!(
                inc.iter().any(|item| include_child_name(item) == Some(want)),
                "missing script include {want}"
            );
        }

        // Idempotent second pass
        let patched2 = patch_host_layout_scripts(&patched).unwrap();
        assert_eq!(patched, patched2);
    }
}
