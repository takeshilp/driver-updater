use crate::inventory::InventorySnapshot;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    schema_version: u32,
    hardware_id: String,
    windows_version: String,
    architecture: String,
}

#[derive(Deserialize, Serialize)]
struct Document {
    profile: Profile,
    sha256: String,
}

pub(crate) fn hardware_id(input: &str) -> Option<String> {
    let normalized = input.to_ascii_uppercase();
    let (bus, values) = normalized.split_once('\\')?;
    let (vendor, device, suffixes): (&str, &str, &[(&str, &[usize])]) = match bus {
        "PCI" => (
            "VEN_",
            "DEV_",
            &[("SUBSYS_", &[8]), ("REV_", &[2]), ("CC_", &[4, 6])],
        ),
        "USB" => ("VID_", "PID_", &[("REV_", &[4]), ("MI_", &[2])]),
        _ => return None,
    };
    let mut parts = values.split('&');
    if !parts
        .next()
        .and_then(|value| value.strip_prefix(vendor))
        .is_some_and(|value| hex_field(value, &[4]))
        || !parts
            .next()
            .and_then(|value| value.strip_prefix(device))
            .is_some_and(|value| hex_field(value, &[4]))
        || parts.any(|part| {
            !suffixes.iter().any(|(prefix, widths)| {
                part.strip_prefix(*prefix)
                    .is_some_and(|value| hex_field(value, widths))
            })
        })
    {
        return None;
    }
    Some(normalized)
}

fn hex_field(value: &str, widths: &[usize]) -> bool {
    widths.contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn digest(profile: &Profile) -> Result<String, String> {
    Ok(hex::encode_upper(Sha256::digest(
        serde_json::to_vec(profile).map_err(error)?,
    )))
}

pub(crate) fn save(
    snapshot: &InventorySnapshot,
    instance_id: &str,
    destination: &Path,
) -> Result<(), String> {
    let id = snapshot
        .devices
        .iter()
        .find(|device| device.instance_id.eq_ignore_ascii_case(instance_id))
        .and_then(|device| {
            device
                .hardware_ids
                .iter()
                .find_map(|value| hardware_id(value))
        })
        .ok_or("У выбранного устройства нет подходящего аппаратного ID PCI или USB.")?;
    let profile = Profile {
        schema_version: 1,
        hardware_id: id,
        windows_version: snapshot.computer.windows_version.clone(),
        architecture: snapshot.computer.architecture.clone(),
    };
    let document = Document {
        sha256: digest(&profile)?,
        profile,
    };
    let parent = destination.parent().ok_or("Папка назначения недоступна.")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(error)?;
    serde_json::to_writer_pretty(&mut temporary, &document).map_err(error)?;
    temporary.flush().map_err(error)?;
    temporary.as_file().sync_all().map_err(error)?;
    temporary.persist(destination).map_err(error)?;
    Ok(())
}

pub(crate) fn read_catalog_id(path: &Path) -> Result<String, String> {
    const LIMIT: u64 = 8192;
    if !crate::packages::checked_metadata(path)?
        .is_some_and(|metadata| metadata.is_file() && metadata.len() <= LIMIT)
    {
        return Err("Профиль устройства повреждён или слишком велик.".into());
    }
    let input = File::open(path).map_err(error)?;
    let document: Document = serde_json::from_reader(input.take(LIMIT)).map_err(error)?;
    if document.profile.schema_version != 1 || digest(&document.profile)? != document.sha256 {
        return Err("Контрольная сумма или формат профиля устройства не совпадают.".into());
    }
    hardware_id(&document.profile.hardware_id)
        .ok_or("В профиле нет подходящего аппаратного ID.".into())
}

fn error(error: impl std::fmt::Display) -> String {
    format!("Не удалось обработать профиль устройства ({error}).")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_model_identifiers_are_exported() {
        assert_eq!(
            hardware_id(r"pci\ven_8086&dev_1234&subsys_01028086&rev_01").as_deref(),
            Some(r"PCI\VEN_8086&DEV_1234&SUBSYS_01028086&REV_01"),
        );
        assert!(hardware_id(r"USB\VID_1234&PID_5678&MI_00").is_some());
        assert!(hardware_id(r"USB\VID_1234&PID_5678\SERIAL123").is_none());
        assert!(hardware_id(r"PCI\VEN_8086&DEV_1234&SERIAL_1").is_none());
        assert!(hardware_id(r"SWD\LOCAL-DEVICE").is_none());
    }
}
