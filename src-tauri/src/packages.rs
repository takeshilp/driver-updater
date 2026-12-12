mod archive;
mod bundle;
mod download;
pub(crate) mod offline;
pub(crate) use download::resource_key as package_resource_key;
mod inf;

use crate::inventory::InventorySnapshot;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const MAX_PACKAGE: u64 = 512 * 1024 * 1024;
const MAX_INF: u64 = 8 * 1024 * 1024;
const MAX_EXTRACTED: u64 = 4 * 1024 * 1024 * 1024;
pub(crate) const MAX_DIRECT_PAYLOAD: u64 = 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
const REPARSE_POINT: u32 = 0x400;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageReport {
    pub name: String,
    pub target_windows: String,
    pub target_architecture: String,
    pub sha256: String,
    pub(crate) inspection_id: String,
    pub drivers: Vec<DriverReport>,
    #[serde(skip)]
    pub(crate) update_key: Option<String>,
    #[serde(skip)]
    staging: tempfile::TempDir,
}

impl PackageReport {
    pub(crate) fn require_portable_bundle(&self) -> Result<(), String> {
        let manifest = self.staging.path().join("files").join(bundle::MANIFEST);
        if !checked_metadata(&manifest)?.is_some_and(|metadata| metadata.is_file()) {
            return Err("Пакет в наборе не содержит манифест переносимого драйвера.".into());
        }
        Ok(())
    }

    pub(crate) fn export_driver(
        &self,
        driver: &DriverReport,
        destination: &Path,
    ) -> Result<(), String> {
        bundle::export(&self.driver_source(driver)?, driver, destination)
    }
    pub(crate) fn driver_source(&self, driver: &DriverReport) -> Result<PathBuf, String> {
        Ok(self
            .staging
            .path()
            .join("files")
            .join(checked_relative(&driver.inf_path)?))
    }
}

pub(crate) fn resolve_inf_section(path: &Path, section: &str) -> Result<String, String> {
    inf::Inf::open(path)
        .map_err(|code| format!("Windows could not open the INF (0x{:08X})", code as u32))?
        .install_section(section)
}

