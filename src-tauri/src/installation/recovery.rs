use super::{
    backup_hashes, checked_backup, current_binding, inspect_recovery_package, oem_source,
    package_fingerprint,
};
use crate::inventory;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::{
    ERROR_FILE_EXISTS, ERROR_NO_MORE_ITEMS, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::SystemInformation::{
    GetSystemWindowsDirectoryW, GetWindowsDirectoryW,
};
use windows_sys::core::w;

pub(super) struct PreparedBinding<'a> {
    private: RecoveryScratch,
    pub(super) device_name: String,
    inf_name: String,
    target_version: String,
    target: BindingTarget,
    update_backup: Option<UpdateBackup<'a>>,
    instance_id: &'a str,
    /// The ID Windows matched for the driver being restored (from the backup manifest); None for an update and for older copies.
    matching_id: Option<String>,
    current_inf: &'a str,
    current_version: &'a str,
}

pub(super) enum BindingOutcome {
    Applied,
    RestartRequired,
    Partial,
    Unchanged,
    NoBackup,
}

enum BindingTarget {
    Oem(String),
    Inbox(InboxAnchor),
}

impl<'a> PreparedBinding<'a> {
    pub(super) fn prepare_restore(
        work: &Path,
        directory: &Path,
        expected_sha256: &str,
        instance_id: &'a str,
        current_inf: &'a str,
        current_version: &'a str,
    ) -> Result<Self, String> {
        let snapshot = inventory::scan()?;
        let device = current_binding(&snapshot, instance_id, current_inf, current_version)?;
        let private = RecoveryScratch::new()?;
        let (_, manifest, driver) = checked_backup(
            work,
            &private.0,
            directory,
            Some(expected_sha256),
            instance_id,
        )?;
        let target = match (manifest.schema_version, manifest.inbox, driver) {
            (3, Some(anchor), None) => BindingTarget::Inbox(anchor),
            (2, None, Some(driver)) => {
                let copy = private.0.join("package");
                std::fs::create_dir(&copy).map_err(|error| error.to_string())?;
                crate::packages::copy_backup_files(
                    &directory.join("package"),
                    &copy,
                    &driver,
                    &std::sync::atomic::AtomicBool::new(false),
                )?;
                BindingTarget::Oem(package_fingerprint(&driver)?)
            }
            _ => {
                return Err(
                    "Для восстановления нужна запись с сохранённой контрольной суммой.".into(),
                );
            }
        };
        Ok(Self {
            private,
            device_name: device.name.clone(),
            inf_name: manifest.inf,
            target_version: manifest.driver_version,
            target,
            update_backup: None,
            instance_id,
            matching_id: manifest.matching_device_id,
            current_inf,
            current_version,
        })
    }

    pub(super) fn prepare_update(
        backup: UpdateBackup<'a>,
        source: &Path,
        fingerprint: &str,
        instance_id: &'a str,
        current_inf: &'a str,
        current_version: &'a str,
    ) -> Result<Self, String> {
        crate::packages::approved_install_source(backup.work, source)?;
        let private = RecoveryScratch::new()?;
        let snapshot = inventory::scan()?;
        let device = current_binding(&snapshot, instance_id, current_inf, current_version)?;
        verify_update_backup(
            &backup,
            &private.0,
            &snapshot,
            instance_id,
            current_inf,
            current_version,
        )?;
        let report = crate::packages::inspect(source, &private.0.join("packages"), &snapshot)?;
        let driver = report
            .drivers
            .first()
            .ok_or("В выбранном пакете нет INF.")?;
        let evidence = driver
            .candidates
            .iter()
            .find(|item| item.instance_id.eq_ignore_ascii_case(instance_id))
            .ok_or("Пакет больше не соответствует выбранному устройству.")?;
        let plan = super::preview(device, driver, evidence, &report)?;
        if plan
            .blockers
            .iter()
            .any(|item| *item != "backup_not_created")
        {
            return Err(
                "Установка заблокирована. Повторите проверку и откройте новый план.".into(),
            );
        }
        if package_fingerprint(driver)? != fingerprint {
            return Err("Файлы пакета изменились после проверки.".into());
        }
        let copy = private.0.join("package");
        std::fs::create_dir(&copy).map_err(|error| error.to_string())?;
        crate::packages::copy_backup_files(
            source.parent().ok_or("Папка INF недоступна.")?,
            &copy,
            driver,
            &std::sync::atomic::AtomicBool::new(false),
        )?;
        Ok(Self {
            private,
            device_name: device.name.clone(),
            inf_name: driver.inf_path.clone(),
            target_version: driver
                .driver_version
                .clone()
                .ok_or("Версия драйвера неизвестна.")?,
            target: BindingTarget::Oem(fingerprint.to_owned()),
            update_backup: Some(backup),
            instance_id,
            matching_id: None,
            current_inf,
            current_version,
        })
    }

