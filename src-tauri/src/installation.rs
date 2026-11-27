use crate::inventory::Device;
use crate::packages::{DeviceMatch, DriverReport, PackageReport};
use serde::Serialize;
use std::fs::File;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::SetupGetInfDriverStoreLocationW;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationPreview {
    device_name: String,
    instance_id: String,
    pub current_inf: Option<String>,
    current_provider: Option<String>,
    pub current_version: Option<String>,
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
    oem_source(published_name).is_some()
}

fn oem_source(published_name: &str) -> Option<PathBuf> {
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
        return None;
    }
    let Some(end) = path.iter().position(|item| *item == 0) else {
        return None;
    };
    let path = PathBuf::from(std::ffi::OsString::from_wide(&path[..end]));
    (path.is_absolute()
        && File::open(&path).is_ok_and(|file| file.metadata().is_ok_and(|info| info.is_file())))
    .then_some(path)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverBackup {
    directory: String,
    published_inf: String,
    sha256: String,
    file_count: usize,
    created_at: chrono::DateTime<chrono::Utc>,
}

pub fn backup_current(
    work: &Path,
    instance_id: &str,
    expected_inf: &str,
    expected_version: &str,
) -> Result<DriverBackup, String> {
    use sha2::{Digest, Sha256};
    use std::io::Write;

    let inventory = crate::inventory::scan()?;
    let device = current_binding(&inventory, instance_id, expected_inf, expected_version)?;
    if rollback_state(Some(expected_inf), |_| true) != "source_available" {
        return Err("Для копии требуется установленный пакет OEM.".into());
    }
    let source =
        oem_source(expected_inf).ok_or("Исходный пакет OEM недоступен в хранилище Windows.")?;
    let source_folder = source
        .parent()
        .ok_or("Не удалось определить папку драйвера.")?;
    let name = source
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("Не удалось определить имя INF.")?;
    let root = crate::packages::work_directory(&work.join("backups"))?;
    let staging = tempfile::Builder::new()
        .prefix(".pending-")
        .tempdir_in(&root)
        .map_err(backup_io)?;
    let files = staging.path().join("package");
    std::fs::create_dir(&files).map_err(backup_io)?;

    let report = crate::packages::inspect(&source, &work.join("packages"), &inventory)?;
    let driver = report
        .drivers
        .first()
        .ok_or("В источнике отсутствует пакет драйвера.")?;
    if !driver.files_verified
        || !driver.issues.is_empty()
        || parse_version(expected_version).is_none()
        || parse_version(expected_version)
            != driver.driver_version.as_deref().and_then(parse_version)
        || !driver
            .class_guid
            .as_deref()
            .is_some_and(|id| same_class(id, &device.class_guid))
        || !driver.candidates.iter().any(|candidate| {
            candidate.match_kind == "hardware"
                && candidate.instance_id.eq_ignore_ascii_case(instance_id)
        })
    {
        return Err("Пакет текущего драйвера не прошёл проверку файлов, класса, аппаратного ID или версии. Копия не сохранена.".into());
    }

    crate::packages::copy_backup_files(source_folder, &files, driver)?;
    let after = crate::inventory::scan()?;
    let now = current_binding(&after, instance_id, expected_inf, expected_version)?;
    if !same_class(&now.class_guid, &device.class_guid)
        || now.hardware_ids != device.hardware_ids
        || now.driver_provider != device.driver_provider
        || oem_source(expected_inf).as_ref() != Some(&source)
    {
        return Err(
            "Привязка драйвера изменилась во время копирования. Копия не сохранена.".into(),
        );
    }

    let created_at = chrono::Utc::now();
    let manifest = serde_json::to_vec_pretty(&serde_json::json!({
        "schemaVersion": 1,
        "createdAt": created_at,
        "instanceId": device.instance_id,
        "classGuid": device.class_guid,
        "hardwareIds": device.hardware_ids,
        "publishedInf": expected_inf,
        "driverVersion": expected_version,
        "driverProvider": device.driver_provider,
        "inf": name,
        "catalog": driver.catalog_name,
        "files": driver.files,
    }))
    .map_err(backup_io)?;
    let hash = hex::encode_upper(Sha256::digest(&manifest));
    let mut saved = File::create(staging.path().join("manifest.json")).map_err(backup_io)?;
    saved.write_all(&manifest).map_err(backup_io)?;
    saved.sync_all().map_err(backup_io)?;
    drop(saved);

    let id = staging
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".pending-"))
        .ok_or("Не удалось назначить имя резервной копии.")?;
    let destination = root.join(format!("backup-{id}"));
    std::fs::rename(staging.path(), &destination).map_err(backup_io)?;
    Ok(DriverBackup {
        directory: destination.display().to_string(),
        published_inf: expected_inf.to_owned(),
        sha256: hash,
        file_count: driver.files.len(),
        created_at,
    })
}