pub(crate) fn approved_install_source(work: &Path, path: &Path) -> Result<(), String> {
    use std::path::Component;
    let store = work.join("packages");
    if !checked_metadata(&store)?.is_some_and(|entry| entry.is_dir()) {
        return Err("Хранилище проверенных пакетов недоступно.".into());
    }
    let store = fs::canonicalize(store).map_err(error)?;
    let relative = path
        .strip_prefix(&store)
        .map_err(|_| "INF находится вне хранилища проверенных пакетов.")?;
    let mut components = relative.components();
    if !matches!(components.next(), Some(Component::Normal(folder)) if folder.to_str().is_some_and(|name| name.starts_with("inspect-")))
        || !matches!(components.next(), Some(Component::Normal(folder)) if folder == "files")
        || !extension(path, "inf")
        || !regular_file_within(&store, relative)?
    {
        return Err("INF проверенного пакета недоступен.".into());
    }
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverReport {
    pub inf_path: String,
    pub catalog_name: Option<String>,
    pub driver_version: Option<String>,
    pub driver_provider: Option<String>,
    pub class_guid: Option<String>,
    pub files_verified: bool,
    pub verified_files: usize,
    pub file_count: usize,
    pub issues: Vec<PackageIssue>,
    pub files: Vec<FileEvidence>,
    pub candidates: Vec<DeviceMatch>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageIssue {
    pub code: &'static str,
    pub item: Option<String>,
    pub native_code: Option<i32>,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEvidence {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceMatch {
    pub instance_id: String,
    pub name: String,
    pub matched_id: String,
    pub install_sections: Vec<String>,
    pub match_kind: &'static str,
}

#[allow(dead_code)]
pub fn inspect(
    path: &Path,
    work: &Path,
    snapshot: &InventorySnapshot,
) -> Result<PackageReport, String> {
    inspect_cancellable(path, work, snapshot, &AtomicBool::new(false))
}

pub fn inspect_cancellable(
    path: &Path,
    work: &Path,
    snapshot: &InventorySnapshot,
    cancel: &AtomicBool,
) -> Result<PackageReport, String> {
    check_cancel(cancel)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Invalid package file name")?;
    check_component(name)?;
    let source = fs::canonicalize(path).map_err(error)?;
    if checked_metadata(path)?.is_none() {
        return Err("Package source is missing".into());
    }
    let direct = extension(&source, "inf");
    if !direct && !extension(&source, "zip") && !extension(&source, "cab") {
        return Err("Select an INF, ZIP or CAB file".into());
    }

    let work = work_directory(work)?;
    let temp = tempfile::Builder::new()
        .prefix("inspect-")
        .tempdir_in(work)
        .map_err(error)?;
    let content = temp.path().join("files");
    fs::create_dir(&content).map_err(error)?;
    let staged = if direct {
        content.join(name)
    } else {
        temp.path().join(name)
    };
    let (sha256, _) = copy_file(
        &source,
        &staged,
        if direct { MAX_INF } else { MAX_PACKAGE },
        cancel,
    )?;
    let source_root = direct.then(|| source.parent()).flatten();
    let mut infs = if direct {
        vec![staged]
    } else {
        archive::extract(&staged, &content, cancel)?
    };
    if infs.is_empty() || infs.len() > 128 {
        return Err("The package must contain between one and 128 INF files".into());
    }
    infs.sort_by_cached_key(|path| path.to_string_lossy().to_lowercase());
    let mut drivers = Vec::with_capacity(infs.len());
    for inf in &infs {
        check_cancel(cancel)?;
        drivers.push(inspect_inf(inf, &content, source_root, snapshot, cancel));
    }
    check_cancel(cancel)?;
    if !direct {
        bundle::validate(&content, &drivers)?;
    }
    let mut inspection_id = [0; 16];
    getrandom::fill(&mut inspection_id).map_err(error)?;
    Ok(PackageReport {
        name: name.to_owned(),
        target_windows: snapshot.computer.windows_version.clone(),
        target_architecture: snapshot.computer.architecture.clone(),
        sha256,
        inspection_id: hex::encode(inspection_id),
        drivers,
        staging: temp,
        update_key: None,
    })
}

#[derive(Serialize)]
pub(crate) struct InspectionProgress {
    phase: &'static str,
    received: u64,
    total: Option<u64>,
}

impl InspectionProgress {
    pub(crate) const CHECKING: Self = Self {
        phase: "checking",
        received: 0,
        total: None,
    };

    fn downloading(received: u64, total: Option<u64>) -> Self {
        Self {
            phase: "downloading",
            received,
            total,
        }
    }
}

#[allow(dead_code)]
pub fn download_and_inspect(
    url: &str,
    work: &Path,
    snapshot: &InventorySnapshot,
) -> Result<PackageReport, String> {
    download_and_inspect_cancellable(url, work, snapshot, &AtomicBool::new(false), |_| {})
}

pub fn download_and_inspect_cancellable(
    url: &str,
    work: &Path,
    snapshot: &InventorySnapshot,
    cancel: &AtomicBool,
    progress: impl FnMut(InspectionProgress),
) -> Result<PackageReport, String> {
    download::download_and_inspect(url, work, snapshot, cancel, progress)
}

pub(crate) fn windows_update_package(input: &str) -> Option<(String, reqwest::Url)> {
    download::windows_update_package(input)
}

fn inspect_inf(
    path: &Path,
    content: &Path,
    direct_source: Option<&Path>,
    snapshot: &InventorySnapshot,
    cancel: &AtomicBool,
) -> DriverReport {
    let relative = path
        .strip_prefix(content)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned();
    let mut report = DriverReport {
        inf_path: relative,
        catalog_name: None,
        driver_version: None,
        driver_provider: None,
        class_guid: None,
        files_verified: false,
        verified_files: 0,
        file_count: 1,
        issues: Vec::new(),
        files: Vec::new(),
        candidates: Vec::new(),
    };
    if let Err(err) = inspect_inf_files(path, direct_source, snapshot, &mut report, cancel) {
        report.issue("unsupported_layout", Some(err), None);
    }
    report
}

fn inspect_inf_files(
    path: &Path,
    direct_source: Option<&Path>,
    snapshot: &InventorySnapshot,
    report: &mut DriverReport,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(error)?;
    if metadata.len() > MAX_INF {
        return Err("The INF exceeds the configured size limit".into());
    }
    let inf = match inf::Inf::open(path) {
        Ok(inf) => inf,
        Err(status) => {
            report.issue("invalid_inf", Some(report.inf_path.clone()), Some(status));
            return Ok(());
        }
    };
    report.driver_version = inf.package_driver_version()?;
    report.driver_provider = inf.value("Version", "Provider");
    report.class_guid = inf.value("Version", "ClassGuid");
    let layout = inf.layout()?;
    check_cancel(cancel)?;
    if layout.firmware {
        report.issue("firmware", Some(report.inf_path.clone()), None);
        return Ok(());
    }
    report.candidates = match_devices(snapshot, &layout.ids);
    if layout.unsupported {
        report.issue("unsupported_layout", Some(report.inf_path.clone()), None);
    }
    report.catalog_name = layout.catalog;
    let catalog_name = report.catalog_name.clone();
    let root = path.parent().ok_or("Invalid INF path")?;
    let inf_name = path
        .file_name()
        .and_then(|item| item.to_str())
        .ok_or("Invalid INF name")?;
    let mut remaining = MAX_DIRECT_PAYLOAD - metadata.len();

    let catalog = match catalog_name.as_deref() {
        Some(name) => materialize(root, direct_source, Path::new(name), &mut remaining, cancel)?,
        None => None,
    };
    if catalog.is_none() {
        report.issue("missing_catalog", catalog_name.clone(), None);
    }
    let mut members = vec![path.to_path_buf()];
    for name in layout.payload {
        check_cancel(cancel)?;
        let display = name.to_string_lossy();
        if display.eq_ignore_ascii_case(inf_name)
            || catalog_name
                .as_ref()
                .is_some_and(|catalog| display.eq_ignore_ascii_case(catalog))
        {
            continue;
        }
        report.file_count += 1;
        match materialize(root, direct_source, &name, &mut remaining, cancel)? {
            Some(path) => members.push(path),
            None => report.issue("missing_file", Some(display.into_owned()), None),
        };
    }
    for name in layout.optional {
        check_cancel(cancel)?;
        let display = name.to_string_lossy();
        if display.eq_ignore_ascii_case(inf_name)
            || catalog_name
                .as_ref()
                .is_some_and(|catalog| display.eq_ignore_ascii_case(catalog))
        {
            continue;
        }
        // Not copied on this machine (another architecture or OS): absent is fine, but a present file is hashed and catalog-checked.
        if let Some(path) = materialize(root, direct_source, &name, &mut remaining, cancel)? {
            report.file_count += 1;
            members.push(path);
        }
    }
    for member in members.iter().chain(catalog.iter()) {
        report.files.push(FileEvidence {
            path: member
                .strip_prefix(root)
                .unwrap_or(member)
                .to_string_lossy()
                .into_owned(),
            sha256: digest_file(member, cancel)?,
        });
    }
    if let Some(catalog) = catalog {
        let trust = match inf::CatalogTrust::new() {
            Ok(value) => value,
            Err(status) => {
                report.issue("catalog_untrusted", catalog_name, Some(status));
                return Ok(());
            }
        };
        if let Err(status) =
            inf::verify_inf(path, &catalog).and_then(|_| trust.verify_member(&catalog, path))
        {
            report.issue("catalog_untrusted", catalog_name, Some(status));
            return Ok(());
        }
        report.verified_files = 1;
        for member in &members[1..] {
            check_cancel(cancel)?;
            match trust.verify_member(&catalog, member) {
                Ok(()) => report.verified_files += 1,
                Err(status) => report.issue(
                    "not_in_catalog",
                    Some(
                        member
                            .strip_prefix(root)
                            .unwrap_or(member)
                            .to_string_lossy()
                            .into_owned(),
                    ),
                    Some(status),
                ),
            }
        }
        report.files_verified =
            report.issues.is_empty() && report.verified_files == report.file_count;
    }
    Ok(())
}

impl DriverReport {
    fn issue(&mut self, code: &'static str, item: Option<String>, native_code: Option<i32>) {
        self.issues.push(PackageIssue {
            code,
            item,
            native_code,
        });
    }
}

fn match_devices(
    snapshot: &InventorySnapshot,
    models: &HashMap<String, inf::ModelMatch>,
) -> Vec<DeviceMatch> {
    snapshot
        .devices
        .iter()
        .filter(|device| device.is_present)
        .filter_map(|device| {
            let primary = device
                .hardware_ids
                .iter()
                .filter_map(|id| models.get(&id.to_ascii_uppercase()))
                .find(|evidence| !evidence.primary_sections.is_empty());
            let (kind, id, sections) = if let Some(evidence) = primary {
                ("hardware", &evidence.id, &evidence.primary_sections)
            } else {
                let evidence = device
                    .hardware_ids
                    .iter()
                    .chain(&device.compatible_ids)
                    .find_map(|id| models.get(&id.to_ascii_uppercase()))?;
                let sections = if evidence.primary_sections.is_empty() {
                    &evidence.compatible_sections
                } else {
                    &evidence.primary_sections
                };
                ("compatible", &evidence.id, sections)
            };
            Some(DeviceMatch {
                instance_id: device.instance_id.clone(),
                name: device.name.clone(),
                matched_id: id.clone(),
                install_sections: sections.clone(),
                match_kind: kind,
            })
        })
        .collect()
}

fn materialize(
    root: &Path,
    direct_source: Option<&Path>,
    relative: &Path,
    remaining: &mut u64,
    cancel: &AtomicBool,
) -> Result<Option<PathBuf>, String> {
    let target = root.join(relative);
    if regular_file_within(root, relative)? {
        return Ok(Some(target));
    }
    if let Some(source) = direct_source.filter(|_| *remaining > 0)
        && regular_file_within(source, relative)?
    {
        fs::create_dir_all(target.parent().ok_or("Invalid payload path")?).map_err(error)?;
        let (_, length) = copy_file(&source.join(relative), &target, *remaining, cancel)?;
        *remaining -= length;
        return Ok(Some(target));
    }
    Ok(None)
}

fn regular_file_within(root: &Path, relative: &Path) -> Result<bool, String> {
    let mut path = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(part) = component else {
            return Err("Unsafe package path".into());
        };
        path.push(part);
        if checked_metadata(&path)?.is_none() {
            return Ok(false);
        }
    }
    Ok(checked_metadata(&path)?.is_some_and(|metadata| metadata.is_file()))
}

pub(crate) fn checked_metadata(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_attributes() & REPARSE_POINT != 0 => {
            Err("The package path refers to a reparse point".into())
        }
        Ok(metadata) => Ok(Some(metadata)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(error(err)),
    }
}

pub(crate) fn work_directory(work: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(work).map_err(error)?;
    checked_metadata(work)?;
    fs::canonicalize(work).map_err(error)
}

fn copy_file(
    source: &Path,
    target: &Path,
    limit: u64,
    cancel: &AtomicBool,
) -> Result<(String, u64), String> {
    let mut input = File::open(source).map_err(error)?;
    if input.metadata().map_err(error)?.len() > limit {
        return Err("The package exceeds the configured size limit".into());
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(error)?;
    read_digest(&mut input, Some(&mut output), limit, cancel)
}

pub fn copy_backup_files(
    source: &Path,
    target: &Path,
    driver: &DriverReport,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if !driver.files_verified
        || !driver.issues.is_empty()
        || driver.files.len() != driver.file_count + 1
    {
        return Err("Состав пакета не подтверждён каталогом.".into());
    }
    let mut remaining = MAX_DIRECT_PAYLOAD;
    for evidence in &driver.files {
        let relative = checked_relative(&evidence.path)?;
        if !regular_file_within(source, &relative)? {
            return Err("Файл текущего пакета исчез из хранилища Windows.".into());
        }
        let destination = target.join(&relative);
        fs::create_dir_all(destination.parent().ok_or("Некорректный путь копии.")?)
            .map_err(error)?;
        let (hash, length) = copy_file(&source.join(&relative), &destination, remaining, cancel)?;
        if hash != evidence.sha256 || digest_file(&destination, cancel)? != evidence.sha256 {
            return Err("Файл пакета изменился во время создания копии.".into());
        }

        OpenOptions::new()
            .write(true)
            .open(&destination)
            .map_err(error)?
            .sync_all()
            .map_err(error)?;
        remaining -= length;
    }
    Ok(())
}

/// True when `file` is a member of the signed `catalog` (used to spot signed files of a driver-store folder that the evidence lacks).
pub(crate) fn catalog_member(catalog: &Path, file: &Path) -> bool {
    inf::CatalogTrust::new().is_ok_and(|trust| trust.verify_member(catalog, file).is_ok())
}

pub(crate) fn digest_file(path: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let (sha256, _) = read_digest(
        &mut File::open(path).map_err(error)?,
        None,
        MAX_EXTRACTED,
        cancel,
    )?;
    Ok(sha256)
}

fn read_digest(
    input: &mut impl Read,
    mut output: Option<&mut dyn Write>,
    limit: u64,
    cancel: &AtomicBool,
) -> Result<(String, u64), String> {
    let mut buffer = vec![0u8; 128 * 1024];
    let mut hash = Sha256::new();
    let mut total = 0;
    loop {
        check_cancel(cancel)?;
        let read = input.read(&mut buffer).map_err(error)?;
        if read == 0 {
            return Ok((hex::encode_upper(hash.finalize()), total));
        }
        if read as u64 > limit - total {
            return Err("The package exceeds the configured size limit".into());
        }
        total += read as u64;
        hash.update(&buffer[..read]);
        if let Some(file) = &mut output {
            file.write_all(&buffer[..read]).map_err(error)?;
        }
    }
}

fn check_component(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.encode_utf16().count() > 255
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return Err("Unsafe Windows file name in package".into());
    }
    let device = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        device.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        device.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "0" | "1"
                    | "2"
                    | "3"
                    | "4"
                    | "5"
                    | "6"
                    | "7"
                    | "8"
                    | "9"
                    | "\u{b9}"
                    | "\u{b2}"
                    | "\u{b3}"
            )
        })
    }) {
        return Err("Reserved Windows device name in package".into());
    }
    Ok(())
}