    pub(super) fn target_version(&self) -> &str {
        &self.target_version
    }

    pub(super) fn apply(self) -> Result<BindingOutcome, String> {
        let Self {
            private,
            inf_name,
            target_version,
            target,
            update_backup,
            instance_id,
            matching_id,
            current_inf,
            current_version,
            ..
        } = self;
        let snapshot = inventory::scan()?;
        current_binding(&snapshot, instance_id, current_inf, current_version)?;
        let inbox_baseline = if let Some(backup) = &update_backup {
            verify_update_backup(
                backup,
                &private.0,
                &snapshot,
                instance_id,
                current_inf,
                current_version,
            )?
        } else {
            None
        };
        let mut staged = None;
        let (published, section) = match &target {
            BindingTarget::Inbox(expected) => {
                let (actual, _) = inbox_anchor(instance_id, &inf_name, &target_version, false)?;
                if &actual != expected {
                    return Err("Встроенный драйвер изменился перед восстановлением.".into());
                }
                let source =
                    oem_source(&inf_name).ok_or("Встроенный INF исчез из хранилища Windows.")?;
                (inf_name, Some((source, expected.section.clone())))
            }
            BindingTarget::Oem(fingerprint) => {
                let reservation = StagedOem::new(&private.0.join("package").join(&inf_name))?;
                let published = reservation.name.clone();
                let already_stored = reservation.existing;
                staged = Some(reservation);
                let stored =
                    oem_source(&published).ok_or("Windows не вернула путь к принятому пакету.")?;
                let snapshot = inventory::scan()?;
                let active = current_binding(&snapshot, instance_id, current_inf, current_version)?;
                let report =
                    crate::packages::inspect(&stored, &private.0.join("packages"), &snapshot)?;
                let accepted = report
                    .drivers
                    .first()
                    .ok_or("Принятый Windows INF не найден.")?;
                let evidence = accepted
                    .candidates
                    .iter()
                    .find(|target| super::binds(target, instance_id, matching_id.as_deref()));
                // shortcut: a compatible-ID restore needs the package still in the driver store (Windows keeps old packages after an
                // update unless someone deletes them); allow re-staging only with a binding that does not trust the manifest's ID, e.g.
                // the ID Windows reports for the staged package on this device
                if !already_stored && evidence.is_some_and(|target| target.match_kind != "hardware")
                {
                    return Err("Копия привязана по совместимому ИД, а её пакета уже нет в хранилище Windows. Восстановление не выполнено.".into());
                }
                // shortcut: an update package listing other-architecture files in SourceDisksFiles is refused here, after staging, because
                // Windows drops those files and the fingerprint differs; exclude files copied only by other-platform sections from the
                // evidence (or accept a same-hash subset) when such a catalog package is wanted
                if !accepted.files_verified
                    || !accepted.issues.is_empty()
                    || !accepted
                        .class_guid
                        .as_deref()
                        .is_some_and(|class| super::same_class(class, &active.class_guid))
                    || evidence.is_none()
                    || &package_fingerprint(accepted)? != fingerprint
                {
                    return Err("Принятый Windows пакет отличается от проверенного или больше не соответствует устройству.".into());
                }
                let section = evidence.and_then(|evidence| {
                    let [only] = evidence.install_sections.as_slice() else {
                        return None;
                    };
                    Some((stored, only.clone()))
                });
                if update_backup.is_some() && section.is_none() {
                    return Err(
                        "Пакет содержит несколько разделов для выбранного устройства.".into(),
                    );
                }
                (published, section)
            }
        };

        let device = DeviceSet::open(instance_id)?;
        let mut info = device.info;
        let driver = select_driver(device.handle, &mut info, &published)?;
        if !driver_has_version(&driver, &target_version) {
            return Err("Версия выбранного Windows драйвера отличается от резервной копии.".into());
        }
        if let Some((source, expected)) = section {
            let base = driver_section(device.handle, &info, &driver)?;
            let actual = crate::packages::resolve_inf_section(&source, &base)?;
            if !actual.eq_ignore_ascii_case(&expected) {
                return Err("Windows выбрала раздел INF, отличный от проверенного.".into());
            }
        }
        let parameters = driver_parameters(device.handle, &info, &driver)?;
        if matches!(target, BindingTarget::Inbox(_)) && parameters.Flags & DNF_INBOX_DRIVER == 0 {
            return Err("Выбранный INF больше не относится к встроенным драйверам Windows.".into());
        }
        if let Some(baseline) = inbox_baseline
            && !DriverPreference::new(parameters.Rank, &driver).outranks(baseline)
        {
            return Err("Windows отдаёт предпочтение текущему встроенному драйверу.".into());
        }
        current_binding(
            &inventory::scan()?,
            instance_id,
            current_inf,
            current_version,
        )?;
        if let Some(package) = &mut staged {
            package.keep = true;
        }
        if install_driver(device.handle, &info, &driver)? {
            return Ok(BindingOutcome::RestartRequired);
        }

        let mut observed = None;
        for _ in 0..20 {
            if let Ok(snapshot) = inventory::scan() {
                observed = if let Ok(device) =
                    current_binding(&snapshot, instance_id, &published, &target_version)
                {
                    if device.problem_code == Some(0) {
                        return Ok(BindingOutcome::Applied);
                    }
                    Some(BindingOutcome::Partial)
                } else if current_binding(&snapshot, instance_id, current_inf, current_version)
                    .is_ok()
                {
                    Some(BindingOutcome::Unchanged)
                } else {
                    None
                };
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        observed.ok_or_else(|| {
            "Windows приняла команду, но не подтвердила привязку выбранного драйвера.".into()
        })
    }
}

pub(super) fn system_rollback(
    instance_id: &str,
    current_inf: &str,
    current_version: &str,
) -> Result<BindingOutcome, String> {
    current_binding(
        &inventory::scan()?,
        instance_id,
        current_inf,
        current_version,
    )?;
    let device = DeviceSet::open(instance_id)?;
    let mut restart = 0;
    let status = unsafe {
        DiRollbackDriver(
            device.handle,
            &device.info,
            null_mut(),
            ROLLBACK_FLAG_NO_UI,
            &mut restart,
        )
    };
    if status == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
            return Ok(BindingOutcome::NoBackup);
        }
        return Err(format!(
            "Не удалось выполнить откат средствами Windows ({error})."
        ));
    }
    if restart != 0 {
        return Ok(BindingOutcome::RestartRequired);
    }
    let mut observed = None;
    for _ in 0..20 {
        if let Ok(snapshot) = inventory::scan() {
            observed = snapshot
                .devices
                .iter()
                .find(|entry| {
                    entry.is_present
                        && entry.instance_id.eq_ignore_ascii_case(instance_id)
                        && entry.driver_inf_path.is_some()
                        && entry.driver_version.is_some()
                })
                .map(|entry| {
                    if current_binding(&snapshot, instance_id, current_inf, current_version).is_ok()
                    {
                        BindingOutcome::Unchanged
                    } else if entry.problem_code == Some(0) {
                        BindingOutcome::Applied
                    } else {
                        BindingOutcome::Partial
                    }
                });
            if matches!(observed, Some(BindingOutcome::Applied)) {
                return Ok(BindingOutcome::Applied);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    observed.ok_or_else(|| "После отката Windows не сообщила текущую привязку драйвера.".into())
}

pub(super) struct UpdateBackup<'a> {
    pub(super) work: &'a Path,
    pub(super) directory: &'a Path,
    pub(super) sha256: &'a str,
}

fn verify_update_backup(
    backup: &UpdateBackup<'_>,
    inspection: &Path,
    snapshot: &inventory::InventorySnapshot,
    instance_id: &str,
    current_inf: &str,
    current_version: &str,
) -> Result<Option<DriverPreference>, String> {
    let (_, manifest, _) = checked_backup(
        backup.work,
        inspection,
        backup.directory,
        Some(backup.sha256),
        instance_id,
    )?;
    if !matches!(manifest.schema_version, 2 | 3)
        || !manifest.published_inf.eq_ignore_ascii_case(current_inf)
        || manifest.driver_version != current_version
    {
        return Err("Нужна проверенная копия текущего драйвера выбранного устройства.".into());
    }
    if let Some(expected) = &manifest.inbox {
        let (current, rank) = inbox_anchor(instance_id, current_inf, current_version, true)?;
        if &current != expected {
            return Err("Текущий встроенный драйвер изменился после сохранения записи.".into());
        }
        return Ok(Some(rank));
    }
    let active = oem_source(current_inf).ok_or("Текущий пакет OEM исчез из хранилища Windows.")?;
    inspect_recovery_package(
        &active,
        inspection,
        snapshot,
        &manifest,
        instance_id,
        &backup_hashes(&manifest.files)?,
    )?;
    Ok(None)
}

pub(super) struct RecoveryScratch(pub(super) PathBuf);

impl RecoveryScratch {
    pub(super) fn new() -> Result<Self, String> {
        let mut root = [0u16; 260];
        let length = unsafe { GetSystemWindowsDirectoryW(root.as_mut_ptr(), root.len() as u32) };
        if length == 0 || length as usize >= root.len() {
            return Err("Не удалось определить системную папку Windows.".into());
        }
        use std::os::windows::ffi::OsStringExt;
        let root = PathBuf::from(std::ffi::OsString::from_wide(&root[..length as usize]));
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|error| error.to_string())?;
        let path = root.join(format!("DriverUpdater-{}", hex::encode(id)));
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();

        // The directory is born with this ACL, before any verified files are copied.
        let mut descriptor = null_mut();
        native(
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    w!("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)S:(ML;OICI;NW;;;HI)"),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    null_mut(),
                )
            },
            "Не удалось подготовить права доступа к временной папке",
        )?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let result = native(
            unsafe { CreateDirectoryW(name.as_ptr(), &attributes) },
            "Не удалось создать защищённую папку восстановления",
        );
        unsafe { LocalFree(descriptor) };
        result?;
        Ok(Self(path))
    }
}

