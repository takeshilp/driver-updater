use crate::inventory::Device;
use crate::packages::{DeviceMatch, DriverReport, PackageReport};
use serde::Serialize;
use std::fs::File;
use std::io::Read;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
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
    inspection_id: String,
    match_kind: &'static str,
    matched_id: String,
    install_sections: Vec<String>,
    target_windows: String,
    target_architecture: String,
    files_verified: bool,
    rollback_state: &'static str,
    pub(crate) blockers: Vec<&'static str>,
}

impl InstallationPreview {
    pub(crate) fn allows_update(&self, current_inf: &str, current_version: &str) -> bool {
        self.blockers
            .iter()
            .all(|code| *code == "backup_not_created")
            && self
                .current_inf
                .as_deref()
                .is_some_and(|value| value.eq_ignore_ascii_case(current_inf))
            && self.current_version.as_deref() == Some(current_version)
    }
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
    if evidence.install_sections.len() != 1 {
        blockers.push("ambiguous_inf");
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
    let mut rollback_state =
        rollback_state(device.driver_inf_path.as_deref(), oem_source_is_readable);
    if rollback_state == "inbox_package" {
        rollback_state = if device
            .driver_inf_path
            .as_deref()
            .is_some_and(oem_source_is_readable)
        {
            "inbox_available"
        } else {
            "source_unavailable"
        };
    }
    match (
        driver.driver_version.as_deref().and_then(parse_version),
        device.driver_version.as_deref().and_then(parse_version),
    ) {
        (Some(proposed), Some(current))
            if rollback_state != "inbox_available" && proposed <= current =>
        {
            blockers.push("same_or_older_version")
        }
        (Some(_), Some(_)) => {}
        _ => blockers.push("version_unknown"),
    }
    if device.problem_code != Some(0) {
        blockers.push("device_problem");
    }

    blockers.push(
        if matches!(rollback_state, "source_available" | "inbox_available") {
            "backup_not_created"
        } else {
            rollback_state
        },
    );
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
        inspection_id: report.inspection_id.clone(),
        match_kind: if evidence.match_kind == "hardware" && exact {
            "hardware"
        } else {
            "compatible"
        },
        matched_id: evidence.matched_id.clone(),
        install_sections: evidence.install_sections.clone(),
        target_windows: report.target_windows.clone(),
        target_architecture: report.target_architecture.clone(),
        files_verified: driver.files_verified,
        rollback_state,
        blockers,
    })
}

fn present_class_guid(value: &str) -> bool {
    !value.is_empty() && value.trim_matches(['{', '}']) != "00000000-0000-0000-0000-000000000000"
}

pub(crate) fn parse_version(value: &str) -> Option<[u16; 4]> {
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
    if !is_oem_inf(&name) {
        return "inbox_package";
    }
    if source_readable(inf) {
        "source_available"
    } else {
        "source_unavailable"
    }
}

/// The candidate binds the device: its INF lists one of the device's hardware IDs, or exactly the ID Windows matched when it chose
/// the driver (`DEVPKEY_Device_MatchingDeviceId`; AMD chipset and some audio drivers are matched through a compatible ID).
pub(crate) fn binds(
    candidate: &crate::packages::DeviceMatch,
    instance_id: &str,
    matching_id: Option<&str>,
) -> bool {
    candidate.instance_id.eq_ignore_ascii_case(instance_id)
        && (candidate.match_kind == "hardware"
            || matching_id.is_some_and(|id| candidate.matched_id.eq_ignore_ascii_case(id)))
}

