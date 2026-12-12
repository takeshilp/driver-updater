use serde::Serialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::Path;
use std::ptr::{null, null_mut};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::Properties::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::SystemInformation::{
    GetNativeSystemInfo, OSVERSIONINFOW, PROCESSOR_ARCHITECTURE_AMD64, SYSTEM_INFO,
};
use windows_sys::core::{GUID, w};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventorySnapshot {
    pub computer: ComputerProfile,
    pub devices: Vec<Device>,
    #[serde(with = "time::serde::rfc3339")]
    pub captured_at: OffsetDateTime,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerProfile {
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub system_sku: Option<String>,
    pub windows_version: String,
    pub architecture: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub instance_id: String,
    pub name: String,
    pub class_name: String,
    pub class_guid: String,
    pub manufacturer: Option<String>,
    pub driver_provider: Option<String>,
    pub driver_version: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub driver_date: Option<OffsetDateTime>,
    pub driver_inf_path: Option<String>,
    pub hardware_ids: Vec<String>,
    pub compatible_ids: Vec<String>,
    pub is_present: bool,
    pub problem_code: Option<u32>,
    pub parent_instance_id: Option<String>,
    pub service: Option<String>,
    /// The ID Windows matched when it chose the installed driver (`DEVPKEY_Device_MatchingDeviceId`): a hardware ID or a compatible ID.
    #[serde(skip)]
    pub matching_device_id: Option<String>,
}

pub fn scan() -> Result<InventorySnapshot, String> {
    scan_inventory()
        .map_err(|error| format!("Не удалось прочитать инвентаризацию Windows ({error})."))
}

fn scan_inventory() -> io::Result<InventorySnapshot> {
    let computer = read_computer_profile()?;
    let all = DeviceSet::open(DIGCF_ALLCLASSES)?;
    let mut present_ids = None;
    let mut devices = Vec::new();
    for info in all.iter() {
        let info = info?;
        let Some(instance_id) = all.instance_id(&info)? else {
            continue;
        };
        let properties = DeviceProperties {
            set: &all,
            info: &info,
        };
        let is_present = match properties
            .value(
                &DEVPKEY_Device_IsPresent,
                DEVPROP_TYPE_BOOLEAN,
                |bytes| match bytes {
                    [value] => Some(*value != 0),
                    _ => None,
                },
            )?
            .flatten()
        {
            Some(present) => present,
            None => {
                if present_ids.is_none() {
                    let present = DeviceSet::open(DIGCF_ALLCLASSES | DIGCF_PRESENT)?;
                    let mut ids = HashSet::new();
                    for info in present.iter() {
                        if let Some(id) = present.instance_id(&info?)? {
                            ids.insert(id.to_ascii_uppercase());
                        }
                    }
                    present_ids = Some(ids);
                }
                present_ids
                    .as_ref()
                    .is_some_and(|ids| ids.contains(&instance_id.to_ascii_uppercase()))
            }
        };
        let mut problem_code = properties.number(&DEVPKEY_Device_ProblemCode)?;
        if problem_code.is_none() && is_present {
            let (mut status, mut problem) = (0, 0);
            if unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, info.DevInst, 0) }
                == CR_SUCCESS
            {
                problem_code = Some(problem);
            }
        }
        let name = match properties.string(&DEVPKEY_Device_FriendlyName)? {
            Some(name) => name,
            None => properties
                .string(&DEVPKEY_Device_DeviceDesc)?
                .unwrap_or_else(|| instance_id.clone()),
        };
        devices.push(Device {
            instance_id,
            name,
            class_name: properties
                .string(&DEVPKEY_Device_Class)?
                .unwrap_or_default(),
            class_guid: guid_string(info.ClassGuid),
            manufacturer: properties.string(&DEVPKEY_Device_Manufacturer)?,
            driver_provider: properties.string(&DEVPKEY_Device_DriverProvider)?,
            driver_version: properties.string(&DEVPKEY_Device_DriverVersion)?,
            driver_date: properties.file_time(&DEVPKEY_Device_DriverDate)?,
            driver_inf_path: properties.string(&DEVPKEY_Device_DriverInfPath)?,
            hardware_ids: properties.string_list(&DEVPKEY_Device_HardwareIds)?,
            compatible_ids: properties.string_list(&DEVPKEY_Device_CompatibleIds)?,
            is_present,
            problem_code,
            parent_instance_id: properties.string(&DEVPKEY_Device_Parent)?,
            service: properties.string(&DEVPKEY_Device_Service)?,
            matching_device_id: properties.string(&DEVPKEY_Device_MatchingDeviceId)?,
        });
    }

    Ok(InventorySnapshot {
        computer,
        devices,
        captured_at: OffsetDateTime::now_utc(),
    })
}