fn current_binding<'a>(
    snapshot: &'a crate::inventory::InventorySnapshot,
    instance_id: &str,
    expected_inf: &str,
    expected_version: &str,
) -> Result<&'a Device, String> {
    snapshot
        .devices
        .iter()
        .find(|device| {
            device.is_present
                && device.instance_id.eq_ignore_ascii_case(instance_id)
                && device
                    .driver_inf_path
                    .as_deref()
                    .is_some_and(|inf| inf.eq_ignore_ascii_case(expected_inf))
                && device.driver_version.as_deref() == Some(expected_version)
        })
        .ok_or_else(|| "Текущий драйвер устройства изменился. Откройте план повторно.".into())
}

fn same_class(left: &str, right: &str) -> bool {
    present_class_guid(left)
        && present_class_guid(right)
        && left
            .trim_matches(['{', '}'])
            .eq_ignore_ascii_case(right.trim_matches(['{', '}']))
}

fn backup_io(error: impl std::fmt::Display) -> String {
    format!("Не удалось сохранить резервную копию ({error}).")
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupManifest {
    schema_version: u32,
    instance_id: String,
    class_guid: String,
    hardware_ids: Vec<String>,
    published_inf: String,
    driver_version: String,
    inf: String,
    catalog: String,
    files: Vec<crate::packages::FileEvidence>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedBackup {
    published_inf: String,
    driver_version: String,
    file_count: usize,
    sha256: String,
}

pub fn verify_backup(
    work: &Path,
    directory: &Path,
    expected_sha256: &str,
    instance_id: &str,
) -> Result<VerifiedBackup, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let root = crate::packages::work_directory(&work.join("backups"))?;
    if directory.parent() != Some(root.as_path())
        || !directory
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.strip_prefix("backup-").is_some_and(|id| {
                    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
                })
            })
    {
        return Err("Выбрана папка вне хранилища резервных копий.".into());
    }
    let manifest_path = directory.join("manifest.json");
    let package = directory.join("package");
    use crate::packages::{checked_metadata, checked_relative};
    if !checked_metadata(directory)?.is_some_and(|entry| entry.is_dir())
        || !checked_metadata(&package)?.is_some_and(|entry| entry.is_dir())
        || !checked_metadata(&manifest_path)?.is_some_and(|entry| entry.is_file())
    {
        return Err("В резервной копии отсутствует манифест или папка пакета.".into());
    }

    const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
    let mut raw = Vec::new();
    File::open(&manifest_path)
        .map_err(backup_io)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(backup_io)?;
    if raw.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("Размер манифеста резервной копии превышен.".into());
    }
    let sha256 = hex::encode_upper(Sha256::digest(&raw));
    if !sha256.eq_ignore_ascii_case(expected_sha256) {
        return Err("SHA-256 манифеста отличается от сохранённого.".into());
    }
    let manifest: BackupManifest = serde_json::from_slice(&raw).map_err(backup_io)?;
    if manifest.schema_version != 1
        || !manifest.instance_id.eq_ignore_ascii_case(instance_id)
        || parse_version(&manifest.driver_version).is_none()
        || rollback_state(Some(&manifest.published_inf), |_| true) != "source_available"
    {
        return Err("Манифест копии не соответствует выбранному устройству или формату.".into());
    }

    let inventory = crate::inventory::scan()?;
    let device = inventory
        .devices
        .iter()
        .find(|device| device.is_present && device.instance_id.eq_ignore_ascii_case(instance_id))
        .ok_or("Устройство отсутствует. Подключите его и повторите проверку.")?;
    if !same_class(&manifest.class_guid, &device.class_guid)
        || manifest.hardware_ids.len() != device.hardware_ids.len()
        || !manifest
            .hardware_ids
            .iter()
            .zip(&device.hardware_ids)
            .all(|(old, new)| old.eq_ignore_ascii_case(new))
    {
        return Err("Аппаратные идентификаторы или класс устройства изменились.".into());
    }

    let inf_path = checked_relative(&manifest.inf)?;
    if inf_path.components().count() != 1 {
        return Err("В манифесте указан неверный путь к INF.".into());
    }
    let expected = backup_hashes(&manifest.files)?;
    let mut pending = vec![package.clone()];
    let mut file_count = 0;
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(folder).map_err(backup_io)? {
            let path = entry.map_err(backup_io)?.path();
            let metadata = checked_metadata(&path)?.ok_or("Файл копии исчез во время проверки.")?;
            let relative = path.strip_prefix(&package).map_err(backup_io)?;
            checked_relative(&relative.to_string_lossy())?;
            let key = relative
                .to_string_lossy()
                .replace('/', "\\")
                .to_ascii_lowercase();
            if metadata.is_dir() {
                let prefix = format!("{key}\\");
                if !expected.keys().any(|name| name.starts_with(&prefix)) {
                    return Err("В копии обнаружена лишняя папка.".into());
                }
                pending.push(path);
            } else if metadata.is_file() && expected.contains_key(&key) {
                file_count += 1;
            } else {
                return Err("В копии обнаружен лишний файл.".into());
            }
        }
    }
    if file_count != expected.len() {
        return Err("Состав папки копии отличается от манифеста.".into());
    }

    let checked =
        crate::packages::inspect(&package.join(inf_path), &work.join("packages"), &inventory)?;
    let driver = checked.drivers.first().ok_or("В копии отсутствует INF.")?;
    if !driver.files_verified
        || !driver.issues.is_empty()
        || driver.catalog_name.as_deref() != Some(&manifest.catalog)
        || driver.driver_version.as_deref().and_then(parse_version)
            != parse_version(&manifest.driver_version)
        || !driver
            .class_guid
            .as_deref()
            .is_some_and(|guid| same_class(guid, &manifest.class_guid))
        || !driver.candidates.iter().any(|target| {
            target.match_kind == "hardware" && target.instance_id.eq_ignore_ascii_case(instance_id)
        })
    {
        return Err("Windows не подтвердила подпись или совместимость файла INF из копии.".into());
    }
    if backup_hashes(&driver.files)? != expected {
        return Err("Хеши файлов копии отличаются от сохранённых.".into());
    }
    Ok(VerifiedBackup {
        published_inf: manifest.published_inf,
        driver_version: manifest.driver_version,
        file_count,
        sha256,
    })
}