pub(crate) fn checked_relative(name: &str) -> Result<PathBuf, String> {
    let mut path = PathBuf::new();
    for part in name.split(['/', '\\']) {
        check_component(part)?;
        path.push(part);
    }
    if name.encode_utf16().count() >= 260 {
        return Err("The package path is too long".into());
    }
    Ok(path)
}

fn extension(path: &Path, kind: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(kind))
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Операция отменена.".into())
    } else {
        Ok(())
    }
}

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    const OTHER_PLATFORMS: &str = include_str!("../fixtures/inf/other-platforms.inf");
    const REQUIRED: [&str; 4] = [
        "CH341PORTSA64.DLL",
        "CH341PT.DLL",
        "CH341PTA64.DLL",
        "CH341S64.SYS",
    ];
    const OPTIONAL: [&str; 3] = ["CH341M64.SYS", "CH341PORTS.DLL", "CH341SER.SYS"];

    /// Inspects `ch341ser.inf` next to the listed (empty) files. The package is unsigned, so `missing_catalog` is expected.
    fn inspect_with(files: &[&str]) -> DriverReport {
        let directory = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let inf = directory.path().join("ch341ser.inf");
        fs::write(&inf, OTHER_PLATFORMS.replace("\r\n", "\n")).unwrap();
        for name in files {
            fs::write(directory.path().join(name), name.as_bytes()).unwrap();
        }
        let snapshot = InventorySnapshot {
            computer: crate::inventory::ComputerProfile {
                manufacturer: None,
                model: None,
                system_sku: None,
                windows_version: String::new(),
                architecture: String::new(),
            },
            devices: Vec::new(),
            captured_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let mut report = inspect(&inf, work.path(), &snapshot).unwrap();
        report.drivers.pop().unwrap()
    }

    fn sorted_paths(driver: &DriverReport) -> Vec<String> {
        let mut paths: Vec<_> = driver.files.iter().map(|file| file.path.clone()).collect();
        paths.sort();
        paths
    }

    fn expected(names: &[&[&str]]) -> Vec<String> {
        let mut paths = vec!["ch341ser.inf".to_string()];
        paths.extend(
            names
                .iter()
                .flat_map(|list| list.iter())
                .map(|name| name.to_string()),
        );
        paths.sort();
        paths
    }

    #[test]
    fn optional_sources_are_verified_when_present_and_skipped_when_absent() {
        let all: Vec<_> = REQUIRED.iter().chain(OPTIONAL.iter()).copied().collect();
        let driver = inspect_with(&all);
        // Every listed file is present: the evidence is what the old rules produced (INF plus every SourceDisksFiles entry).
        assert_eq!(sorted_paths(&driver), expected(&[&REQUIRED, &OPTIONAL]));
        assert_eq!(driver.file_count, 8);
        assert!(
            driver
                .issues
                .iter()
                .all(|issue| issue.code != "missing_file")
        );

        let driver = inspect_with(&REQUIRED);
        assert_eq!(sorted_paths(&driver), expected(&[&REQUIRED]));
        assert_eq!(driver.file_count, 5);
        assert!(
            driver
                .issues
                .iter()
                .all(|issue| issue.code != "missing_file")
        );

        let driver = inspect_with(&["CH341PORTSA64.DLL", "CH341PT.DLL", "CH341PTA64.DLL"]);
        assert!(
            driver
                .issues
                .iter()
                .any(|issue| issue.code == "missing_file"
                    && issue.item.as_deref() == Some("CH341S64.SYS"))
        );
    }
}