struct DeviceSet(HDEVINFO);

impl DeviceSet {
    fn open(flags: u32) -> io::Result<Self> {
        let handle = unsafe { SetupDiGetClassDevsW(null(), null(), null_mut(), flags) };
        if handle == INVALID_HANDLE_VALUE as HDEVINFO {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn iter(&self) -> impl Iterator<Item = io::Result<SP_DEVINFO_DATA>> + '_ {
        (0..).map_while(|index| {
            let mut info = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if unsafe { SetupDiEnumDeviceInfo(self.0, index, &mut info) } != 0 {
                return Some(Ok(info));
            }
            let error = unsafe { GetLastError() };
            (error != ERROR_NO_MORE_ITEMS).then(|| Err(io::Error::from_raw_os_error(error as i32)))
        })
    }

    fn instance_id(&self, info: &SP_DEVINFO_DATA) -> io::Result<Option<String>> {
        let mut id = [0u16; MAX_DEVICE_ID_LEN as usize];
        if unsafe {
            SetupDiGetDeviceInstanceIdW(self.0, info, id.as_mut_ptr(), id.len() as u32, null_mut())
        } != 0
        {
            return Ok(read_wide(&id));
        }
        match unsafe { GetLastError() } {
            ERROR_NO_SUCH_DEVINST | ERROR_NOT_FOUND => Ok(None),
            error => Err(io::Error::from_raw_os_error(error as i32)),
        }
    }
}

impl Drop for DeviceSet {
    fn drop(&mut self) {
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

struct DeviceProperties<'a> {
    set: &'a DeviceSet,
    info: &'a SP_DEVINFO_DATA,
}

impl DeviceProperties<'_> {
    fn string(&self, key: &DEVPROPKEY) -> io::Result<Option<String>> {
        Ok(self
            .text(key, DEVPROP_TYPE_STRING)?
            .as_deref()
            .and_then(read_wide))
    }

    fn string_list(&self, key: &DEVPROPKEY) -> io::Result<Vec<String>> {
        Ok(self
            .text(key, DEVPROP_TYPE_STRING_LIST)?
            .unwrap_or_default()
            .split(|&unit| unit == 0)
            .filter(|part| !part.is_empty())
            .map(String::from_utf16_lossy)
            .collect())
    }

    fn text(&self, key: &DEVPROPKEY, kind: DEVPROPTYPE) -> io::Result<Option<Vec<u16>>> {
        Ok(self
            .value(key, kind, |bytes| {
                (bytes.len() % 2 == 0).then(|| {
                    bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                        .collect()
                })
            })?
            .flatten())
    }

    fn number(&self, key: &DEVPROPKEY) -> io::Result<Option<u32>> {
        Ok(self
            .value(key, DEVPROP_TYPE_UINT32, |bytes| {
                bytes.try_into().ok().map(u32::from_le_bytes)
            })?
            .flatten())
    }

    fn file_time(&self, key: &DEVPROPKEY) -> io::Result<Option<OffsetDateTime>> {
        const TICKS_PER_SECOND: i64 = 10_000_000;
        const UNIX_EPOCH: i64 = 11_644_473_600;
        Ok(self
            .value(key, DEVPROP_TYPE_FILETIME, |bytes| {
                bytes.try_into().ok().map(i64::from_le_bytes)
            })?
            .flatten()
            .filter(|&ticks| (1..=2_650_467_743_999_999_999).contains(&ticks))
            .and_then(|ticks| {
                OffsetDateTime::from_unix_timestamp_nanos(
                    (i128::from(ticks) - i128::from(UNIX_EPOCH) * i128::from(TICKS_PER_SECOND))
                        * 100,
                )
                .ok()
            }))
    }