impl Drop for RecoveryScratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) struct StagedOem {
    pub(super) name: String,
    /// `SetupCopyOEMInfW` found the package already in the driver store (it was not added by this call).
    pub(super) existing: bool,
    keep: bool,
}

impl StagedOem {
    pub(super) fn new(inf: &Path) -> Result<Self, String> {
        let path: Vec<u16> = inf.as_os_str().encode_wide().chain([0]).collect();
        let mut destination = [0u16; 260];
        let status = unsafe {
            SetupCopyOEMInfW(
                path.as_ptr(),
                null(),
                SPOST_PATH,
                SP_COPY_NOOVERWRITE,
                destination.as_mut_ptr(),
                destination.len() as u32,
                null_mut(),
                null_mut(),
            )
        };
        let existing = if status == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_FILE_EXISTS as i32) {
                return Err(format!("Windows не приняла пакет драйвера ({error})."));
            }
            true
        } else {
            false
        };
        let end = destination
            .iter()
            .position(|&value| value == 0)
            .unwrap_or(destination.len());
        let path = String::from_utf16(&destination[..end]).map_err(|error| error.to_string())?;
        let name = Path::new(&path)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| super::rollback_state(Some(name), |_| true) == "source_available")
            .ok_or("Windows не вернула имя OEM-пакета.")?;
        Ok(Self {
            name: name.to_ascii_lowercase(),
            existing,
            keep: existing,
        })
    }
}