/// True for a driver-store published name such as `oem13.inf` (case-insensitive).
pub(crate) fn is_oem_inf(name: &str) -> bool {
    name.to_ascii_lowercase()
        .strip_prefix("oem")
        .and_then(|tail| tail.strip_suffix(".inf"))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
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
    let end = path.iter().position(|item| *item == 0)?;
    let path = PathBuf::from(std::ffi::OsString::from_wide(&path[..end]));
    (path.is_absolute()
        && File::open(&path).is_ok_and(|file| file.metadata().is_ok_and(|info| info.is_file())))
    .then_some(path)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverBackup {
    pub(crate) instance_id: String,
    directory: String,
    published_inf: String,
    driver_version: String,
    sha256: Option<String>,
    file_count: usize,
    inbox: bool,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

pub fn backup_current(
    work: &Path,
    instance_id: &str,
    expected_inf: &str,
    expected_version: &str,
) -> Result<DriverBackup, String> {
    backup_current_cancellable(
        work,
        instance_id,
        expected_inf,
        expected_version,
        &AtomicBool::new(false),
    )
}

/// Free space kept on top of the two copies of a package that a backup needs.
const BACKUP_RESERVE: u64 = 1024 * 1024 * 1024;

/// Refuses a backup before any copying: the driver-store folder of the package must fit the payload limit and the disk must hold
/// two copies of it (inspection stages one, the backup is the other) plus a reserve. Returns a code for the batch report and a message.
pub(crate) fn backup_preflight(
    work: &Path,
    source_folder: &Path,
) -> Result<(), (&'static str, String)> {
    let bytes = folder_bytes(source_folder).map_err(|error| {
        (
            "failed",
            format!("Не удалось определить размер пакета драйвера ({error}). Копия не сохранена."),
        )
    })?;
    space_rule(bytes, free_bytes(work))
}

fn space_rule(bytes: u64, free: Option<u64>) -> Result<(), (&'static str, String)> {
    const MIB: u64 = 1024 * 1024;
    if bytes > crate::packages::MAX_DIRECT_PAYLOAD {
        return Err((
            "too_large",
            format!(
                "Пакет драйвера занимает {} МБ; копии больше {} МБ не поддерживаются. Копия не сохранена.",
                bytes.div_ceil(MIB),
                crate::packages::MAX_DIRECT_PAYLOAD / MIB
            ),
        ));
    }
    match free {
        Some(free) if free < bytes.saturating_mul(2).saturating_add(BACKUP_RESERVE) => Err((
            "no_space",
            format!(
                "Недостаточно места на диске: нужно около {} МБ, свободно {} МБ. Копия не сохранена.",
                bytes
                    .saturating_mul(2)
                    .saturating_add(BACKUP_RESERVE)
                    .div_ceil(MIB),
                free / MIB
            ),
        )),
        // shortcut: an unreadable free-space figure does not block the copy, which then fails cleanly by itself; add a hard refusal if that is ever seen
        _ => Ok(()),
    }
}

// shortcut: the driver-store folder size is an upper bound of the INF payload (it also holds the PNF), so a payload just under 1 GiB can
// be refused as too large; measure the payload if that happens
fn folder_bytes(folder: &Path) -> Result<u64, String> {
    let mut total = 0u64;
    let mut pending = vec![folder.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).map_err(backup_read_error)? {
            let path = entry.map_err(backup_read_error)?.path();
            let metadata = crate::packages::checked_metadata(&path)?
                .ok_or("Файл пакета исчез во время подсчёта размера.")?;
            if metadata.is_dir() {
                pending.push(path);
            } else {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    Ok(total)
}

/// True when `folder` holds a regular file that `listed` does not name but `is_member` accepts (a signed file the evidence lacks).
/// Other files (the PNF, runtime leftovers) are not signed by the catalog and pass.
fn has_unlisted_signed_file(
    folder: &Path,
    listed: &[crate::packages::FileEvidence],
    is_member: impl Fn(&Path) -> bool,
) -> Result<bool, String> {
    let listed: std::collections::HashSet<_> = listed
        .iter()
        .map(|file| file.path.replace('/', "\\").to_lowercase())
        .collect();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).map_err(backup_read_error)? {
            let path = entry.map_err(backup_read_error)?.path();
            let metadata = crate::packages::checked_metadata(&path)?
                .ok_or("Файл пакета исчез во время проверки состава.")?;
            if metadata.is_dir() {
                pending.push(path);
                continue;
            }
            let relative = path.strip_prefix(folder).unwrap_or(&path);
            if metadata.is_file()
                && !listed.contains(&relative.to_string_lossy().to_lowercase())
                && is_member(&path)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn free_bytes(work: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = work.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: `path` is NUL-terminated and `free` outlives the call; the two optional outputs are null.
    let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, null_mut(), null_mut()) };
    (ok != 0).then_some(free)
}

pub(crate) fn backup_current_cancellable(
    work: &Path,
    instance_id: &str,
    expected_inf: &str,
    expected_version: &str,
    cancel: &AtomicBool,
) -> Result<DriverBackup, String> {
    use sha2::{Digest, Sha256};
    use std::io::Write;

    let inventory = crate::inventory::scan()?;
    let device = current_binding(&inventory, instance_id, expected_inf, expected_version)?;
    let inbox = rollback_state(Some(expected_inf), |_| true) == "inbox_package";
    if !inbox && rollback_state(Some(expected_inf), |_| true) != "source_available" {
        return Err("Не удалось определить текущий пакет драйвера.".into());
    }
    let source =
        oem_source(expected_inf).ok_or("Исходный пакет недоступен в хранилище Windows.")?;
    let source_folder = source
        .parent()
        .ok_or("Не удалось определить папку драйвера.")?;
    let name = source
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("Не удалось определить имя INF.")?;
    if !inbox {
        backup_preflight(work, source_folder).map_err(|(_, message)| message)?;
    }
    let root = crate::packages::work_directory(&work.join("backups"))?;
    let staging = tempfile::Builder::new()
        .prefix(".pending-")
        .tempdir_in(&root)
        .map_err(backup_io)?;
    let (anchor, catalog, copied_files) = if inbox {
        let (anchor, _) =
            recovery::inbox_anchor(instance_id, expected_inf, expected_version, true)?;
        (Some(anchor), String::new(), Vec::new())
    } else {
        let files = staging.path().join("package");
        std::fs::create_dir(&files).map_err(backup_io)?;

        let mut report = crate::packages::inspect_cancellable(
            &source,
            &work.join("packages"),
            &inventory,
            cancel,
        )?;
        let driver = report
            .drivers
            .pop()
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
                binds(candidate, instance_id, device.matching_device_id.as_deref())
            })
        {
            return Err("Пакет текущего драйвера не прошёл проверку файлов, класса, аппаратного ID или версии. Копия не сохранена.".into());
        }

        crate::packages::copy_backup_files(source_folder, &files, &driver, cancel)?;
        let catalog = driver
            .catalog_name
            .ok_or("В текущем пакете отсутствует CAT.")?;
        // The evidence is what the INF's own sections copy; if Windows staged another signed file, the copy would be incomplete.
        let catalog_path = source_folder.join(&catalog);
        if has_unlisted_signed_file(source_folder, &driver.files, |file| {
            crate::packages::catalog_member(&catalog_path, file)
        })? {
            return Err("Пакет в хранилище Windows содержит подписанные файлы, которых нет в проверенном составе. Копия не сохранена.".into());
        }
        (None, catalog, driver.files)
    };
    let after = crate::inventory::scan()?;
    let now = current_binding(&after, instance_id, expected_inf, expected_version)?;
    if !same_class(&now.class_guid, &device.class_guid)
        || now.hardware_ids != device.hardware_ids
        || now.driver_provider != device.driver_provider
        || now.matching_device_id != device.matching_device_id
        || oem_source(expected_inf).as_ref() != Some(&source)
    {
        return Err(
            "Привязка драйвера изменилась во время копирования. Копия не сохранена.".into(),
        );
    }

    let created_at = OffsetDateTime::now_utc();
    let manifest = serde_json::to_vec_pretty(&serde_json::json!({
        "schemaVersion": if inbox { 3 } else { 2 },
        "createdAt": created_at.format(&Rfc3339).map_err(backup_io)?,
        "instanceId": device.instance_id,
        "classGuid": device.class_guid,
        "hardwareIds": device.hardware_ids,
        "matchingDeviceId": device.matching_device_id,
        "publishedInf": expected_inf,
        "driverVersion": expected_version,
        "driverProvider": device.driver_provider,
        "inf": name,
        "catalog": catalog,
        "files": copied_files,
        "inbox": anchor,
    }))
    .map_err(backup_io)?;
    let hash = hex::encode_upper(Sha256::digest(&manifest));
    let mut saved = File::create(staging.path().join("manifest.json")).map_err(backup_io)?;
    saved.write_all(&manifest).map_err(backup_io)?;
    saved.sync_all().map_err(backup_io)?;
    drop(saved);
    let mut checksum = File::create(staging.path().join("manifest.sha256")).map_err(backup_io)?;
    checksum.write_all(hash.as_bytes()).map_err(backup_io)?;
    checksum.sync_all().map_err(backup_io)?;
    drop(checksum);

    // After the rename the copy is saved and must be reported as saved, so this is the last place a cancel is honoured.
    if cancel.load(Ordering::Acquire) {
        return Err("Операция отменена.".into());
    }
    let id = staging
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".pending-"))
        .ok_or("Не удалось назначить имя резервной копии.")?;
    let destination = root.join(format!("backup-{id}"));
    std::fs::rename(staging.path(), &destination).map_err(backup_io)?;
    Ok(DriverBackup {
        instance_id: device.instance_id.clone(),
        directory: destination.display().to_string(),
        published_inf: expected_inf.to_owned(),
        driver_version: expected_version.to_owned(),
        sha256: Some(hash),
        file_count: copied_files.len(),
        inbox,
        created_at,
    })
}