    fn value<T>(
        &self,
        key: &DEVPROPKEY,
        expected: DEVPROPTYPE,
        decode: impl FnOnce(&[u8]) -> T,
    ) -> io::Result<Option<T>> {
        read_property(expected, decode, |buffer, kind, size| {
            let success = unsafe {
                SetupDiGetDevicePropertyW(
                    self.set.0,
                    self.info,
                    key,
                    kind,
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    size,
                    0,
                )
            };
            if success != 0 {
                Ok(())
            } else {
                Err(unsafe { GetLastError() })
            }
        })
    }
}

fn read_property<T>(
    expected: DEVPROPTYPE,
    decode: impl FnOnce(&[u8]) -> T,
    mut read: impl FnMut(&mut [u8], &mut DEVPROPTYPE, &mut u32) -> Result<(), u32>,
) -> io::Result<Option<T>> {
    let mut inline = [0; 512];
    let mut large = Vec::new();
    for _ in 0..4 {
        let buffer = if large.is_empty() {
            &mut inline[..]
        } else {
            &mut large[..]
        };
        let (mut kind, mut size) = (0, 0);
        match read(buffer, &mut kind, &mut size) {
            Ok(()) => {
                return Ok(if kind == expected {
                    buffer.get(..size as usize).map(decode)
                } else {
                    None
                });
            }
            Err(ERROR_INSUFFICIENT_BUFFER) if size as usize > buffer.len() && size <= 65_536 => {
                large.resize(size as usize, 0);
            }
            Err(
                ERROR_INSUFFICIENT_BUFFER
                | ERROR_NOT_FOUND
                | ERROR_NO_SUCH_DEVINST
                | ERROR_ACCESS_DENIED,
            ) => return Ok(None),
            Err(error) => return Err(io::Error::from_raw_os_error(error as i32)),
        }
    }
    Ok(None)
}

fn read_wide(data: &[u16]) -> Option<String> {
    let end = data
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(data.len());
    let value = String::from_utf16_lossy(&data[..end]);
    (!value.trim().is_empty()).then_some(value)
}

fn guid_string(guid: GUID) -> String {
    let [a, b, c, d, e, f, g, h] = guid.data4;
    format!(
        "{:08x}-{:04x}-{:04x}-{a:02x}{b:02x}-{c:02x}{d:02x}{e:02x}{f:02x}{g:02x}{h:02x}",
        guid.data1, guid.data2, guid.data3
    )
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(version: *mut OSVERSIONINFOW) -> i32;
}

fn read_computer_profile() -> io::Result<ComputerProfile> {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    let mut info = SYSTEM_INFO::default();
    unsafe { GetNativeSystemInfo(&mut info) };
    if unsafe { RtlGetVersion(&mut version) } != 0
        || version.dwMajorVersion < 10
        || unsafe { info.Anonymous.Anonymous.wProcessorArchitecture }
            != PROCESSOR_ARCHITECTURE_AMD64
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Требуется Windows 10/11 x64",
        ));
    }

    let major = version.dwMajorVersion;
    let minor = version.dwMinorVersion;
    let build = version.dwBuildNumber;
    let name = if build >= 22000 {
        "Windows 11"
    } else {
        "Windows 10"
    };
    Ok(ComputerProfile {
        manufacturer: read_bios(w!("SystemManufacturer")),
        model: read_bios(w!("SystemProductName")),
        system_sku: read_bios(w!("SystemSKU")),
        windows_version: format!("{name} ({major}.{minor}.{build})"),
        architecture: "X64".into(),
    })
}

fn read_bios(name: *const u16) -> Option<String> {
    let key = w!("HARDWARE\\DESCRIPTION\\System\\BIOS");
    let mut size = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS || !(2..=65536).contains(&size) || size % 2 != 0 {
        return None;
    }
    let mut data = vec![0u16; size as usize / 2];
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_SZ,
            null_mut(),
            data.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    read_wide(&data)
}

pub fn save_report(
    snapshot: &InventorySnapshot,
    path: &Path,
    work: &Path,
    package: Option<&crate::packages::PackageReport>,
    updates: Option<&crate::updates::WindowsUpdateResult>,
) -> Result<(), String> {
    let aliases = device_aliases(snapshot);
    let mut report = report_content(snapshot, &aliases);
    report["diagnostics"] = diagnostic_content(snapshot, &aliases, work, package, updates);
    write_report_content(&report, path)
        .map_err(|error| format!("Не удалось сохранить диагностику ({error})."))
}