fn backup_hashes(
    files: &[crate::packages::FileEvidence],
) -> Result<std::collections::HashMap<String, &str>, String> {
    let mut hashes = std::collections::HashMap::new();
    for file in files {
        let key = crate::packages::checked_relative(&file.path)?
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase();
        if file.sha256.len() != 64
            || !file.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            || hashes.insert(key, file.sha256.as_str()).is_some()
        {
            return Err("В манифесте неверный хеш или повтор имени файла.".into());
        }
    }
    if hashes.is_empty() {
        return Err("Манифест не содержит файлов драйвера.".into());
    }
    Ok(hashes)
}

#[cfg(test)]
mod binding_sandbox;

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

    #[test]
    #[ignore = "requires a locally installed OEM package with a supported CAT/INF layout"]
    fn saves_an_installed_oem_package_without_changing_the_device() {
        let inventory = crate::inventory::scan().unwrap();
        let work = tempfile::tempdir().unwrap();
        let mut errors = Vec::new();
        for device in inventory.devices.iter().filter(|device| device.is_present) {
            let (Some(inf), Some(version)) = (&device.driver_inf_path, &device.driver_version)
            else {
                continue;
            };
            if rollback_state(Some(inf), oem_source_is_readable) != "source_available" {
                continue;
            }
            match backup_current(work.path(), &device.instance_id, inf, version) {
                Ok(saved) => {
                    use sha2::{Digest, Sha256};
                    let path = PathBuf::from(saved.directory);
                    let manifest = std::fs::read(path.join("manifest.json")).unwrap();
                    assert_eq!(hex::encode_upper(Sha256::digest(&manifest)), saved.sha256);
                    let record: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
                    assert_eq!(record["publishedInf"], inf.as_str());
                    assert_eq!(record["instanceId"], device.instance_id.as_str());
                    assert_eq!(record["files"].as_array().unwrap().len(), saved.file_count);
                    for file in record["files"].as_array().unwrap() {
                        let contents = std::fs::read(
                            path.join("package").join(file["path"].as_str().unwrap()),
                        )
                        .unwrap();
                        assert_eq!(file["sha256"], hex::encode_upper(Sha256::digest(contents)));
                    }
                    assert!(
                        !std::fs::read_dir(work.path().join("backups"))
                            .unwrap()
                            .filter_map(Result::ok)
                            .any(|item| item
                                .file_name()
                                .to_string_lossy()
                                .starts_with(".pending-"))
                    );
                    let checked =
                        verify_backup(work.path(), &path, &saved.sha256, &device.instance_id)
                            .unwrap();
                    assert_eq!(checked.file_count, saved.file_count);
                    assert!(
                        verify_backup(work.path(), &path, &"0".repeat(64), &device.instance_id)
                            .is_err()
                    );
                    assert!(
                        verify_backup(work.path(), &path, &saved.sha256, "ANOTHER-DEVICE").is_err()
                    );

                    let extra = path.join("package").join("unexpected.txt");
                    std::fs::write(&extra, b"extra").unwrap();
                    assert!(
                        verify_backup(work.path(), &path, &saved.sha256, &device.instance_id)
                            .is_err()
                    );
                    std::fs::remove_file(&extra).unwrap();

                    let copied_inf = path.join("package").join(record["inf"].as_str().unwrap());
                    let original_inf = std::fs::read(&copied_inf).unwrap();
                    let mut changed = original_inf.clone();
                    changed[0] ^= 1;
                    std::fs::write(&copied_inf, &changed).unwrap();
                    assert!(
                        verify_backup(work.path(), &path, &saved.sha256, &device.instance_id)
                            .is_err()
                    );
                    std::fs::write(&copied_inf, &original_inf).unwrap();
                    assert!(
                        verify_backup(work.path(), &path, &saved.sha256, &device.instance_id)
                            .is_ok()
                    );
                    assert!(
                        backup_current(work.path(), &device.instance_id, inf, "0.0.0.0").is_err()
                    );
                    assert_eq!(
                        std::fs::read_dir(work.path().join("backups"))
                            .unwrap()
                            .count(),
                        1
                    );
                    println!(
                        "Verified {} files in backup of {} ({})",
                        saved.file_count, inf, device.class_name
                    );
                    return;
                }
                Err(error) => {
                    errors.push(format!("{inf}: {error}"));
                    if errors.len() == 20 {
                        break;
                    }
                }
            }
        }
        panic!("No supported existing OEM package: {errors:?}");
    }
}