pub(crate) fn current_binding<'a>(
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
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    instance_id: String,
    class_guid: String,
    hardware_ids: Vec<String>,
    /// Older copies have no such key: they bind by a hardware ID only.
    #[serde(default)]
    matching_device_id: Option<String>,
    published_inf: String,
    driver_version: String,
    inf: String,
    catalog: String,
    files: Vec<crate::packages::FileEvidence>,
    inbox: Option<recovery::InboxAnchor>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedBackup {
    published_inf: String,
    pub(crate) driver_version: String,
    file_count: usize,
    sha256: String,
    original_hash_checked: bool,
    inbox: bool,
    pub(crate) restore_supported: bool,
    #[serde(skip)]
    pub(crate) expected_driver: history::ExpectedDriver,
}

fn is_backup_directory(directory: &Path) -> bool {
    directory
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("backup-"))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

fn read_backup_file(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    if !crate::packages::checked_metadata(path)?.is_some_and(|entry| entry.is_file()) {
        return Err("В резервной копии отсутствует файл манифеста или контрольной суммы.".into());
    }
    let mut raw = Vec::new();
    File::open(path)
        .map_err(backup_read_error)?
        .take(limit + 1)
        .read_to_end(&mut raw)
        .map_err(backup_read_error)?;
    if raw.len() as u64 > limit {
        return Err("Превышен допустимый размер файла манифеста или контрольной суммы.".into());
    }
    Ok(raw)
}