fn device_aliases(snapshot: &InventorySnapshot) -> HashMap<String, usize> {
    let mut aliases = HashMap::new();
    for (index, device) in snapshot.devices.iter().enumerate() {
        aliases
            .entry(device.instance_id.to_ascii_uppercase())
            .or_insert(index + 1);
    }
    aliases
}

fn report_content(
    snapshot: &InventorySnapshot,
    aliases: &HashMap<String, usize>,
) -> serde_json::Value {
    let devices: Vec<_> = snapshot.devices.iter().map(|device| json!({
        "device": aliases[&device.instance_id.to_ascii_uppercase()],
        "parent": device.parent_instance_id.as_ref().and_then(|id| aliases.get(&id.to_ascii_uppercase())),
        "classGuid": device.class_guid,
        "isPresent": device.is_present,
        "problemCode": device.problem_code,
        "driverVersion": device.driver_version.as_deref().and_then(numeric_version),
        "driverDate": device.driver_date,
        "hasDriverPackage": device.driver_inf_path.as_ref().is_some_and(|path| !path.is_empty()),
        "hardwareIdCount": device.hardware_ids.len(),
        "compatibleIdCount": device.compatible_ids.len(),
    })).collect();

    json!({
        "schemaVersion": 1,
        "capturedAt": snapshot.captured_at.format(&Rfc3339).ok(),
        "computer": {
            "windowsVersion": snapshot.computer.windows_version,
            "architecture": snapshot.computer.architecture,
        },
        "devices": devices,
    })
}

pub(crate) fn write_report_content(report: &serde_json::Value, path: &Path) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(temporary.as_file_mut(), report)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