impl Drop for StagedOem {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        let name: Vec<u16> = self.name.encode_utf16().chain([0]).collect();
        unsafe { SetupUninstallOEMInfW(name.as_ptr(), 0, null()) };
    }
}

#[cfg(test)]
pub(super) fn stage(inf: &Path) -> Result<String, String> {
    let mut package = StagedOem::new(inf)?;
    package.keep = true;
    Ok(package.name.clone())
}

pub(super) fn select_driver(
    handle: HDEVINFO,
    device: &mut SP_DEVINFO_DATA,
    inf: &str,
) -> Result<SP_DRVINFO_DATA_V2_W, String> {
    let mut params = SP_DEVINSTALL_PARAMS_W {
        cbSize: std::mem::size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
        Flags: DI_ENUMSINGLEINF | DI_QUIETINSTALL,
        FlagsEx: DI_FLAGSEX_ALLOWEXCLUDEDDRVS,
        ..Default::default()
    };
    let len = unsafe {
        GetWindowsDirectoryW(
            params.DriverPath.as_mut_ptr(),
            params.DriverPath.len() as u32,
        )
    };
    let suffix: Vec<u16> = format!("\\INF\\{inf}\0").encode_utf16().collect();
    let end = len as usize + suffix.len();
    if len == 0 || end > params.DriverPath.len() {
        return Err("Не удалось построить путь к опубликованному INF.".into());
    }
    params.DriverPath[len as usize..end].copy_from_slice(&suffix);
    native(
        unsafe { SetupDiSetDeviceInstallParamsW(handle, device, &params) },
        "Не удалось ограничить поиск одним INF",
    )?;
    native(
        unsafe { SetupDiBuildDriverInfoList(handle, device, SPDIT_COMPATDRIVER) },
        "Windows не составила список совместимых драйверов",
    )?;
    native(
        unsafe { SetupDiSelectBestCompatDrv(handle, device) },
        "Windows не выбрала совместимый драйвер",
    )?;
    let mut driver = SP_DRVINFO_DATA_V2_W {
        cbSize: std::mem::size_of::<SP_DRVINFO_DATA_V2_W>() as u32,
        ..Default::default()
    };
    native(
        unsafe { SetupDiGetSelectedDriverW(handle, device, &mut driver) },
        "Не удалось прочитать выбранный драйвер",
    )?;
    Ok(driver)
}