fn backup_read_error(error: impl std::fmt::Display) -> String {
    format!("Не удалось прочитать резервную копию ({error}).")
}

fn stored_backup_hash(directory: &Path) -> Result<String, String> {
    let bytes = read_backup_file(&directory.join("manifest.sha256"), 64)?;
    if bytes.len() != 64 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err("Контрольная сумма манифеста повреждена.".into());
    }
    String::from_utf8(bytes).map_err(backup_read_error)
}

fn read_backup_manifest(directory: &Path) -> Result<(BackupManifest, Vec<u8>), String> {
    if !crate::packages::checked_metadata(directory)?.is_some_and(|entry| entry.is_dir()) {
        return Err("Папка резервной копии недоступна.".into());
    }
    let raw = read_backup_file(&directory.join("manifest.json"), 16 * 1024 * 1024)?;
    let manifest = serde_json::from_slice(&raw).map_err(backup_read_error)?;
    Ok((manifest, raw))
}

fn backup_root(work: &Path) -> Result<Option<PathBuf>, String> {
    let root = work.join("backups");
    match crate::packages::checked_metadata(&root)? {
        Some(entry) if entry.is_dir() => std::fs::canonicalize(root)
            .map(Some)
            .map_err(backup_read_error),
        Some(_) => Err("Хранилище резервных копий не является папкой.".into()),
        None => Ok(None),
    }
}

/// The `sha256` a listed copy carries: the stored manifest hash for schemas 2 and 3, none for schema 1. The delete binds to it.
fn listed_hash(manifest: &BackupManifest, directory: &Path) -> Option<String> {
    if matches!(manifest.schema_version, 2 | 3) {
        stored_backup_hash(directory).ok()
    } else {
        None
    }
}

pub fn list_backups(work: &Path, instance_id: Option<&str>) -> Result<Vec<DriverBackup>, String> {
    let Some(root) = backup_root(work)? else {
        return Ok(Vec::new());
    };
    let mut backups = Vec::new();
    for entry in std::fs::read_dir(root).map_err(backup_read_error)? {
        let directory = entry.map_err(backup_read_error)?.path();
        if !is_backup_directory(&directory) {
            continue;
        }
        let Ok((manifest, _)) = read_backup_manifest(&directory) else {
            continue;
        };
        if instance_id.is_some_and(|id| !manifest.instance_id.eq_ignore_ascii_case(id)) {
            continue;
        }
        let sha256 = listed_hash(&manifest, &directory);
        backups.push(DriverBackup {
            instance_id: manifest.instance_id,
            directory: directory.display().to_string(),
            published_inf: manifest.published_inf,
            driver_version: manifest.driver_version,
            sha256,
            file_count: manifest.files.len(),
            inbox: manifest.schema_version == 3,
            created_at: manifest.created_at,
        });
    }
    backups.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then(left.directory.cmp(&right.directory))
    });
    Ok(backups)
}