fn diagnostic_content(
    snapshot: &InventorySnapshot,
    aliases: &HashMap<String, usize>,
    work: &Path,
    package: Option<&crate::packages::PackageReport>,
    updates: Option<&crate::updates::WindowsUpdateResult>,
) -> serde_json::Value {
    let mut history = Vec::new();
    let mut history_incomplete = false;
    for device in &snapshot.devices {
        match crate::installation::history::diagnostics(work, &device.instance_id) {
            Ok(entries) if !entries.is_empty() => history.push(json!({
                "device": aliases[&device.instance_id.to_ascii_uppercase()],
                "operations": entries,
            })),
            Ok(_) => {}
            Err(_) => history_incomplete = true,
        }
    }
    let package = package.map(|package| json!({
        "sha256": package.sha256,
        "drivers": package.drivers.iter().map(|driver| json!({
            "classGuid": driver.class_guid.as_deref().filter(|value| value.trim_matches(['{', '}']).len() == 36
                && value.bytes().all(|byte| byte.is_ascii_hexdigit() || b"{}-".contains(&byte))),
            "version": driver.driver_version.as_deref().and_then(numeric_version),
            "filesVerified": driver.files_verified,
            "fileCount": driver.file_count,
            "exactMatches": driver.candidates.iter().filter(|item| item.match_kind == "hardware").count(),
            "compatibleMatches": driver.candidates.iter().filter(|item| item.match_kind == "compatible").count(),
            "issues": driver.issues.iter().map(|issue| json!({
                "code": issue.code,
                "windowsCode": issue.native_code,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    }));
    let windows_update = updates.map(|updates| json!({
        "partial": updates.is_partial,
        "candidates": updates.candidates.len(),
        "skippedEntries": updates.skipped_entries,
        "warningCodes": updates.warnings.iter().map(|warning| &warning.code).collect::<Vec<_>>(),
        "policyNote": updates.policy_note,
        "packagesAvailable": updates.candidates.iter().filter(|candidate| !candidate.packages.is_empty()).count(),
    }));
    json!({
        "windowsUpdate": windows_update,
        "package": package,
        "history": history,
        "historyIncomplete": history_incomplete,
    })
}

fn numeric_version(value: &str) -> Option<String> {
    let components = value
        .split('.')
        .map(|part| part.trim().parse::<i32>().ok().filter(|&item| item >= 0))
        .collect::<Option<Vec<_>>>()?;
    if !(2..=4).contains(&components.len()) {
        return None;
    }
    Some(
        components
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join("."),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setupapi_property_buffer_grows_only_when_required() {
        let mut capacities = Vec::new();
        let result = read_property(
            DEVPROP_TYPE_STRING,
            |value| value.len(),
            |buffer, kind, size| {
                capacities.push(buffer.len());
                *kind = DEVPROP_TYPE_STRING;
                *size = 2048;
                if buffer.len() < *size as usize {
                    Err(ERROR_INSUFFICIENT_BUFFER)
                } else {
                    Ok(())
                }
            },
        )
        .unwrap();
        assert_eq!(capacities, [512, 2048]);
        assert_eq!(result, Some(2048));

        assert_eq!(
            read_property(
                DEVPROP_TYPE_STRING,
                |_| {
                    panic!("a property with a different type must not be decoded");
                },
                |_, kind, size| {
                    *kind = DEVPROP_TYPE_UINT32;
                    *size = 4;
                    Ok(())
                }
            )
            .unwrap(),
            None
        );
        assert_eq!(
            read_property(
                DEVPROP_TYPE_STRING,
                |value| value.len(),
                |_, _, size| {
                    *size = 65_537;
                    Err(ERROR_INSUFFICIENT_BUFFER)
                }
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn setupapi_lists_devices_and_driver_metadata() {
        let snapshot = scan().unwrap();
        assert!(
            snapshot
                .devices
                .iter()
                .any(|device| device.is_present && device.problem_code == Some(0))
        );
        assert!(snapshot.devices.iter().any(|device| {
            device.driver_inf_path.is_some()
                && device.driver_version.is_some()
                && device.driver_date.is_some()
        }));
        let ids: HashSet<_> = snapshot
            .devices
            .iter()
            .map(|device| device.instance_id.to_ascii_uppercase())
            .collect();
        assert_eq!(ids.len(), snapshot.devices.len());
        assert!(
            snapshot
                .devices
                .iter()
                .any(|device| !device.hardware_ids.is_empty())
        );
    }

    #[test]
    fn saved_report_keeps_aliases_without_private_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inventory.json");
        std::fs::write(&path, "previous report").unwrap();
        let snapshot = InventorySnapshot {
            captured_at: OffsetDateTime::now_utc(),
            computer: ComputerProfile {
                manufacturer: Some("PRIVATE-OEM".into()),
                model: Some("PRIVATE-MODEL".into()),
                system_sku: Some("PRIVATE-SKU".into()),
                windows_version: "Windows 11".into(),
                architecture: "X64".into(),
            },
            devices: (1..=2)
                .map(|index| Device {
                    instance_id: format!("PRIVATE-INSTANCE-{index}"),
                    name: "PRIVATE-NAME".into(),
                    class_name: "PRIVATE-CLASS".into(),
                    class_guid: "00000000-0000-0000-0000-000000000000".into(),
                    manufacturer: Some("PRIVATE-MANUFACTURER".into()),
                    driver_provider: Some("PRIVATE-PROVIDER".into()),
                    driver_version: Some(
                        if index == 1 {
                            "01.2.3.4"
                        } else {
                            "PRIVATE-VERSION"
                        }
                        .into(),
                    ),
                    driver_date: None,
                    driver_inf_path: Some("PRIVATE-INF".into()),
                    hardware_ids: vec!["PRIVATE-HARDWARE".into()],
                    compatible_ids: vec!["PRIVATE-COMPATIBLE".into()],
                    is_present: index == 1,
                    problem_code: None,
                    parent_instance_id: (index == 2).then(|| "private-instance-1".into()),
                    service: Some("PRIVATE-SERVICE".into()),
                    matching_device_id: None,
                })
                .collect(),
        };
        save_report(&snapshot, &path, dir.path(), None, None).unwrap();

        let content = std::fs::read_to_string(path).unwrap();
        assert!(!content.to_ascii_lowercase().contains("private"));
        let report: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(report["devices"][0]["device"], 1);
        assert_eq!(report["devices"][1]["device"], 2);
        assert_eq!(report["devices"][1]["parent"], 1);
        assert_eq!(report["devices"][0]["driverVersion"], "1.2.3.4");
        assert!(report["devices"][1]["driverVersion"].is_null());
    }
}
