use crate::inventory::Device;
use crate::packages::{DeviceMatch, DriverReport, PackageReport};
use serde::Serialize;
use std::fs::File;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::SetupGetInfDriverStoreLocationW;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationPreview {
    device_name: String,
    instance_id: String,
    current_inf: Option<String>,
    current_provider: Option<String>,
    current_version: Option<String>,
    proposed_inf: String,
    proposed_provider: Option<String>,
    proposed_version: Option<String>,
    package_sha256: String,
    match_kind: &'static str,
    matched_id: String,
    files_verified: bool,
    rollback_state: &'static str,
    blockers: Vec<&'static str>,
}

pub fn preview(
    device: &Device,
    driver: &DriverReport,
    evidence: &DeviceMatch,
    report: &PackageReport,
) -> Result<InstallationPreview, String> {
    let mut blockers = Vec::new();
    if !device.is_present
        || !evidence
            .instance_id
            .eq_ignore_ascii_case(&device.instance_id)
    {
        return Err(
            "Устройство изменилось или отключено. Повторите сканирование и проверку пакета.".into(),
        );
    }
    let exact = device
        .hardware_ids
        .iter()
        .any(|id| id.eq_ignore_ascii_case(&evidence.matched_id));
    let compatible = device
        .compatible_ids
        .iter()
        .any(|id| id.eq_ignore_ascii_case(&evidence.matched_id));
    if !exact && !compatible {
        return Err("Совпадение больше не подтверждается. Проверьте пакет повторно.".into());
    }
    if !driver.files_verified || !driver.issues.is_empty() {
        blockers.push("package_unverified");
    }
    if evidence.match_kind != "hardware" || !exact {
        blockers.push("compatible_id_only");
    }
    match driver.class_guid.as_deref() {
        Some(guid) if present_class_guid(guid) && present_class_guid(&device.class_guid) => {
            if !guid
                .trim_matches(['{', '}'])
                .eq_ignore_ascii_case(device.class_guid.trim_matches(['{', '}']))
            {
                blockers.push("class_mismatch");
            }
        }
        _ => blockers.push("class_unknown"),
    }
    match (
        driver.driver_version.as_deref().and_then(parse_version),
        device.driver_version.as_deref().and_then(parse_version),
    ) {
        (Some(proposed), Some(current)) if proposed <= current => {
            blockers.push("same_or_older_version")
        }
        (Some(_), Some(_)) => {}
        _ => blockers.push("version_unknown"),
    }
    if device.problem_code != Some(0) {
        blockers.push("device_problem");
    }

    let rollback_state = rollback_state(device.driver_inf_path.as_deref(), oem_source_is_readable);
    blockers.push(if rollback_state == "source_available" {
        "backup_not_created"
    } else {
        rollback_state
    });
    blockers.push("lab_only");
    Ok(InstallationPreview {
        device_name: device.name.clone(),
        instance_id: device.instance_id.clone(),
        current_inf: device.driver_inf_path.clone(),
        current_provider: device.driver_provider.clone(),
        current_version: device.driver_version.clone(),
        proposed_inf: driver.inf_path.clone(),
        proposed_provider: driver.driver_provider.clone(),
        proposed_version: driver.driver_version.clone(),
        package_sha256: report.sha256.clone(),
        match_kind: if evidence.match_kind == "hardware" && exact {
            "hardware"
        } else {
            "compatible"
        },
        matched_id: evidence.matched_id.clone(),
        files_verified: driver.files_verified,
        rollback_state,
        blockers,
    })
}

fn present_class_guid(value: &str) -> bool {
    !value.is_empty() && value.trim_matches(['{', '}']) != "00000000-0000-0000-0000-000000000000"
}

fn parse_version(value: &str) -> Option<[u16; 4]> {
    let fields: Vec<_> = value
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    fields.try_into().ok()
}