pub(super) fn install_driver(
    handle: HDEVINFO,
    device: &SP_DEVINFO_DATA,
    driver: &SP_DRVINFO_DATA_V2_W,
) -> Result<bool, String> {
    let mut reboot = 0;
    native(
        unsafe { DiInstallDevice(null_mut(), handle, device, driver, 0, &mut reboot) },
        "Windows не установила драйвер на выбранное устройство",
    )?;
    Ok(reboot != 0)
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InboxAnchor {
    pub(super) sha256: String,
    section: String,
}

pub(super) fn inbox_anchor(
    instance_id: &str,
    inf: &str,
    version: &str,
    require_current: bool,
) -> Result<(InboxAnchor, DriverPreference), String> {
    use sha2::{Digest, Sha256};
    use windows_sys::Win32::Devices::Properties::{
        DEVPKEY_Device_DriverInfSection, DEVPROP_TYPE_STRING,
    };

    if super::rollback_state(Some(inf), |_| true) != "inbox_package" {
        return Err("Указанный INF не является встроенным пакетом Windows.".into());
    }
    let source = oem_source(inf).ok_or("Встроенный драйвер отсутствует в хранилище Windows.")?;
    let root = system_driver_store()?;
    let source = std::fs::canonicalize(source).map_err(|error| error.to_string())?;
    if !source.starts_with(&root)
        || !source
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(inf))
    {
        return Err("Встроенный INF находится вне хранилища Windows.".into());
    }

    let mut device = DeviceSet::open(instance_id)?;
    let class = device.info.ClassGuid;
    let driver = select_driver(device.handle, &mut device.info, inf)?;
    let candidate_class = device.info.ClassGuid;
    if class.data1 != candidate_class.data1
        || class.data2 != candidate_class.data2
        || class.data3 != candidate_class.data3
        || class.data4 != candidate_class.data4
    {
        return Err("Класс встроенного драйвера отличается от класса устройства.".into());
    }
    let params = driver_parameters(device.handle, &device.info, &driver)?;
    if params.Flags & DNF_INBOX_DRIVER == 0 || !driver_has_version(&driver, version) {
        return Err("Windows не подтвердила встроенный драйвер или его версию.".into());
    }
    let section = crate::packages::resolve_inf_section(
        &source,
        &driver_section(device.handle, &device.info, &driver)?,
    )?;
    if require_current {
        let mut bytes = [0u16; 256];
        let mut property_type = 0;
        native(
            unsafe {
                SetupDiGetDevicePropertyW(
                    device.handle,
                    &device.info,
                    &DEVPKEY_Device_DriverInfSection,
                    &mut property_type,
                    bytes.as_mut_ptr().cast(),
                    std::mem::size_of_val(&bytes) as u32,
                    null_mut(),
                    0,
                )
            },
            "Не удалось получить раздел активного INF",
        )?;
        let installed = wide_text(&bytes)?;
        if property_type != DEVPROP_TYPE_STRING || !installed.eq_ignore_ascii_case(&section) {
            return Err(format!(
                "Windows выбрала другой раздел встроенного INF ({installed} → {section})."
            ));
        }
    }

    let mut file = std::fs::File::open(&source).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    const MAX_INBOX_INF: u64 = 8 * 1024 * 1024;
    if std::io::copy(
        &mut std::io::Read::take(&mut file, MAX_INBOX_INF + 1),
        &mut digest,
    )
    .map_err(|error| error.to_string())?
        > MAX_INBOX_INF
    {
        return Err("Размер встроенного INF превышает допустимый предел.".into());
    }
    Ok((
        InboxAnchor {
            sha256: hex::encode_upper(digest.finalize()),
            section,
        },
        DriverPreference::new(params.Rank, &driver),
    ))
}

