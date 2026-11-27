use super::{backup_hashes, checked_backup, current_binding, inspect_recovery_package, oem_source};
use crate::inventory;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;

pub(super) fn restore(
    work: &Path,
    directory: &Path,
    instance_id: &str,
    current_inf: &str,
    current_version: &str,
) -> Result<(String, bool), String> {
    current_binding(
        &inventory::scan()?,
        instance_id,
        current_inf,
        current_version,
    )?;
    let (result, manifest) = checked_backup(work, directory, None, instance_id)?;
    if !result.original_hash_checked {
        return Err("Для восстановления нужна сохранённая контрольная сумма манифеста.".into());
    }

    let published = stage(&directory.join("package").join(&manifest.inf))?;
    let stored = oem_source(&published).ok_or("Windows не вернула путь к принятому пакету.")?;
    let snapshot = inventory::scan()?;
    current_binding(&snapshot, instance_id, current_inf, current_version)?;
    inspect_recovery_package(
        &stored,
        work,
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
            "Windows приняла команду, но не подтвердила привязку восстановленного драйвера.".into(),
        );
    }
    Ok((published, true))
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