pub fn verify_backup(
    work: &Path,
    directory: &Path,
    expected_sha256: Option<&str>,
    instance_id: &str,
) -> Result<VerifiedBackup, String> {
    checked_backup(work, work, directory, expected_sha256, instance_id).map(|(result, _, _)| result)
}

pub(crate) fn package_fingerprint(driver: &DriverReport) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let hashes = backup_hashes(&driver.files)?;
    let files: std::collections::BTreeMap<_, _> = hashes.into_iter().collect();
    let mut digest = Sha256::new();
    for (path, digest_hex) in files {
        digest.update(path.as_bytes());
        digest.update([0]);
        digest.update(digest_hex.to_ascii_uppercase().as_bytes());
    }
    Ok(hex::encode_upper(digest.finalize()))
}

fn checked_backup(
    work: &Path,
    inspection_work: &Path,
    directory: &Path,
    expected_sha256: Option<&str>,
    instance_id: &str,
) -> Result<(VerifiedBackup, BackupManifest, Option<DriverReport>), String> {
    use crate::packages::{checked_metadata, checked_relative};
    use sha2::{Digest, Sha256};

    let root = backup_root(work)?.ok_or("Хранилище резервных копий не найдено.")?;
    if directory.parent() != Some(root.as_path()) || !is_backup_directory(directory) {
        return Err("Выбрана папка вне хранилища резервных копий.".into());
    }
    let (manifest, raw) = read_backup_manifest(directory)?;
    let inbox = manifest.schema_version == 3;
    let kind = rollback_state(Some(&manifest.published_inf), |_| true);
    if !matches!(manifest.schema_version, 1..=3)
        || !manifest.instance_id.eq_ignore_ascii_case(instance_id)
        || parse_version(&manifest.driver_version).is_none()
        || (inbox && kind != "inbox_package")
        || (!inbox && (kind != "source_available" || manifest.inbox.is_some()))
    {
        return Err("Манифест копии не соответствует выбранному устройству или формату.".into());
    }
    let sha256 = hex::encode_upper(Sha256::digest(&raw));
    let stored = (matches!(manifest.schema_version, 2 | 3)
        || checked_metadata(&directory.join("manifest.sha256"))?.is_some())
    .then(|| stored_backup_hash(directory))
    .transpose()?;
    if expected_sha256
        .into_iter()
        .chain(stored.as_deref())
        .any(|expected| !sha256.eq_ignore_ascii_case(expected))
    {
        return Err("SHA-256 манифеста отличается от сохранённого.".into());
    }
    let original_hash_checked = expected_sha256.is_some() || stored.is_some();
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

    let package = directory.join("package");
    if inbox {
        if !manifest.files.is_empty()
            || !manifest.catalog.is_empty()
            || checked_metadata(&package)?.is_some()
            || !manifest.inf.eq_ignore_ascii_case(&manifest.published_inf)
        {
            return Err("Запись встроенного драйвера содержит посторонние данные.".into());
        }
        let expected = manifest
            .inbox
            .as_ref()
            .ok_or("Запись встроенного драйвера повреждена.")?;
        let (actual, _) = recovery::inbox_anchor(
            instance_id,
            &manifest.published_inf,
            &manifest.driver_version,
            false,
        )?;
        if &actual != expected {
            return Err("Встроенный драйвер изменился после сохранения записи.".into());
        }
        return Ok((
            VerifiedBackup {
                published_inf: manifest.published_inf.clone(),
                driver_version: manifest.driver_version.clone(),
                file_count: 0,
                sha256,
                original_hash_checked,
                inbox: true,
                restore_supported: true,
                expected_driver: history::ExpectedDriver::Inbox {
                    inf: manifest.published_inf.clone(),
                    anchor: actual,
                },
            },
            manifest,
            None,
        ));
    }

    if !checked_metadata(&package)?.is_some_and(|entry| entry.is_dir()) {
        return Err("В резервной копии отсутствует папка пакета.".into());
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

    let driver = inspect_recovery_package(
        &package.join(inf_path),
        inspection_work,
        &inventory,
        &manifest,
        instance_id,
        &expected,
    )?;
    let result = VerifiedBackup {
        published_inf: manifest.published_inf.clone(),
        driver_version: manifest.driver_version.clone(),
        file_count,
        sha256,
        original_hash_checked,
        restore_supported: manifest.schema_version == 2,
        expected_driver: history::ExpectedDriver::Oem {
            fingerprint: package_fingerprint(&driver)?,
        },
        inbox: false,
    };
    Ok((result, manifest, Some(driver)))
}

fn inspect_recovery_package(
    inf: &Path,
    work: &Path,
    inventory: &crate::inventory::InventorySnapshot,
    manifest: &BackupManifest,
    instance_id: &str,
    expected: &std::collections::HashMap<String, &str>,
) -> Result<DriverReport, String> {
    let mut checked = crate::packages::inspect(inf, &work.join("packages"), inventory)?;
    let driver = checked.drivers.pop().ok_or("В копии отсутствует INF.")?;
    if !driver.files_verified
        || !driver.issues.is_empty()
        || driver.catalog_name.as_deref() != Some(&manifest.catalog)
        || driver.driver_version.as_deref().and_then(parse_version)
            != parse_version(&manifest.driver_version)
        || !driver
            .class_guid
            .as_deref()
            .is_some_and(|guid| same_class(guid, &manifest.class_guid))
        || !driver
            .candidates
            .iter()
            .any(|target| binds(target, instance_id, manifest.matching_device_id.as_deref()))
    {
        return Err("Windows не подтвердила подпись или совместимость файла INF из копии.".into());
    }
    if &backup_hashes(&driver.files)? != expected {
        return Err("Хеши файлов копии отличаются от сохранённых.".into());
    }
    Ok(driver)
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

pub(crate) mod backup_all;
pub use backup_all::{BackupAllProgress, BackupAllReport};
pub(crate) mod history;
mod library;
pub use library::{
    LibraryBackup, claim_instance, delete_backup, leftovers, list_with_sizes, remove_leftovers,
};
mod recovery;
pub(crate) mod restore_point;
pub(crate) mod restore_process;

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
    fn a_signed_store_file_missing_from_the_evidence_refuses_the_backup() {
        let folder = tempfile::tempdir().unwrap();
        for name in ["a.inf", "a.cat", "extra.sys", "a.PNF"] {
            std::fs::write(folder.path().join(name), name).unwrap();
        }
        std::fs::create_dir(folder.path().join("sub")).unwrap();
        std::fs::write(folder.path().join("sub").join("deep.dll"), "x").unwrap();
        let evidence = |paths: &[&str]| -> Vec<crate::packages::FileEvidence> {
            paths
                .iter()
                .map(|path| crate::packages::FileEvidence {
                    path: path.to_string(),
                    sha256: String::new(),
                })
                .collect()
        };
        let name_of = |file: &Path| file.file_name().unwrap().to_string_lossy().into_owned();
        let listed = evidence(&["A.INF", "a.cat", "EXTRA.sys", "a.PNF", "sub\\Deep.dll"]);
        // Everything is in the evidence: nothing to refuse, whatever the catalog says.
        assert!(!has_unlisted_signed_file(folder.path(), &listed, |_| true).unwrap());
        // `extra.sys` and the subfolder file are missing from the evidence: refused when the catalog signs one, ignored when it does not.
        let short = evidence(&["a.inf", "a.cat", "a.PNF"]);
        assert!(
            has_unlisted_signed_file(folder.path(), &short, |file| name_of(file) == "extra.sys")
                .unwrap()
        );
        assert!(
            has_unlisted_signed_file(folder.path(), &short, |file| name_of(file) == "deep.dll")
                .unwrap()
        );
        assert!(!has_unlisted_signed_file(folder.path(), &short, |_| false).unwrap());
    }

    #[test]
    fn binding_accepts_hardware_or_the_id_windows_matched() {
        let candidate = |instance: &str, kind: &'static str, id: &str| DeviceMatch {
            instance_id: instance.into(),
            name: String::new(),
            matched_id: id.into(),
            install_sections: Vec::new(),
            match_kind: kind,
        };
        let hardware = candidate("PCI\\DEV\\1", "hardware", "PCI\\VEN_1&DEV_2&SUBSYS_3");
        let compatible = candidate("PCI\\DEV\\1", "compatible", "PCI\\VEN_1&DEV_2");
        // A hardware candidate binds whatever the manifest recorded (old copies record nothing).
        assert!(binds(&hardware, "pci\\dev\\1", None));
        assert!(binds(&hardware, "PCI\\DEV\\1", Some("PCI\\OTHER")));
        // A compatible candidate binds only for exactly the recorded ID.
        assert!(binds(&compatible, "PCI\\DEV\\1", Some("pci\\ven_1&dev_2")));
        assert!(!binds(&compatible, "PCI\\DEV\\1", Some("PCI\\VEN_1")));
        assert!(!binds(&compatible, "PCI\\DEV\\1", None));
        // Another device never binds.
        assert!(!binds(&hardware, "PCI\\DEV\\2", None));
        assert!(!binds(&compatible, "PCI\\DEV\\2", Some("PCI\\VEN_1&DEV_2")));
    }

    #[test]
    fn manifest_without_matching_device_id_reads_as_none() {
        let manifest = |extra: &str| {
            format!(
                r#"{{"schemaVersion":2,"createdAt":"2026-12-12T10:00:00Z","instanceId":"PCI\\X","classGuid":"{{0}}",
                "hardwareIds":["PCI\\X"],{extra}"publishedInf":"oem1.inf","driverVersion":"1.0.0.0","inf":"a.inf","catalog":"a.cat",
                "files":[],"inbox":null}}"#
            )
        };
        let old: BackupManifest = serde_json::from_str(&manifest("")).unwrap();
        assert_eq!(old.matching_device_id, None);
        let new: BackupManifest =
            serde_json::from_str(&manifest(r#""matchingDeviceId":"PCI\\VEN_1","#)).unwrap();
        assert_eq!(new.matching_device_id.as_deref(), Some("PCI\\VEN_1"));
        let null: BackupManifest =
            serde_json::from_str(&manifest(r#""matchingDeviceId":null,"#)).unwrap();
        assert_eq!(null.matching_device_id, None);
    }

    #[test]
    fn backup_space_rule_table() {
        const GIB: u64 = 1024 * 1024 * 1024;
        assert!(space_rule(GIB, None).is_ok());
        assert_eq!(space_rule(GIB + 1, None).unwrap_err().0, "too_large");
        assert!(space_rule(GIB, Some(2 * GIB + BACKUP_RESERVE)).is_ok());
        assert_eq!(
            space_rule(GIB, Some(2 * GIB + BACKUP_RESERVE - 1))
                .unwrap_err()
                .0,
            "no_space"
        );
        assert_eq!(
            space_rule(0, Some(BACKUP_RESERVE - 1)).unwrap_err().0,
            "no_space"
        );
        assert!(space_rule(0, Some(BACKUP_RESERVE)).is_ok());
        // Over the limit wins over the free-space check, and a huge size does not overflow.
        assert_eq!(
            space_rule(u64::MAX, Some(u64::MAX)).unwrap_err().0,
            "too_large"
        );
        assert!(space_rule(1, Some(u64::MAX)).is_ok());
    }

    #[test]
    fn folder_size_sums_nested_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a.bin"), [0u8; 10]).unwrap();
        std::fs::write(dir.path().join("sub").join("b.bin"), [0u8; 5]).unwrap();
        assert_eq!(folder_bytes(dir.path()).unwrap(), 15);
        assert!(folder_bytes(&dir.path().join("missing")).is_err());
        assert!(free_bytes(dir.path()).is_some_and(|free| free > 0));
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
        let mut plan = preview(device, driver, evidence, &report).unwrap();
        assert_eq!(plan.proposed_version.as_deref(), Some("12.34.56.78"));
        assert_eq!(plan.proposed_provider.as_deref(), Some("Test Publisher"));
        assert_eq!(plan.instance_id, device.instance_id);
        assert_eq!(plan.match_kind, "hardware");
        assert!(plan.blockers.contains(&"package_unverified"));
        assert!(!plan.blockers.contains(&"class_mismatch"));
        assert_eq!(plan.inspection_id, report.inspection_id);
        plan.current_inf = Some("oem42.inf".into());
        plan.current_version = Some("1.0.0.0".into());
        plan.blockers.retain(|code| *code == "package_unverified");
        plan.blockers.push("backup_not_created");
        assert!(!plan.allows_update("oem42.inf", "1.0.0.0"));
        plan.blockers.remove(0);
        assert!(plan.allows_update("oem42.inf", "1.0.0.0"));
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
                    let sha256 = saved.sha256.as_deref().unwrap();
                    assert_eq!(hex::encode_upper(Sha256::digest(&manifest)), sha256);
                    let record: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
                    assert_eq!(record["schemaVersion"], 2);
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
                        verify_backup(work.path(), &path, Some(sha256), &device.instance_id)
                            .unwrap();
                    assert_eq!(checked.file_count, saved.file_count);
                    assert!(checked.original_hash_checked);
                    let listed =
                        list_backups(work.path(), Some(&device.instance_id.to_ascii_lowercase()))
                            .unwrap();
                    assert_eq!(listed.len(), 1);
                    assert_eq!(listed[0].sha256.as_deref(), Some(sha256));
                    assert_eq!(listed[0].driver_version, version.as_str());
                    assert!(
                        list_backups(work.path(), Some("ANOTHER-DEVICE"))
                            .unwrap()
                            .is_empty()
                    );
                    let library = list_backups(work.path(), None).unwrap();
                    assert_eq!(library.len(), 1);
                    assert_eq!(library[0].instance_id, device.instance_id);
                    let checksum = path.join("manifest.sha256");
                    std::fs::remove_file(&checksum).unwrap();
                    assert!(verify_backup(work.path(), &path, None, &device.instance_id).is_err());
                    std::fs::write(&checksum, "0".repeat(64)).unwrap();
                    assert!(verify_backup(work.path(), &path, None, &device.instance_id).is_err());
                    std::fs::write(&checksum, sha256).unwrap();
                    assert!(
                        verify_backup(work.path(), &path, None, &device.instance_id)
                            .unwrap()
                            .original_hash_checked
                    );
                    assert!(
                        verify_backup(
                            work.path(),
                            &path,
                            Some(&"0".repeat(64)),
                            &device.instance_id
                        )
                        .is_err()
                    );
                    assert!(
                        verify_backup(work.path(), &path, Some(sha256), "ANOTHER-DEVICE").is_err()
                    );

                    let extra = path.join("package").join("unexpected.txt");
                    std::fs::write(&extra, b"extra").unwrap();
                    assert!(
                        verify_backup(work.path(), &path, Some(sha256), &device.instance_id)
                            .is_err()
                    );
                    std::fs::remove_file(&extra).unwrap();

                    let copied_inf = path.join("package").join(record["inf"].as_str().unwrap());
                    let inspected =
                        crate::packages::inspect(&copied_inf, work.path(), &inventory).unwrap();
                    let [driver] = inspected.drivers.as_slice() else {
                        panic!("a single INF in the OEM backup");
                    };
                    assert!(driver.files_verified);
                    let bundle = work.path().join("portable-driver.zip");
                    inspected.export_driver(driver, &bundle).unwrap();
                    let imported =
                        crate::packages::inspect(&bundle, work.path(), &inventory).unwrap();
                    let [imported_driver] = imported.drivers.as_slice() else {
                        panic!("a single INF in the imported bundle");
                    };
                    assert!(imported_driver.files_verified);
                    assert_eq!(imported_driver.driver_version, driver.driver_version);
                    assert!(imported_driver.candidates.iter().any(|candidate| {
                        candidate.instance_id == device.instance_id
                            && candidate.match_kind == "hardware"
                    }));

                    let original_inf = std::fs::read(&copied_inf).unwrap();
                    let mut changed = original_inf.clone();
                    changed[0] ^= 1;
                    std::fs::write(&copied_inf, &changed).unwrap();
                    assert!(
                        verify_backup(work.path(), &path, Some(sha256), &device.instance_id)
                            .is_err()
                    );
                    std::fs::write(&copied_inf, &original_inf).unwrap();
                    assert!(
                        verify_backup(work.path(), &path, Some(sha256), &device.instance_id)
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
                    let manifest_path = path.join("manifest.json");
                    let mut legacy = record;
                    legacy["schemaVersion"] = 1.into();
                    std::fs::write(&manifest_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
                    assert!(verify_backup(work.path(), &path, None, &device.instance_id).is_err());
                    std::fs::remove_file(&checksum).unwrap();
                    assert!(
                        list_backups(work.path(), Some(&device.instance_id)).unwrap()[0]
                            .sha256
                            .is_none()
                    );
                    assert!(
                        !verify_backup(work.path(), &path, None, &device.instance_id)
                            .unwrap()
                            .original_hash_checked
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