pub(super) struct DriverPreference {
    rank: u32,
    date: u64,
    version: u64,
}

impl DriverPreference {
    fn new(rank: u32, driver: &SP_DRVINFO_DATA_V2_W) -> Self {
        let date = u64::from(driver.DriverDate.dwHighDateTime) << 32
            | u64::from(driver.DriverDate.dwLowDateTime);
        Self {
            rank,
            date,
            version: driver.DriverVersion,
        }
    }

    fn outranks(&self, current: Self) -> bool {
        self.rank < current.rank
            || (self.rank == current.rank
                && (self.date, self.version) > (current.date, current.version))
    }
}

fn system_driver_store() -> Result<PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    let mut root = [0u16; 260];
    let len = unsafe {
        windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
            root.as_mut_ptr(),
            root.len() as u32,
        )
    };
    if len == 0 || len as usize >= root.len() {
        return Err("Не удалось определить системную папку Windows.".into());
    }
    let root = PathBuf::from(std::ffi::OsString::from_wide(&root[..len as usize]));
    std::fs::canonicalize(root.join("DriverStore").join("FileRepository"))
        .map_err(|error| error.to_string())
}

fn driver_parameters(
    handle: HDEVINFO,
    device: &SP_DEVINFO_DATA,
    driver: &SP_DRVINFO_DATA_V2_W,
) -> Result<SP_DRVINSTALL_PARAMS, String> {
    let mut params = SP_DRVINSTALL_PARAMS {
        cbSize: std::mem::size_of::<SP_DRVINSTALL_PARAMS>() as u32,
        ..Default::default()
    };
    native(
        unsafe { SetupDiGetDriverInstallParamsW(handle, device, driver, &mut params) },
        "Не удалось прочитать параметры драйвера",
    )?;
    Ok(params)
}

