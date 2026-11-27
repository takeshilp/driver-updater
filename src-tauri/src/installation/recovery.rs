use super::{backup_hashes, checked_backup, current_binding, inspect_recovery_package, oem_source};
use crate::inventory;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::SystemInformation::{
    GetSystemWindowsDirectoryW, GetWindowsDirectoryW,
};
use windows_sys::core::w;

pub(super) struct PreparedRestore<'a> {
    private: RecoveryScratch,
    pub(super) device_name: String,
    manifest: super::BackupManifest,
    instance_id: &'a str,
    current_inf: &'a str,
    current_version: &'a str,
}

impl<'a> PreparedRestore<'a> {
    pub(super) fn prepare(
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
        if manifest.schema_version != 2 {
            return Err(
                "Для восстановления нужна копия с сохранённой контрольной суммой манифеста.".into(),
            );
        }

        let copy = private.0.join("package");
        std::fs::create_dir(&copy).map_err(|error| error.to_string())?;
        crate::packages::copy_backup_files(&directory.join("package"), &copy, &driver)?;
        Ok(Self {
            private,
            device_name: device.name.clone(),
            manifest,
            instance_id,
            current_inf,
            current_version,
        })
    }

    pub(super) fn backup_version(&self) -> &str {
        &self.manifest.driver_version
    }

    pub(super) fn apply(self) -> Result<(String, bool), String> {
        let Self {
            private,
            manifest,
            instance_id,
            current_inf,
            current_version,
            ..
        } = self;
        current_binding(
            &inventory::scan()?,
            instance_id,
            current_inf,
            current_version,
        )?;
        let published = stage(&private.0.join("package").join(&manifest.inf))?;
        let stored = oem_source(&published).ok_or("Windows не вернула путь к принятому пакету.")?;
        let snapshot = inventory::scan()?;
        current_binding(&snapshot, instance_id, current_inf, current_version)?;
        inspect_recovery_package(
            &stored,
            &private.0,
            &snapshot,
            &manifest,
            instance_id,
            &backup_hashes(&manifest.files)?,
        )?;

        let device = DeviceSet::open(instance_id)?;
        let mut info = device.info;
        let driver = select_driver(device.handle, &mut info, &published)?;
        let driver_version = format!(
            "{}.{}.{}.{}",
            driver.DriverVersion >> 48,
            (driver.DriverVersion >> 32) & 0xffff,
            (driver.DriverVersion >> 16) & 0xffff,
            driver.DriverVersion & 0xffff,
        );
        if super::parse_version(&driver_version) != super::parse_version(&manifest.driver_version) {
            return Err("Версия выбранного Windows драйвера отличается от резервной копии.".into());
        }
        current_binding(
            &inventory::scan()?,
            instance_id,
            current_inf,
            current_version,
        )?;
        let reboot = install_driver(device.handle, &info, &driver)?;
        if !reboot {
            for _ in 0..20 {
                if inventory::scan().is_ok_and(|snapshot| {
                    current_binding(&snapshot, instance_id, &published, &manifest.driver_version)
                        .is_ok()
                }) {
                    return Ok((published, false));
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            return Err(
                "Windows приняла команду, но не подтвердила привязку восстановленного драйвера."
                    .into(),
            );
        }
        Ok((published, true))
    }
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

pub(super) fn stage(inf: &Path) -> Result<String, String> {
    let path: Vec<u16> = inf.as_os_str().encode_wide().chain([0]).collect();
    let mut destination = [0u16; 260];
    native(
        unsafe {
            SetupCopyOEMInfW(
                path.as_ptr(),
                null(),
                SPOST_PATH,
                0,
                destination.as_mut_ptr(),
                destination.len() as u32,
                null_mut(),
                null_mut(),
            )
        },
        "Windows не приняла пакет драйвера",
    )?;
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
    Ok(name.to_ascii_lowercase())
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