fn rollback_state(
    current_inf: Option<&str>,
    source_readable: impl FnOnce(&str) -> bool,
) -> &'static str {
    let Some(inf) = current_inf.filter(|name| !name.is_empty()) else {
        return "no_current_package";
    };
    let name = inf.to_ascii_lowercase();
    if !name.ends_with(".inf")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return "source_unavailable";
    }
    let is_oem = name
        .strip_prefix("oem")
        .and_then(|tail| tail.strip_suffix(".inf"))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()));
    if !is_oem {
        return "inbox_package";
    }
    if source_readable(inf) {
        "source_available"
    } else {
        "source_unavailable"
    }
}

fn oem_source_is_readable(published_name: &str) -> bool {
    let name: Vec<_> = published_name.encode_utf16().chain(Some(0)).collect();
    let mut path = [0u16; 260];
    let success = unsafe {
        SetupGetInfDriverStoreLocationW(
            name.as_ptr(),
            null_mut(),
            null(),
            path.as_mut_ptr(),
            path.len() as u32,
            null_mut(),
        )
    };
    if success == 0 {
        return false;
    }
    let Some(end) = path.iter().position(|item| *item == 0) else {
        return false;
    };
    let path = PathBuf::from(std::ffi::OsString::from_wide(&path[..end]));
    path.is_absolute()
        && File::open(path).is_ok_and(|file| file.metadata().is_ok_and(|info| info.is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_use_numeric_order_and_require_four_fields() {
        assert!(parse_version("1.10.0.0") > parse_version("1.9.0.0"));
        assert_eq!(parse_version("1.1.0"), None);
        assert_eq!(parse_version("1.1.0.65536"), None);
    }

    #[test]
    fn rollback_distinguishes_a_readable_oem_source_from_a_backup() {
        assert_eq!(
            rollback_state(None, |_| unreachable!()),
            "no_current_package"
        );
        assert_eq!(
            rollback_state(Some("disk.inf"), |_| unreachable!()),
            "inbox_package"
        );
        assert_eq!(
            rollback_state(Some("c:\\oem13.inf"), |_| unreachable!()),
            "source_unavailable"
        );
        assert_eq!(
            rollback_state(Some("OEM13.INF"), |_| false),
            "source_unavailable"
        );
        assert_eq!(
            rollback_state(Some("OEM13.INF"), |_| true),
            "source_available"
        );
    }

    #[test]
    fn inspected_inf_produces_a_read_only_plan_for_its_exact_device() {
        let inventory = crate::inventory::scan().unwrap();
        let (device, hardware_id) = inventory
            .devices
            .iter()
            .filter(|device| device.is_present && device.class_name == "System")
            .find_map(|device| {
                device
                    .hardware_ids
                    .iter()
                    .find(|id| {
                        id.len() < 200
                            && id.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || b"\\&_-".contains(&byte)
                            })
                    })
                    .map(|id| (device, id))
            })
            .expect("a present System device with a safe fixture ID");
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("plan-fixture.inf");
        std::fs::write(
            &path,
            format!(
                r#"[Version]
Signature="$Windows NT$"
Class=System
ClassGuid={class_guid}
Provider="Test Publisher"
DriverVer=01/02/2025,12.34.56.78
[Manufacturer]
"Test Publisher"=TestModels,NTamd64
[TestModels.NTamd64]
"Fixture Model"=TestInstall,{hardware_id}
[TestInstall.NT]
[TestInstall.NT.Services]
"#,
                class_guid = if device.class_guid.starts_with('{') {
                    device.class_guid.clone()
                } else {
                    format!("{{{}}}", device.class_guid)
                },
            ),
        )
        .unwrap();
        let report = crate::packages::inspect(&path, work.path(), &inventory).unwrap();
        let driver = &report.drivers[0];
        let evidence = driver
            .candidates
            .iter()
            .find(|item| item.instance_id == device.instance_id)
            .unwrap();
        let plan = preview(device, driver, evidence, &report).unwrap();
        assert_eq!(plan.proposed_version.as_deref(), Some("12.34.56.78"));
        assert_eq!(plan.proposed_provider.as_deref(), Some("Test Publisher"));
        assert_eq!(plan.instance_id, device.instance_id);
        assert_eq!(plan.match_kind, "hardware");
        assert!(plan.blockers.contains(&"package_unverified"));
        assert!(plan.blockers.contains(&"lab_only"));
        assert!(!plan.blockers.contains(&"class_mismatch"));
    }
}