fn driver_section(
    handle: HDEVINFO,
    device: &SP_DEVINFO_DATA,
    driver: &SP_DRVINFO_DATA_V2_W,
) -> Result<String, String> {
    use std::mem::size_of;
    let mut required = 0;
    unsafe { SetupDiGetDriverInfoDetailW(handle, device, driver, null_mut(), 0, &mut required) };
    if !(size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32..=65536).contains(&required) {
        return Err("Не удалось получить размер сведений о драйвере.".into());
    }
    let mut buffer = vec![0usize; (required as usize).div_ceil(size_of::<usize>())];
    let detail = buffer.as_mut_ptr().cast::<SP_DRVINFO_DETAIL_DATA_W>();
    unsafe { (*detail).cbSize = size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32 };
    native(
        unsafe {
            SetupDiGetDriverInfoDetailW(handle, device, driver, detail, required, null_mut())
        },
        "Не удалось получить сведения о драйвере",
    )?;
    wide_text(unsafe { &(*detail).SectionName })
}

fn wide_text(buffer: &[u16]) -> Result<String, String> {
    let end = buffer
        .iter()
        .position(|&item| item == 0)
        .filter(|&end| end > 0)
        .ok_or("Windows вернула пустую строку.")?;
    String::from_utf16(&buffer[..end]).map_err(|error| error.to_string())
}

fn driver_has_version(driver: &SP_DRVINFO_DATA_V2_W, expected: &str) -> bool {
    let version = driver.DriverVersion;
    super::parse_version(expected)
        == Some([
            (version >> 48) as u16,
            (version >> 32) as u16,
            (version >> 16) as u16,
            version as u16,
        ])
}

struct DeviceSet {
    handle: HDEVINFO,
    info: SP_DEVINFO_DATA,
}

impl DeviceSet {
    fn open(instance_id: &str) -> Result<Self, String> {
        let id: Vec<u16> = instance_id.encode_utf16().chain([0]).collect();
        let handle = unsafe { SetupDiCreateDeviceInfoList(null(), null_mut()) };
        if handle == INVALID_HANDLE_VALUE as HDEVINFO {
            return Err(format!(
                "Не удалось открыть список устройств ({})",
                io::Error::last_os_error()
            ));
        }
        let mut set = Self {
            handle,
            info: SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            },
        };
        native(
            unsafe { SetupDiOpenDeviceInfoW(handle, id.as_ptr(), null_mut(), 0, &mut set.info) },
            "Не удалось открыть выбранное устройство",
        )?;
        Ok(set)
    }
}

impl Drop for DeviceSet {
    fn drop(&mut self) {
        unsafe { SetupDiDestroyDeviceInfoList(self.handle) };
    }
}

fn native(status: i32, operation: &str) -> Result<(), String> {
    if status == 0 {
        return Err(format!("{operation} ({})", io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::DriverPreference;

    #[test]
    fn inbox_replacement_uses_rank_before_date_and_version() {
        let current = || DriverPreference {
            rank: 10,
            date: 120,
            version: 100,
        };
        assert!(
            DriverPreference {
                rank: 9,
                date: 10,
                version: 1
            }
            .outranks(current())
        );
        assert!(
            DriverPreference {
                rank: 10,
                date: 121,
                version: 1
            }
            .outranks(current())
        );
        assert!(
            DriverPreference {
                rank: 10,
                date: 120,
                version: 101
            }
            .outranks(current())
        );
        assert!(
            !DriverPreference {
                rank: 11,
                date: 121,
                version: 101
            }
            .outranks(current())
        );
        assert!(!current().outranks(current()));
    }
}
